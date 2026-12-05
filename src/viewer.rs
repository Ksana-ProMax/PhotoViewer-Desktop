//! 应用外壳：应用状态与帧循环；界面逻辑按 core/canvas/controls/panels 分模块。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use eframe::egui;
use image::RgbaImage;

use crate::annotation;
use crate::colormix::Band;
use crate::editor::{self, EditState};
use crate::embedding_store::{self, EmbeddingStore};
use crate::embedding_worker::EmbeddingWorker;
use crate::histogram::Histogram;
use crate::histogram_worker::HistogramWorker;
use crate::icons;
use crate::loader::Loader;
use crate::model_download::{ModelDownloadWorker, RepoFile};
use crate::model_paths::ModelPaths;
use crate::ocr::TextBox;
use crate::ocr_cache::OcrCache;
use crate::ocr_worker;
use crate::settings::{Background, Settings};
use crate::video::VideoPlayer;
use crate::vlm::Backend;
use crate::vlm_worker::{self, VlmWorker};

mod canvas;
mod controls;
mod core;
mod embedding_panel;
mod info;
mod model_download_panel;
mod model_panel;
mod panels;
mod similar_panel;
mod vlm_panel;
mod widgets;

use widgets::apply_background_style;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod model_download_flow_test;
#[cfg(test)]
mod embedding_e2e_test;
#[cfg(test)]
mod similar_test;
#[cfg(test)]
mod similar_e2e_test;

/// 目标尺寸稳定一段时间后才重建纹理，避免拖拽窗口时反复缩放。
const RESIZE_DEBOUNCE: Duration = Duration::from_millis(120);
/// 有任务在途时的重绘间隔。
const POLL_INTERVAL: Duration = Duration::from_millis(60);
/// 缩放动画的时间常数（秒），越小收敛越快。
const ZOOM_TAU: f32 = 0.09;
/// 触控板滚动多少点算一格。
const POINTS_PER_NOTCH: f32 = 20.0;
/// 左右边缘点击换图的感应宽度（物理像素）。
const EDGE_PX: f32 = 10.0;
/// 鼠标靠近底边多少像素时唤出控制栏（物理像素）。
const BOTTOM_REVEAL_PX: f32 = 10.0;
/// 浮动窗口与窗口边缘的间距（点）。
const WINDOW_MARGIN: f32 = 16.0;
/// 关闭按钮的图标尺寸（点）。
const CLOSE_ICON_SIZE: f32 = 11.0;
/// 数值调节按钮的图标尺寸（点）。
const STEP_ICON_SIZE: f32 = 12.0;
/// 控制栏第二排的预留高度（点），与图标按钮同高。
const SECOND_ROW_HEIGHT: f32 = icons::ICON_SIZE + 6.0;
/// 设置搜索结果区的最大高度（点），命中项太多时在窗口内滚动。
const SETTINGS_SEARCH_MAX_HEIGHT: f32 = 420.0;
/// 图片比视口大出多少比例后，缩放才完全跟随光标；中间为居中到光标的平滑过渡。
const BLEND_RATIO: f32 = 0.15;
/// 视频播放条高度（点）。
const VIDEO_BAR_HEIGHT: f32 = 26.0;
/// 视频与播放条之间的间距（点）。
const VIDEO_BAR_GAP: f32 = 8.0;
/// 单帧耗时超过该毫秒数记为慢帧。
#[cfg(debug_assertions)]
const SLOW_FRAME_MS: f64 = 32.0;

/// 目录扫描的结果：图片列表，失败时带错误信息。
type ScanResult = Result<Vec<PathBuf>, String>;

/// 一条对话消息：AI 的发言用独立底色与用户提问区分。
#[derive(Clone)]
struct VlmMessage {
    /// 是否为 AI 的发言。
    from_ai: bool,
    /// 消息正文：AI 消息在流式推理过程中逐步追加。
    text: String,
}

/// 图片查看器：底部控制栏前后切换，画布按缩放比例显示图片。
pub struct PhotoViewer {
    loader: Loader,
    token: u64,
    gallery: Vec<PathBuf>,
    index: usize,
    /// 当前显示内容的文件路径：与目录列表解耦，列表未就绪也能先把图显示出来。
    current_path: Option<PathBuf>,
    /// 启动时已在后台解码的图片：打开同一张图时不再重复提交解码。
    preload: Option<PathBuf>,
    /// 启动解码的发起时刻，用于算「提交解码 → 图片可用」的端到端耗时。
    preload_started: Option<Instant>,
    /// 上次预取时的焦点序号：同一张图不重复预取。
    prefetched_focus: Option<usize>,
    source: Option<Arc<RgbaImage>>,
    tex: Option<egui::TextureHandle>,
    tex_px: [usize; 2],
    want_px: Option<[usize; 2]>,
    want_since: Option<Instant>,
    resizing: bool,
    loading: bool,
    /// 当前图片是否加载失败，失败时提示「图片加载失败」。
    load_failed: bool,
    status: Option<String>,
    settings: Settings,
    settings_open: bool,
    /// 设置窗口当前分页。
    settings_tab: model_panel::SettingsTab,
    /// 设置窗口的搜索词：非空即搜索模式，关闭窗口时清空。
    settings_search: String,
    /// 默认位置解析出的模型文件路径：启动时算一次。
    model_defaults: ModelPaths,
    /// 待确认的清除缓存请求：值是将被清除的图片张数。
    cache_clear_confirm: Option<usize>,
    /// CPU 推理被拒时给用户看的说明。
    cpu_refuse: Option<String>,
    /// 模型无法使用时给用户看的错误。
    model_error: Option<String>,
    /// 待确认的缺失模型下载：记下缺失文件与下载批次。
    model_dl_confirm: Option<model_download_panel::ModelDlConfirm>,
    /// 下载模型文件的后台线程。
    model_dl_worker: Option<ModelDownloadWorker>,
    /// 当前下载批次的文件列表。
    model_dl_job: Vec<&'static RepoFile>,
    /// 已下载完成的文件：收尾时关联进配置。
    model_dl_done: Vec<&'static RepoFile>,
    /// 当前下载的进度。
    model_dl_progress: model_download_panel::ModelDlProgress,
    /// 下载失败原因：非空时进度弹窗改成失败提示。
    model_dl_failed: Option<String>,
    /// 用户是否主动取消了下载。
    model_dl_canceled: bool,
    /// 设置自上次落盘后是否被改动。
    settings_dirty: bool,
    /// 当前显示比例（动画值，100 表示原始像素 1:1）。
    zoom: f32,
    /// 目标显示比例。
    zoom_target: f32,
    /// 缩放挡位的基准比例。
    zoom_base: f32,
    /// 是否已手动缩放，未缩放时始终按视口适配。
    zoom_manual: bool,
    /// 当前图片按视口适配的显示比例，作为手动缩放的挡位基准。
    fit_zoom: f32,
    /// 滚轮累积量。
    wheel: f32,
    /// 缩放锚点：光标相对视口中心的位置，以及其对应的图像空间点（原始像素）。
    zoom_anchor: Option<(egui::Vec2, egui::Vec2)>,
    /// 图片相对视口中心的偏移（点）。
    pan: egui::Vec2,
    /// 用户拖拽产生的偏移（点）。
    pan_drag: egui::Vec2,
    /// 画布视口中心（点）。
    view_center: egui::Vec2,
    /// 画布视口尺寸（点）。
    view_size: egui::Vec2,
    /// 每逻辑点对应的物理像素数。
    ppp: f32,
    /// 当前显示的图片尺寸（点）。
    view_image_size: egui::Vec2,
    /// 各轴图片是否超出视口，仅用于状态变化时打日志。
    fit_overflow: [bool; 2],
    /// OCR 后台工作线程。
    ocr: ocr_worker::OcrWorker,
    /// OCR 结果缓存（仅内存，退出即释放）。
    ocr_cache: OcrCache,
    /// 当前是否有识别任务在途。
    ocr_running: bool,
    /// 当前识别任务的进度（0.0~1.0）。
    ocr_progress: f32,
    /// 当前识别任务的阶段描述。
    ocr_stage: String,
    /// 识别任务令牌，用于丢弃过期结果。
    ocr_token: u64,
    /// 当前识别任务对应的图片路径，用于把结果写入正确的缓存项。
    ocr_path: Option<PathBuf>,
    /// 当前图片的识别结果。
    ocr_boxes: Vec<TextBox>,
    /// 选中的文本框序号。
    ocr_selected: Option<usize>,
    /// 文本弹窗是否打开。
    ocr_popup_open: bool,
    /// 当前图片在画布上的显示区域，用于坐标映射与命中检测。
    image_rect: egui::Rect,
    /// 当前显示图片的原始像素尺寸。
    image_size: [usize; 2],
    /// 显示内容的像素尺寸（编辑后的全分辨率结果），缩放与纹理以此为准。
    content_size: [usize; 2],
    /// 显示内容版本：每次换内容前进，用于丢弃过期纹理。
    content_version: u64,
    /// 纹理是否待更新：为真时保留旧纹理显示，直到新纹理就绪。
    texture_stale: bool,
    /// 编辑面板是否打开。
    edit_open: bool,
    /// 颜色调整面板是否打开。
    color_open: bool,
    /// 颜色调整面板当前选中的颜色分区。
    color_band: Band,
    /// 当前编辑参数。
    edit: EditState,
    /// 编辑后的预览图，未保存时用于显示。
    preview: Option<Arc<RgbaImage>>,
    /// 后台预览渲染线程。
    editor: editor::EditorWorker,
    /// 预览渲染令牌，用于丢弃过期结果。
    edit_token: u64,
    /// 当前原图的代号，换图时变化。
    source_id: u64,
    /// 底部控制栏的高度（点），浮动窗口据此避让。
    controls_height: f32,
    /// 控制栏是否展开为两行：第二排放不常用的冷门功能。
    controls_expanded: bool,
    /// 已套用到全局样式的背景色，变化时才重新设置样式。
    styled_background: Option<Background>,
    /// 发起加载的时刻，用于量「点击打开 → 图片可用」的端到端耗时。
    load_started: Option<Instant>,
    /// 发起缩放的时刻，用于量「请求纹理 → 纹理上屏」的端到端耗时。
    resize_started: Option<Instant>,
    /// 发起识别的时刻，用于量「点击识别 → 结果返回」的端到端耗时。
    ocr_started: Option<Instant>,
    /// 发起预览渲染的时刻，用于量「改参数 → 预览就绪」的端到端耗时。
    preview_started: Option<Instant>,
    /// 已渲染的帧数，用于首帧与慢帧统计。
    frames: u64,
    /// 待打开的图片：目录扫描在后台线程完成，避免启动时卡住界面。
    pending_open: Option<PathBuf>,
    /// 目录扫描线程回传的结果：(图片列表, 目标图片下标)。
    open_rx: Option<Receiver<ScanResult>>,
    /// 注释面板是否打开。
    anno_open: bool,
    /// 当前注释形状：Some 表示处于注释模式，等待一次绘制。
    anno_shape: Option<annotation::Shape>,
    /// 注释颜色。
    anno_color: annotation::Color,
    /// 注释填充色：None 表示不填充。
    anno_fill: Option<annotation::Color>,
    /// 注释不透明度：0~1，1 为完全不透明。
    anno_opacity: f32,
    /// 注释粗细：占图片短边的百分比。
    anno_width: f32,
    /// 当前图片的注释列表。
    annotations: Vec<annotation::Annotation>,
    /// 正在拖拽的注释：起点与终点（归一化坐标）。
    anno_drag: Option<(egui::Vec2, egui::Vec2)>,
    /// 注释绘制日志的指纹：(条数, 图片矩形左上角)，变化时才打印，避免每帧刷屏。
    anno_log_sig: Option<(usize, [i32; 2])>,
    /// 待确认的换图请求：存在时换图被推迟，等用户点「确定」。
    pending_switch: Option<SwitchIntent>,
    /// 视频播放器：打开视频时接管画面。
    video: VideoPlayer,
    /// 视频画面纹理，每帧随解码结果更新。
    video_tex: Option<egui::TextureHandle>,
    /// 当前识别任务是否允许写入缓存：视频帧的识别结果不进缓存。
    ocr_cacheable: bool,
    /// 信息面板是否打开。
    info_open: bool,
    /// 信息面板当前显示的通道。
    info_channel: info::Channel,
    /// 当前图片的文件大小（字节），打开信息面板时读取。
    info_file_size: Option<u64>,
    /// 当前图片的颜色直方图，后台统计的结果。
    histogram: Option<Histogram>,
    /// 直方图对应的内容标识：(图片代号, 内容版本)。
    histogram_key: Option<(u64, u64)>,
    /// 在途统计的内容标识：与当前内容不一致时旧结果会被丢弃。
    histogram_pending_key: Option<(u64, u64)>,
    /// 直方图统计的令牌，用于丢弃过期结果。
    histogram_token: u64,
    /// 直方图后台统计线程。
    histogram_worker: HistogramWorker,
    /// VLM 对话窗口是否打开。
    vlm_open: bool,
    /// VLM 推理后台线程。
    vlm_worker: VlmWorker,
    /// 推理任务令牌，用于丢弃过期结果。
    vlm_token: u64,
    /// 当前是否有推理在途。
    vlm_running: bool,
    /// 当前是否正在加载模型。
    vlm_loading: bool,
    /// 当前图片的对话内容：提问与流式回答按发言顺序排列。
    vlm_messages: Vec<VlmMessage>,
    /// 当前对话所属的图片路径：换图时用它把对话归档到缓存。
    vlm_chat_path: Option<PathBuf>,
    /// 各图片的对话缓存：窗口未关闭时换图再换回，直接取回缓存。
    vlm_cache: HashMap<PathBuf, Vec<VlmMessage>>,
    /// 待发送的提问。
    vlm_prompt: String,
    /// 上一次推理的错误信息。
    vlm_error: Option<String>,
    /// 探测到的推理后端，首次探测后缓存复用。
    vlm_backend: Option<Backend>,
    /// 待确认的提问：CPU 推理确认后才提交。
    vlm_pending: Option<String>,
    /// 向量计算后台线程。
    embed_worker: EmbeddingWorker,
    /// 向量记录库：首次使用时才打开。
    embed_store: Option<EmbeddingStore>,
    /// 向量记录库的存储目录。
    embed_store_dir: PathBuf,
    /// GPU 可用性探测线程的回传。
    embed_gpu_rx: Option<Receiver<bool>>,
    /// GPU 可用性：None 表示还在探测。
    embed_gpu: Option<bool>,
    /// 向量计算令牌，用于丢弃过期结果。
    embed_token: u64,
    /// 当前是否有向量计算在途。
    embed_running: bool,
    /// 当前任务是否为批量。
    embed_batch: bool,
    /// 当前任务的进度。
    embed_progress: f32,
    /// 当前任务的阶段描述。
    embed_stage: String,
    /// 待处理的计算请求。
    embed_pending: Option<EmbedRequest>,
    /// 批量确认框对应的目录：Some 表示确认框开着。
    embed_batch_dir: Option<PathBuf>,
    /// 批量确认框的「包含子文件夹」勾选状态：每次打开都从关开始。
    embed_batch_recursive: bool,
    /// 批量确认框的「包含 RAW 文件」勾选状态：每次打开都从关开始。
    embed_batch_raw: bool,
    /// 当前勾选组合下枚举出的图片列表：确认期间只算一次，勾选变化后重算。
    embed_batch_list: Option<Vec<PathBuf>>,
    /// 自动计算的待办路径：等 OCR/VLM 结束后再算。
    embed_auto_pending: Option<PathBuf>,
    /// 文本向量计算的令牌：与图片计算分开，互不影响。
    embed_text_token: u64,
    /// 最近一次文本向量计算的结果。
    embed_text_vector: Option<Vec<f32>>,
    /// 相似度查找窗口是否打开。
    similar_open: bool,
    /// 相似度查找的文本输入。
    similar_text: String,
    /// 待处理的检索请求：等 GPU 探测或 CPU 确认。
    similar_pending: Option<similar_panel::SimilarRequest>,
    /// 检索令牌：用于丢弃过期结果。
    similar_token: u64,
    /// 临时向量请求的令牌。
    similar_vector_token: u64,
    /// 临时向量请求的序号。
    similar_vector_seq: u64,
    /// 是否有检索任务在途。
    similar_running: bool,
    /// 文本向量是否在等待返回。
    similar_waiting_text: bool,
    /// 后台检索线程回传的消息。
    similar_rx: Option<Receiver<(u64, similar_panel::SearchMsg)>>,
    /// 当前检索阶段：决定搜索栏与栏下的提示。
    similar_stage: Option<similar_panel::SearchStage>,
    /// 扫描取消标志：关闭窗口时让扫描停下。
    similar_cancel: Option<Arc<AtomicBool>>,
    /// 当前结果列表。
    similar_results: Vec<similar_panel::SimilarRow>,
    /// 库内记录数：用于大库提示。
    similar_db_len: usize,
    /// 查找窗口里的提示信息。
    similar_status: Option<String>,
}

/// 把秒数格式化成 mm:ss，超过一小时带小时位。
fn format_time(seconds: f64) -> String {
    let total = seconds.max(0.0).round() as u64;
    let hours = total / 3600;
    let minutes = (total % 3600) / 60;
    let secs = total % 60;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{secs:02}")
    } else {
        format!("{minutes:02}:{secs:02}")
    }
}

/// 按下位置所在的边缘区域。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Edge {
    None,
    Left,
    Right,
}

/// 待确认的换图请求：确认后才真正执行。
#[derive(Clone)]
enum SwitchIntent {
    /// 前后切换若干张。
    Step(i32),
    /// 打开指定图片。
    Open(PathBuf),
}

/// 待处理的向量计算请求：等 GPU 探测结果或等用户确认。
#[derive(Clone)]
enum EmbedRequest {
    /// 单张图片。
    Single(PathBuf),
    /// 批量：一组图片。
    Batch(Vec<PathBuf>),
}

impl PhotoViewer {
    /// 仅测试使用：自带一个解码器。
    #[cfg(test)]
    pub fn new() -> Self {
        Self::new_with_loader(Loader::spawn())
    }

    /// 用外部准备好的解码器创建应用：启动时可在窗口初始化之前就提交首图解码。
    pub fn new_with_loader(loader: Loader) -> Self {
        perf_scope!("应用构造");
        Self {
            loader,
            token: 0,
            gallery: Vec::new(),
            index: 0,
            current_path: None,
            preload: None,
            preload_started: None,
            prefetched_focus: None,
            source: None,
            tex: None,
            tex_px: [0, 0],
            want_px: None,
            want_since: None,
            resizing: false,
            loading: false,
            load_failed: false,
            status: None,
            settings: Settings::default(),
            settings_open: false,
            settings_tab: model_panel::SettingsTab::General,
            settings_search: String::new(),
            model_defaults: ModelPaths::defaults(),
            cache_clear_confirm: None,
            cpu_refuse: None,
            model_error: None,
            model_dl_confirm: None,
            model_dl_worker: None,
            model_dl_job: Vec::new(),
            model_dl_done: Vec::new(),
            model_dl_progress: model_download_panel::ModelDlProgress::default(),
            model_dl_failed: None,
            model_dl_canceled: false,
            settings_dirty: false,
            zoom: 100.0,
            zoom_target: 100.0,
            zoom_base: 100.0,
            zoom_manual: false,
            fit_zoom: 100.0,
            wheel: 0.0,
            zoom_anchor: None,
            pan: egui::Vec2::ZERO,
            pan_drag: egui::Vec2::ZERO,
            view_center: egui::Vec2::ZERO,
            view_size: egui::Vec2::ZERO,
            view_image_size: egui::Vec2::ZERO,
            ppp: 1.0,
            fit_overflow: [false, false],
            ocr: ocr_worker::OcrWorker::spawn(),
            ocr_cache: OcrCache::new(crate::ocr_cache::DEFAULT_CACHE_CAP),
            ocr_running: false,
            ocr_progress: 0.0,
            ocr_stage: String::new(),
            ocr_token: 0,
            ocr_path: None,
            ocr_boxes: Vec::new(),
            ocr_selected: None,
            ocr_popup_open: false,
            image_rect: egui::Rect::ZERO,
            image_size: [0, 0],
            content_size: [0, 0],
            content_version: 0,
            texture_stale: false,
            edit_open: false,
            color_open: false,
            color_band: Band::Red,
            edit: EditState::default(),
            preview: None,
            editor: editor::EditorWorker::spawn(),
            edit_token: 0,
            source_id: 0,
            controls_height: 0.0,
            controls_expanded: false,
            styled_background: None,
            load_started: None,
            resize_started: None,
            ocr_started: None,
            preview_started: None,
            frames: 0,
            pending_open: None,
            open_rx: None,
            anno_open: false,
            anno_shape: None,
            anno_color: annotation::Color::Blue,
            anno_fill: None,
            anno_opacity: 1.0,
            anno_width: 1.0,
            annotations: Vec::new(),
            anno_drag: None,
            anno_log_sig: None,
            pending_switch: None,
            video: VideoPlayer::new(),
            video_tex: None,
            ocr_cacheable: true,
            info_open: false,
            info_channel: info::Channel::All,
            info_file_size: None,
            histogram: None,
            histogram_key: None,
            histogram_pending_key: None,
            histogram_token: 0,
            histogram_worker: HistogramWorker::spawn(),
            vlm_open: false,
            vlm_worker: VlmWorker::spawn(),
            vlm_token: 0,
            vlm_running: false,
            vlm_loading: false,
            vlm_messages: Vec::new(),
            vlm_chat_path: None,
            vlm_cache: HashMap::new(),
            vlm_prompt: String::new(),
            vlm_error: None,
            vlm_backend: None,
            vlm_pending: None,
            embed_worker: EmbeddingWorker::spawn(),
            embed_store: None,
            embed_store_dir: embedding_store::default_store_dir(),
            embed_gpu_rx: Some(embedding_panel::spawn_gpu_probe()),
            embed_gpu: None,
            embed_token: 0,
            embed_running: false,
            embed_batch: false,
            embed_progress: 0.0,
            embed_stage: String::new(),
            embed_pending: None,
            embed_batch_dir: None,
            embed_batch_recursive: false,
            embed_batch_raw: false,
            embed_batch_list: None,
            embed_auto_pending: None,
            embed_text_token: 0,
            embed_text_vector: None,
            similar_open: false,
            similar_text: String::new(),
            similar_pending: None,
            similar_token: 0,
            similar_vector_token: similar_panel::VECTOR_TOKEN_BASE,
            similar_vector_seq: 0,
            similar_running: false,
            similar_waiting_text: false,
            similar_rx: None,
            similar_stage: None,
            similar_cancel: None,
            similar_results: Vec::new(),
            similar_db_len: 0,
            similar_status: None,
        }
    }

    /// 登记启动时已在后台解码的图片：打开同一张图时不再重复提交解码。
    ///
    /// 令牌在这里预分配：后台提交用的是 (1, 1)，视图侧必须完全一致，
    /// 否则解码结果会被当成过期任务丢掉。
    pub fn set_preload(&mut self, path: PathBuf, started: Instant) {
        self.preload = Some(path);
        self.preload_started = Some(started);
        self.token = 1;
        self.content_version = 1;
    }

    /// 读取持久化设置，并把缓存容量等运行时状态同步到新设置。
    pub fn load_settings(&mut self, storage: Option<&dyn eframe::Storage>) {
        perf_scope!("读取设置");
        let saved = Settings::load(storage);
        if saved == self.settings {
            return;
        }
        eprintln!("[settings] 应用存档: {saved:?}");
        self.settings = saved;
        self.apply_cache_settings();
        self.ocr_cache.set_cap(self.settings.ocr_cache_cap);
    }

    /// 把当前设置写入持久化存储。
    pub fn persist_settings(&mut self, storage: &mut dyn eframe::Storage) {
        perf_scope!("写入设置");
        self.settings.save(storage);
        storage.flush();
        eprintln!("[settings] 已保存: {:?}", self.settings);
    }
}

impl PhotoViewer {
    /// 方向键与 PageUp/PageDown 切换图片。
    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        // Ctrl+E：计算当前图片的向量。输入框里打字时不触发。
        if !ctx.egui_wants_keyboard_input()
            && ctx.input(|i| i.modifiers.ctrl && i.key_pressed(egui::Key::E))
        {
            self.request_embed_single();
        }
        // Ctrl+F：打开或关闭相似度查找窗口。
        if !ctx.egui_wants_keyboard_input()
            && ctx.input(|i| i.modifiers.ctrl && i.key_pressed(egui::Key::F))
        {
            self.toggle_similar_window();
        }
        // 视频模式：空格切换播放/暂停，方向键不换图。
        if self.video.has_video() {
            if !self.settings_open
                && ctx.input(|i| i.key_pressed(egui::Key::Space))
            {
                self.toggle_video_playback();
            }
            return;
        }
        // 换图确认框弹出时忽略方向键，避免连按连切。
        if self.pending_switch.is_some() {
            return;
        }
        if self.settings_open {
            return;
        }
        // 识别进行中忽略换图快捷键。
        if self.ocr_running {
            return;
        }
        let previous = ctx.input(|i| {
            i.key_pressed(egui::Key::ArrowLeft) || i.key_pressed(egui::Key::PageUp)
        });
        let next = ctx.input(|i| {
            i.key_pressed(egui::Key::ArrowRight) || i.key_pressed(egui::Key::PageDown)
        });
        if previous {
            self.step(-1);
        }
        if next {
            self.step(1);
        }
    }

    /// 支持把图片拖进窗口。
    fn handle_drop(&mut self, ctx: &egui::Context) {
        let dropped: Vec<PathBuf> = ctx
            .input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect());
        if let Some(path) = dropped.into_iter().find(|path| path.is_file()) {
            self.open(&path);
        }
    }

    /// 控制栏是否显示：开启隐藏后，鼠标靠近窗口底边才唤出。
    fn controls_visible(&self, ctx: &egui::Context) -> bool {
        if !self.settings.hide_controls {
            return true;
        }
        let ppp = ctx.pixels_per_point();
        let viewport = ctx.viewport_rect();
        let Some(pos) = ctx.input(|i| i.pointer.hover_pos()) else {
            return false;
        };
        let in_x = pos.x >= viewport.min.x && pos.x <= viewport.max.x;
        in_x && pos.y >= viewport.max.y - BOTTOM_REVEAL_PX / ppp
    }
}
impl eframe::App for PhotoViewer {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        // 帧计时只在 debug 版本统计。
        #[cfg(debug_assertions)]
        let frame_started = Instant::now();
        let ctx = ui.ctx().clone();
        // 待打开的图片先在后台扫描目录，结果回来后再提交解码。
        self.pump_open();
        self.poll(&ctx);
        self.poll_video(&ctx);
        self.poll_ocr(&ctx);
        self.poll_vlm(&ctx);
        self.poll_embed(&ctx);
        self.poll_similar(&ctx);
        self.model_dl_poll(&ctx);
        self.poll_editor();
        self.poll_histogram();
        self.handle_shortcuts(&ctx);
        self.handle_drop(&ctx);

        let background = self.settings.background.color();
        // 背景色变了才重设配色：全局样式管窗口与弹出菜单，
        // 根 Ui 的样式管控制栏，两者一起换才不会有一帧的旧配色。
        if self.styled_background != Some(self.settings.background) {
            let bg = self.settings.background;
            ctx.global_style_mut(|style| apply_background_style(style, bg));
            apply_background_style(ui.style_mut(), bg);
            self.styled_background = Some(bg);
            eprintln!("[style] 配色跟随背景色: {}", bg.label());
        }
        // 先画控制栏：浮动窗口要按它的高度上移，避免互相遮挡。
        if self.controls_visible(&ctx) {
            let response = self.controls_panel(ui, background);
            self.controls_height = response.response.rect.height();
        }
        let _ = self.settings_window(&ctx);
        self.edit_window(&ctx);
        self.color_window(&ctx);
        self.annotation_window(&ctx);
        self.info_window(&ctx);
        self.ocr_popup(&ctx);
        self.vlm_panel(&ctx);
        self.vlm_cpu_confirm(&ctx);
        self.similar_panel(&ctx);
        self.similar_cpu_confirm(&ctx);
        self.embed_cpu_confirm(&ctx);
        self.embed_batch_confirm(&ctx);
        self.cache_clear_confirm_modal(&ctx);
        self.cpu_refuse_modal(&ctx);
        self.model_error_modal(&ctx);
        self.model_dl_confirm_modal(&ctx);
        self.model_dl_progress_modal(&ctx);
        // 换图确认框最后画，保证盖在其它浮动窗口之上。
        self.switch_confirm(&ctx);

        // 设置改动后立刻落盘，避免异常退出丢失。
        if self.settings_dirty {
            if let Some(storage) = frame.storage_mut() {
                self.persist_settings(storage);
            }
            self.settings_dirty = false;
        }

        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(background))
            .show(ui, |ui| self.canvas(ui));

        // 帧耗时：首帧与慢帧单独记录，用来定位界面卡顿。
        self.frames += 1;
        #[cfg(debug_assertions)]
        {
            let frame_ms = crate::perf::ms(frame_started.elapsed());
            if self.frames == 1 {
                perf_log!("首帧渲染完成，耗时 {:.2}ms", frame_ms);
            } else if frame_ms > SLOW_FRAME_MS {
                perf_log!("慢帧 #{} 耗时 {:.2}ms", self.frames, frame_ms);
            }
        }
    }

    /// 退出时保存设置（窗口位置/大小/最大化状态由 eframe 自行保存）。
    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        eprintln!("[settings] 退出前保存设置");
        self.settings.save(storage);
    }
}
