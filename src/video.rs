//! 视频播放：后台线程用 Media Foundation 解码，UI 线程只取帧。
//! 播放状态、跳转与解码节奏都在解码线程内完成，UI 线程不做解码工作。

mod mf;

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender, TryRecvError};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use image::RgbaImage;

/// 视频扩展名白名单（比较时统一转小写）。
const VIDEO_EXTENSIONS: &[&str] = &[
    "mp4", "mkv", "avi", "mov", "wmv", "webm", "m4v", "flv", "ts", "mpeg", "mpg", "3gp", "ogv", "mts",
    "m2ts", "vob", "asf", "rmvb", "divx",
];

/// 帧队列容量：UI 消费慢时最多堆积这么多帧。
const FRAME_QUEUE: usize = 4;

/// 按扩展名判断是否视频文件。
pub fn is_video_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase())
        .is_some_and(|ext| VIDEO_EXTENSIONS.contains(&ext.as_str()))
}

/// UI 发给解码线程的控制命令。
enum Command {
    Play,
    Pause,
    Seek(f64),
    Stop,
}

/// 解码线程发给 UI 的状态消息。
enum StateMessage {
    Ready {
        duration: f64,
        width: u32,
        height: u32,
    },
    Ended,
    Error(String),
}

/// 解码线程发给 UI 的帧消息。
struct FrameMessage {
    pts: f64,
    image: Arc<RgbaImage>,
}

/// 视频播放器：管理解码线程与播放状态。
pub struct VideoPlayer {
    command: Option<Sender<Command>>,
    state: Receiver<StateMessage>,
    frames: Receiver<FrameMessage>,
    frame: Option<Arc<RgbaImage>>,
    position: f64,
    duration: f64,
    playing: bool,
    opened: bool,
    path: Option<PathBuf>,
    error: Option<String>,
}

impl VideoPlayer {
    /// 创建播放器，此时没有打开任何视频。
    pub fn new() -> Self {
        let (state_tx, state) = mpsc::channel();
        drop(state_tx);
        let (frame_tx, frames) = mpsc::sync_channel(FRAME_QUEUE);
        drop(frame_tx);
        Self {
            command: None,
            state,
            frames,
            frame: None,
            position: 0.0,
            duration: 0.0,
            playing: false,
            opened: false,
            path: None,
            error: None,
        }
    }

    /// 打开视频：解码在后台线程进行，失败信息通过 error() 返回。
    pub fn open(&mut self, path: &Path) -> Result<(), String> {
        self.close();
        if !path.is_file() {
            return Err(format!("视频文件不存在: {}", path.display()));
        }
        let (command_tx, command_rx) = mpsc::channel();
        let (state_tx, state) = mpsc::channel();
        let (frame_tx, frames) = mpsc::sync_channel(FRAME_QUEUE);
        let file = path.to_path_buf();
        let spawned = thread::Builder::new()
            .name("video-decode".to_string())
            .spawn(move || decode_loop(file, command_rx, state_tx, frame_tx));
        match spawned {
            Ok(_) => {
                self.command = Some(command_tx);
                self.state = state;
                self.frames = frames;
                self.opened = true;
                self.path = Some(path.to_path_buf());
                eprintln!("[video] 已打开: {}", path.display());
                Ok(())
            }
            Err(e) => Err(format!("启动解码线程失败: {e}")),
        }
    }

    /// 关闭视频并停止解码线程。
    pub fn close(&mut self) {
        if let Some(command) = self.command.take() {
            let _ = command.send(Command::Stop);
            drop(command);
            eprintln!("[video] 已关闭");
        }
        self.opened = false;
        self.playing = false;
        self.path = None;
        self.frame = None;
        self.position = 0.0;
        self.duration = 0.0;
        self.error = None;
        // 丢弃旧通道，解码线程的下一次发送会失败并自行退出。
        let (state_tx, state) = mpsc::channel();
        drop(state_tx);
        let (frame_tx, frames) = mpsc::sync_channel(FRAME_QUEUE);
        drop(frame_tx);
        self.state = state;
        self.frames = frames;
    }

    /// 开始播放。
    pub fn play(&mut self) {
        if !self.opened {
            return;
        }
        self.playing = true;
        self.send(Command::Play);
    }

    /// 暂停播放。
    pub fn pause(&mut self) {
        if !self.opened {
            return;
        }
        self.playing = false;
        self.send(Command::Pause);
    }

    /// 跳转到指定秒数，越界自动夹取到有效范围。
    pub fn seek(&mut self, seconds: f64) {
        if !self.opened {
            return;
        }
        let target = if self.duration > 0.0 {
            seconds.clamp(0.0, self.duration)
        } else {
            seconds.max(0.0)
        };
        self.send(Command::Seek(target));
        eprintln!("[video] 请求跳转到 {target:.2}s");
    }

    /// 是否正在播放。
    pub fn is_playing(&self) -> bool {
        self.playing
    }

    /// 是否已打开视频。
    pub fn has_video(&self) -> bool {
        self.opened
    }

    /// 总时长（秒）。
    pub fn duration(&self) -> f64 {
        self.duration
    }

    /// 当前播放位置（秒），与最近显示的一帧的时间戳一致。
    pub fn position(&self) -> f64 {
        self.position
    }

    /// 最近解码出的一帧；视频未打开或还没解出第一帧时为 None。
    pub fn frame(&self) -> Option<Arc<RgbaImage>> {
        self.frame.clone()
    }

    /// 当前打开的视频路径。
    pub fn path(&self) -> Option<PathBuf> {
        self.path.clone()
    }

    /// 收取后台线程消息并更新状态；返回是否有新帧到达。
    pub fn poll(&mut self) -> bool {
        let mut arrived = false;
        while let Ok(message) = self.state.try_recv() {
            match message {
                StateMessage::Ready {
                    duration,
                    width,
                    height,
                } => {
                    self.duration = duration;
                    eprintln!("[video] 元信息: 时长 {duration:.2}s, {width}x{height}");
                }
                StateMessage::Ended => {
                    self.playing = false;
                    eprintln!("[video] 播放结束");
                }
                StateMessage::Error(message) => {
                    eprintln!("[video] 解码错误: {message}");
                    self.error = Some(message);
                }
            }
        }
        while let Ok(frame) = self.frames.try_recv() {
            self.position = frame.pts;
            self.frame = Some(frame.image);
            arrived = true;
        }
        arrived
    }

    /// 取出并清空最近一次错误信息（打开失败、解码失败等）。
    pub fn take_error(&mut self) -> Option<String> {
        self.error.take()
    }

    /// 给解码线程发命令。
    fn send(&self, command: Command) {
        if let Some(tx) = &self.command
            && tx.send(command).is_err()
        {
            eprintln!("[video] 解码线程已退出，命令被丢弃");
        }
    }
}

/// 命令轮询结果。
enum PollResult {
    Command(Command),
    None,
    Disconnected,
}

/// 取一条控制命令；`wait` 为 None 时不阻塞。
fn poll_command(command: &Receiver<Command>, wait: Option<Duration>) -> PollResult {
    match wait {
        None => match command.try_recv() {
            Ok(command) => PollResult::Command(command),
            Err(TryRecvError::Empty) => PollResult::None,
            Err(TryRecvError::Disconnected) => PollResult::Disconnected,
        },
        Some(duration) => match command.recv_timeout(duration) {
            Ok(command) => PollResult::Command(command),
            Err(RecvTimeoutError::Timeout) => PollResult::None,
            Err(RecvTimeoutError::Disconnected) => PollResult::Disconnected,
        },
    }
}

/// 等到指定时刻再显示帧；期间收到命令立即返回。
fn wait_until(deadline: Instant, command: &Receiver<Command>) -> Option<Command> {
    loop {
        let now = Instant::now();
        if now >= deadline {
            return None;
        }
        let slice = (deadline - now).min(Duration::from_millis(4));
        match command.recv_timeout(slice) {
            Ok(command) => return Some(command),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Some(Command::Stop),
        }
    }
}

/// 把帧投递给 UI；队列满时丢弃新帧，保证解码线程不被拖住。
fn send_frame(frames: &SyncSender<FrameMessage>, frame: mf::Frame, dropped: &mut u32) {
    let message = FrameMessage {
        pts: frame.pts,
        image: Arc::new(frame.image),
    };
    if frames.try_send(message).is_err() {
        *dropped += 1;
        if *dropped % 30 == 1 {
            eprintln!("[video] 帧队列已满，已丢弃 {dropped} 帧");
        }
    }
}

/// 解码线程主循环：按帧时间戳节流，响应播放控制命令。
fn decode_loop(
    path: PathBuf,
    command: Receiver<Command>,
    state: Sender<StateMessage>,
    frames: SyncSender<FrameMessage>,
) {
    // MF 是 COM 组件，线程必须先初始化 COM。
    let _com = match mf::init_com() {
        Ok(guard) => guard,
        Err(message) => {
            eprintln!("[video] {message}");
            let _ = state.send(StateMessage::Error(message));
            return;
        }
    };
    let mut decoder = match mf::Decoder::open(&path) {
        Ok(decoder) => decoder,
        Err(message) => {
            eprintln!("[video] 打开失败: {message}");
            let _ = state.send(StateMessage::Error(message));
            return;
        }
    };
    let info = decoder.info();
    if state
        .send(StateMessage::Ready {
            duration: info.duration,
            width: info.width,
            height: info.height,
        })
        .is_err()
    {
        return;
    }

    let mut playing = false;
    let mut ended = false;
    let mut last_pts = 0.0;
    // 播放时间基准：媒体时间与墙钟的对应关系，用来按真实时间显示帧。
    let mut origin: Option<(f64, Instant)> = None;
    // 暂停时是否需要重新解一帧（刚打开、刚跳转）。
    let mut refresh = true;
    // 跳转后要丢弃的目标时间之前的帧。
    let mut skip_before: Option<f64> = None;
    let mut dropped = 0u32;
    let mut pending: Option<Command> = None;

    loop {
        // 1. 处理控制命令
        let next = match pending.take() {
            Some(command) => Some(command),
            None => match poll_command(
                &command,
                if playing {
                    None
                } else {
                    Some(Duration::from_millis(100))
                },
            ) {
                PollResult::Command(command) => Some(command),
                PollResult::None => None,
                PollResult::Disconnected => break,
            },
        };
        if let Some(command) = next {
            match command {
                Command::Stop => break,
                Command::Play => {
                    if ended {
                        // 播完后再次播放：回到开头重来。
                        if decoder.seek(0.0).is_ok() {
                            last_pts = 0.0;
                            ended = false;
                            skip_before = None;
                            origin = Some((0.0, Instant::now()));
                        }
                    } else if !playing {
                        origin = Some((last_pts, Instant::now()));
                    }
                    playing = true;
                    eprintln!("[video] 开始播放");
                }
                Command::Pause => {
                    playing = false;
                    origin = None;
                    eprintln!("[video] 暂停");
                }
                Command::Seek(target) => match decoder.seek(target) {
                    Ok(()) => {
                        last_pts = target;
                        origin = Some((target, Instant::now()));
                        skip_before = Some(target);
                        refresh = true;
                        eprintln!("[video] 跳转到 {target:.2}s");
                    }
                    Err(message) => {
                        eprintln!("[video] {message}");
                        let _ = state.send(StateMessage::Error(message));
                    }
                },
            }
            continue;
        }

        // 2. 暂停状态：必要时刷新一帧（打开后先出首帧，跳转后更新画面）
        if !playing {
            if !refresh {
                continue;
            }
            refresh = false;
            loop {
                match decoder.read_frame() {
                    Ok(Some(frame)) => {
                        if let Some(target) = skip_before
                            && frame.pts < target - 0.001
                        {
                            // 跳转落在关键帧之前，继续往后解。
                            continue;
                        }
                        skip_before = None;
                        last_pts = frame.pts;
                        send_frame(&frames, frame, &mut dropped);
                        break;
                    }
                    Ok(None) => {
                        let _ = state.send(StateMessage::Ended);
                        ended = true;
                        break;
                    }
                    Err(message) => {
                        eprintln!("[video] 解码错误: {message}");
                        let _ = state.send(StateMessage::Error(message));
                        return;
                    }
                }
            }
            continue;
        }

        // 3. 播放中：读帧并按时间戳节流
        match decoder.read_frame() {
            Ok(Some(frame)) => {
                let pts = frame.pts;
                if let Some(target) = skip_before {
                    if pts < target - 0.001 {
                        continue;
                    }
                    skip_before = None;
                }
                if let Some((media, wall)) = origin {
                    let delay = (pts - media).max(0.0);
                    let deadline = wall + Duration::from_secs_f64(delay);
                    if let Some(command) = wait_until(deadline, &command) {
                        pending = Some(command);
                        continue;
                    }
                }
                last_pts = pts;
                send_frame(&frames, frame, &mut dropped);
            }
            Ok(None) => {
                eprintln!("[video] 播放结束");
                let _ = state.send(StateMessage::Ended);
                playing = false;
                ended = true;
                origin = None;
            }
            Err(message) => {
                eprintln!("[video] 解码错误: {message}");
                let _ = state.send(StateMessage::Error(message));
                break;
            }
        }
    }
    eprintln!("[video] 解码线程退出");
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 扩展名判断。
    #[test]
    fn detects_video_extensions() {
        assert!(is_video_path(Path::new("a.MP4")));
        assert!(is_video_path(Path::new("dir/b.mkv")));
        assert!(is_video_path(Path::new("c.webm")));
        assert!(!is_video_path(Path::new("a.jpg")));
        assert!(!is_video_path(Path::new("noext")));
    }

    /// 缩帧保持画面比例：thumbnail 按给定尺寸拉伸，比例必须自己算好。
    #[test]
    fn shrink_keeps_aspect_ratio() {
        // 目标尺寸按比例算出，不能直接用正方形上限。
        let (width, height) = mf::capped_size(1984, 1136);
        assert_eq!((width, height), (1920, 1099));

        // 超限时逐像素缩放，比例不变。
        let source = mf::bgra_to_rgba(&vec![0u8; 1984 * 1136 * 4], 1984, 1136).unwrap();
        let small = mf::downscale(&source, width, height);
        assert_eq!((small.width(), small.height()), (1920, 1099));
        let before = 1984.0 / 1136.0;
        let after = small.width() as f32 / small.height() as f32;
        assert!(
            (before - after).abs() < 0.01,
            "缩帧后比例应保持：{before} -> {after}"
        );
    }

    /// 通道转换：MF 的 BGRX 缓冲要转成 RGBA，且颜色不错位。
    #[test]
    fn bgra_conversion_swaps_red_and_blue() {
        let mut data = vec![0u8; 4];
        data[0] = 10; // B
        data[1] = 20; // G
        data[2] = 30; // R
        data[3] = 0; // X
        let image = mf::bgra_to_rgba(&data, 1, 1).expect("转换失败");
        assert_eq!(image.get_pixel(0, 0).0, [30, 20, 10, 255]);
    }

    /// 真实解码：用 PHOTO_VIEWER_TEST_VIDEO 指向一个可解码的视频。
    #[test]
    fn decodes_first_frame() {
        let Ok(path) = std::env::var("PHOTO_VIEWER_TEST_VIDEO") else {
            eprintln!("[video] 未设置 PHOTO_VIEWER_TEST_VIDEO，跳过真实解码测试");
            return;
        };
        let path = PathBuf::from(path);
        assert!(path.is_file(), "测试视频不存在: {}", path.display());

        let mut player = VideoPlayer::new();
        player.open(&path).expect("打开视频失败");

        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            player.poll();
            if player.frame().is_some() && player.duration() > 0.0 {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }

        let frame = player.frame().expect("没有解出首帧");
        assert!(frame.width() > 0 && frame.height() > 0);
        assert!(player.duration() > 0.0, "没有拿到时长");
        let brightest = frame
            .pixels()
            .map(|pixel| pixel.0[0].max(pixel.0[1]).max(pixel.0[2]))
            .max()
            .unwrap_or(0);
        assert!(brightest > 16, "首帧是纯黑");
        eprintln!(
            "[video] 测试通过: {}x{}, 时长 {:.2}s",
            frame.width(),
            frame.height(),
            player.duration()
        );
    }

    /// 打开真实视频并等到首帧就绪。
    fn open_real_video() -> Option<VideoPlayer> {
        let Ok(path) = std::env::var("PHOTO_VIEWER_TEST_VIDEO") else {
            eprintln!("[video] 未设置 PHOTO_VIEWER_TEST_VIDEO，跳过真实播放测试");
            return None;
        };
        let mut player = VideoPlayer::new();
        player.open(Path::new(&path)).expect("打开视频失败");
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            player.poll();
            if player.frame().is_some() {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert!(player.frame().is_some(), "视频应解出首帧");
        Some(player)
    }

    /// 播放按真实时间推进：帧持续到达，位置跟着前进。
    #[test]
    fn playback_advances_in_real_time() {
        let Some(mut player) = open_real_video() else {
            return;
        };
        player.play();
        let started = Instant::now();
        let mut frames = 0;
        while started.elapsed() < Duration::from_millis(1200) {
            if player.poll() {
                frames += 1;
            }
            thread::sleep(Duration::from_millis(10));
        }
        player.pause();
        let elapsed = started.elapsed().as_secs_f64();
        let position = player.position();
        eprintln!("[video] 播放 {elapsed:.2}s 后位置 {position:.2}s，收到 {frames} 帧");
        assert!(frames > 0, "播放期间应收到帧，实际 {frames}");
        assert!(position > 0.0, "播放位置应前进，实际 {position:.2}s");
        // debug 构建的逐像素转换太慢，跟不上实时速度；只有 release 才验证实时性。
        if !cfg!(debug_assertions) {
            assert!(frames > 5, "播放期间应持续收到帧，实际 {frames}");
            assert!(
                position > 0.3 && position < elapsed + 1.0,
                "播放位置应随时间前进，实际 {position:.2}s / {elapsed:.2}s"
            );
        }
    }

    /// 跳转：位置落到目标时刻附近。
    #[test]
    fn seek_moves_position() {
        let Some(mut player) = open_real_video() else {
            return;
        };
        player.seek(5.0);
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            player.poll();
            if player.position() >= 4.9 {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        let position = player.position();
        eprintln!("[video] 跳转到 5.0s 后位置 {position:.2}s");
        assert!(
            (position - 5.0).abs() < 1.0,
            "跳转后位置应接近目标，实际 {position:.2}s"
        );
    }
}
