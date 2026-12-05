//! 相似度查找：文本与图片检索、全库扫描、结果展示与跳转。
//!
//! 检索分三个阶段在后台线程完成：读取全部向量、算相似度排序、逐张校验并回传结果；
//! 界面按阶段切换提示，并逐条追加已校验的结果。

use super::*;
use super::widgets::window_frame;

use crate::embedding::EMBED_DIM;
use crate::embedding_store::{self, EmbeddingRecord};
use crate::icons::{self, Icon};
use crate::model_paths::ModelGroup;
use crate::settings::{EMBED_TOP_K_MAX, EMBED_TOP_K_MIN};

use half::f16;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::channel;

/// 搜索文本的最大字符数。
pub(super) const MAX_TEXT_LEN: usize = 40;
/// 库内记录数达到该值时提示搜索会很慢。
pub(super) const BIG_DB_THRESHOLD: usize = 5000;
/// 库里没有图片数据时的提示。
pub(super) const NO_DATA_HINT: &str = "记录库里还没有图片数据，请先计算向量";
/// 临时向量请求的令牌基数：与向量计算、文本计算的令牌空间分开。
pub(super) const VECTOR_TOKEN_BASE: u64 = 1 << 40;
/// 缩略图的最大边长（像素）。
pub(super) const THUMB_SIZE: u32 = 64;
/// 结果行里缩略图的显示边长（点）。
const THUMB_BOX: f32 = 48.0;

/// 待处理的检索请求：等 GPU 探测结果或等用户确认后再提交。
#[derive(Clone)]
pub(super) enum SimilarRequest {
    /// 文本检索。
    Text(String),
    /// 图片检索：用当前图片的向量找相似图片。
    Image(PathBuf),
}

/// 一次检索的输入。
pub(super) struct SearchJob {
    /// 记录库目录。
    pub dir: PathBuf,
    /// 查询向量（已归一化）。
    pub query: Vec<f32>,
    /// 取前几条有效结果。
    pub top_k: usize,
    /// 需要排除的路径：图片检索时排除当前图片。
    pub exclude: Option<PathBuf>,
    /// 取消标志：置位后扫描尽快停止。
    pub cancel: Arc<AtomicBool>,
}

/// 扫描出的一条候选：路径、相似度与入库时的文件指纹。
#[derive(Clone)]
pub(super) struct Candidate {
    /// 原图路径。
    pub path: PathBuf,
    /// 与查询向量的余弦相似度。
    pub similarity: f32,
    /// 入库时的文件大小。
    pub file_size: u64,
    /// 入库时的 MD5。
    pub md5: [u8; 16],
}

/// 缩略图：RGBA8 像素。
pub(super) struct Thumb {
    /// 像素数据。
    pub pixels: Vec<u8>,
    /// 宽度。
    pub width: usize,
    /// 高度。
    pub height: usize,
}

/// 一条检索结果。
pub(super) struct SimilarHit {
    /// 原图路径。
    pub path: PathBuf,
    /// 图片名。
    pub name: String,
    /// 余弦相似度。
    pub similarity: f32,
    /// 缩略图。
    pub thumb: Option<Thumb>,
}

/// 界面上的结果行：缩略图纹理、名称、路径与相似度。
#[derive(Clone)]
pub(super) struct SimilarRow {
    /// 原图路径。
    pub path: PathBuf,
    /// 图片名。
    pub name: String,
    /// 余弦相似度。
    pub similarity: f32,
    /// 缩略图纹理。
    pub texture: Option<egui::TextureHandle>,
}

/// 检索结束后的结果。
pub(super) struct SearchOutcome {
    /// 命中的图片：流式检索时逐条回传，这里为空。
    #[allow(dead_code)]
    pub hits: Vec<SimilarHit>,
    /// 与文件不符被作废的记录路径。
    pub invalidated: Vec<PathBuf>,
    /// 扫描过的记录数。
    pub scanned: usize,
    /// 耗时（毫秒）。
    pub elapsed_ms: u64,
    /// 是否被取消。
    pub cancelled: bool,
    /// 失败原因。
    pub error: Option<String>,
}

/// 检索阶段：界面据此切换提示。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum SearchStage {
    /// 加载模型并读取全部 embedding。
    Loading,
    /// 计算相似度并排序。
    Ranking,
    /// 按相似度顺序逐张校验文件。
    Verifying,
}

/// 后台检索线程回传的消息。
pub(super) enum SearchMsg {
    /// 进入新阶段。
    Stage(SearchStage),
    /// 一条已校验通过的结果。
    Hit(SimilarHit),
    /// 检索结束：带作废记录与统计。
    Done(SearchOutcome),
}

/// 文件与入库记录的一致性。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum FileState {
    /// 一致：可以展示。
    Valid,
    /// 文件被改过：大小或 MD5 与入库时不同。
    Changed,
    /// 读不出文件：不存在、无权限或 IO 错误。
    Unreadable,
}

/// 校验搜索文本：不能为空，也不能超过 40 个字符。
pub(super) fn validate_similar_text(text: &str) -> Result<(), String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err("请输入搜索内容".to_string());
    }
    if trimmed.chars().count() > MAX_TEXT_LEN {
        return Err(format!("搜索内容不能超过 {MAX_TEXT_LEN} 个字符"));
    }
    Ok(())
}

/// 记录数达到阈值时要提示搜索会很慢。
pub(super) fn needs_big_db_hint(db_len: usize) -> bool {
    db_len >= BIG_DB_THRESHOLD
}

/// 图片检索是否可用：视频没有图片向量。
pub(super) fn similar_image_allowed(has_video: bool, has_path: bool) -> bool {
    !has_video && has_path
}

/// 校验磁盘文件是否仍与入库时一致：先比大小，再比 MD5。
pub(super) fn check_file(path: &Path, file_size: u64, md5: [u8; 16]) -> FileState {
    let Ok(meta) = std::fs::metadata(path) else {
        return FileState::Unreadable;
    };
    if meta.len() != file_size {
        return FileState::Changed;
    }
    match embedding_store::file_md5(path) {
        Ok(actual) if actual == md5 => FileState::Valid,
        Ok(_) => FileState::Changed,
        Err(_) => FileState::Unreadable,
    }
}

/// 按相似度从高到低排序。
fn sort_candidates(candidates: &mut [Candidate]) {
    candidates.sort_by(|a, b| {
        b.similarity
            .partial_cmp(&a.similarity)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
}

/// 按相似度顺序逐张校验：有效的交给回调，被改过的记录顺延到下一张。
///
/// 返回被作废的记录路径。读不出文件的候选只跳过、不作废：临时 IO 故障不该删掉库里的数据。
/// `stop` 返回 true 时提前结束（取消检索）。
fn verify_candidates(
    sorted: &[Candidate],
    k: usize,
    stop: &dyn Fn() -> bool,
    on_valid: &mut dyn FnMut(&Candidate),
) -> Vec<PathBuf> {
    let mut invalidated = Vec::new();
    let mut found = 0usize;
    for candidate in sorted {
        if found >= k || stop() {
            break;
        }
        match check_file(&candidate.path, candidate.file_size, candidate.md5) {
            FileState::Valid => {
                found += 1;
                on_valid(candidate);
            }
            FileState::Changed => invalidated.push(candidate.path.clone()),
            FileState::Unreadable => {}
        }
    }
    invalidated
}

/// 按相似度从高到低挑出前 k 条有效结果，被改过的记录顺延到下一张。
///
/// 返回 (有效结果, 被作废的记录路径)。
#[cfg(test)]
pub(super) fn select_valid(
    candidates: &mut [Candidate],
    k: usize,
) -> (Vec<Candidate>, Vec<PathBuf>) {
    sort_candidates(candidates);
    let mut hits = Vec::new();
    let invalidated = verify_candidates(candidates, k, &|| false, &mut |candidate| {
        hits.push(candidate.clone());
    });
    (hits, invalidated)
}

/// 候选 → 结果行：顺带解出缩略图。
fn hit_from(candidate: &Candidate) -> SimilarHit {
    let name = candidate
        .path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    SimilarHit {
        path: candidate.path.clone(),
        name,
        similarity: candidate.similarity,
        thumb: load_thumb(&candidate.path),
    }
}

/// 与 fp16 向量的点积：库内向量按 fp16 平铺在内存里。
fn dot_f16(query: &[f32], vector: &[f16]) -> f32 {
    query
        .iter()
        .zip(vector.iter())
        .map(|(q, v)| q * v.to_f32())
        .sum()
}

/// 分阶段检索：读取全部向量 → 算相似度排序 → 逐张校验并回传。
///
/// 向量按 fp16 平铺在内存里（十万条约 200 MB），先读完再算相似度，
/// 阶段边界清晰，磁盘也只顺序读一遍。命中通过 `SearchMsg::Hit` 逐条回传，
/// 返回值里的 `hits` 为空。
pub(super) fn run_search_staged(
    job: SearchJob,
    emit: &mut dyn FnMut(SearchMsg),
) -> SearchOutcome {
    let started = Instant::now();
    emit(SearchMsg::Stage(SearchStage::Loading));
    let mut candidates: Vec<Candidate> = Vec::new();
    let mut vectors: Vec<f16> = Vec::new();
    let mut scanned = 0usize;
    let mut cancelled = false;
    let result = embedding_store::scan_records(&job.dir, |record| {
        scanned += 1;
        // 每隔一批检查一次取消标志，读大库时要能及时停下。
        if scanned % 64 == 0 && job.cancel.load(Ordering::Relaxed) {
            cancelled = true;
            return false;
        }
        if job.exclude.as_deref() == Some(record.path.as_path()) {
            return true;
        }
        vectors.extend(record.vector.iter().map(|value| f16::from_f32(*value)));
        candidates.push(Candidate {
            path: record.path,
            similarity: 0.0,
            file_size: record.file_size,
            md5: record.md5,
        });
        true
    });
    if let Err(err) = result {
        eprintln!("[similar] 扫描记录库失败：{err}");
        return SearchOutcome {
            hits: Vec::new(),
            invalidated: Vec::new(),
            scanned,
            elapsed_ms: started.elapsed().as_millis() as u64,
            cancelled: false,
            error: Some(err),
        };
    }
    if cancelled {
        eprintln!("[similar] 读取已取消，已读 {scanned} 条");
        return SearchOutcome {
            hits: Vec::new(),
            invalidated: Vec::new(),
            scanned,
            elapsed_ms: started.elapsed().as_millis() as u64,
            cancelled: true,
            error: None,
        };
    }

    // 相似度：按平铺缓冲逐条点积。
    emit(SearchMsg::Stage(SearchStage::Ranking));
    for (index, (candidate, vector)) in candidates
        .iter_mut()
        .zip(vectors.chunks_exact(EMBED_DIM))
        .enumerate()
    {
        if index % 1024 == 0 && job.cancel.load(Ordering::Relaxed) {
            cancelled = true;
            break;
        }
        candidate.similarity = dot_f16(&job.query, vector);
    }
    drop(vectors);
    if cancelled {
        eprintln!("[similar] 相似度计算已取消");
        return SearchOutcome {
            hits: Vec::new(),
            invalidated: Vec::new(),
            scanned,
            elapsed_ms: started.elapsed().as_millis() as u64,
            cancelled: true,
            error: None,
        };
    }
    sort_candidates(&mut candidates);

    // 逐张校验：每校验完一张就回传一条。
    emit(SearchMsg::Stage(SearchStage::Verifying));
    let cancel = &job.cancel;
    let invalidated = verify_candidates(
        &candidates,
        job.top_k,
        &|| cancel.load(Ordering::Relaxed),
        &mut |candidate| emit(SearchMsg::Hit(hit_from(candidate))),
    );
    let cancelled = job.cancel.load(Ordering::Relaxed);
    if cancelled {
        eprintln!("[similar] 校验已取消");
    }
    SearchOutcome {
        hits: Vec::new(),
        invalidated,
        scanned,
        elapsed_ms: started.elapsed().as_millis() as u64,
        cancelled,
        error: None,
    }
}

/// 阻塞式检索：收集全部结果（测试与基准用）。
#[cfg(test)]
pub(super) fn run_search(job: SearchJob) -> SearchOutcome {
    let mut hits = Vec::new();
    let mut outcome = run_search_staged(job, &mut |msg| {
        if let SearchMsg::Hit(hit) = msg {
            hits.push(hit);
        }
    });
    outcome.hits = hits;
    outcome
}

/// 后台解码缩略图：先缩到小图，纹理留给界面线程建。
pub(super) fn load_thumb(path: &Path) -> Option<Thumb> {
    // 相机 RAW 走专用显影：库里若有 RAW 记录也要能画出缩略图。
    let decoded = crate::raw::decode_rgba(path).ok()?;
    // thumbnail 直接返回 RGBA8 的小图。
    let small = image::imageops::thumbnail(&decoded, THUMB_SIZE, THUMB_SIZE);
    Some(Thumb {
        width: small.width() as usize,
        height: small.height() as usize,
        pixels: small.into_raw(),
    })
}

impl PhotoViewer {
    /// 相似度查找入口是否可用：其它模型在跑时置灰。
    pub(super) fn similar_available(&self) -> bool {
        !self.embed_running && !self.ocr_running && !self.vlm_running && !self.vlm_loading
    }

    /// 图片检索是否可用：视频没有图片向量，不能用当前画面检索。
    pub(super) fn similar_image_available(&self) -> bool {
        similar_image_allowed(self.video.has_video(), self.current_path.is_some())
    }

    /// 打开或关闭相似度查找窗口：关闭时才清理结果。
    pub(super) fn toggle_similar_window(&mut self) {
        if self.similar_open {
            self.similar_close();
            return;
        }
        self.similar_open = true;
        self.similar_status = None;
        // 打开时读一次库内记录数：大库要提示搜索会很慢。
        self.similar_db_len = self.embed_store_mut().map(|store| store.len()).unwrap_or(0);
        eprintln!("[similar] 打开相似度查找窗口，库内 {} 条记录", self.similar_db_len);
    }

    /// 关闭查找窗口并清理结果：换图不会调用这里。
    pub(super) fn similar_close(&mut self) {
        self.similar_open = false;
        self.similar_results.clear();
        self.similar_text.clear();
        self.similar_status = None;
        self.similar_pending = None;
        self.similar_waiting_text = false;
        self.similar_stage = None;
        // 在途扫描没有结果可用，让它自己停下。
        if let Some(cancel) = self.similar_cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        self.similar_rx = None;
        self.similar_running = false;
        eprintln!("[similar] 关闭相似度查找窗口");
    }

    /// 库里是否有可比数据：没有数据时两个搜索入口都不可用。
    pub(super) fn similar_has_data(&self) -> bool {
        self.similar_db_len > 0
    }

    /// 文本检索：校验输入后提交。
    pub(super) fn request_similar_text(&mut self) {
        if self.similar_running {
            return;
        }
        let text = self.similar_text.trim().to_string();
        if let Err(err) = validate_similar_text(&text) {
            self.similar_status = Some(err);
            eprintln!("[similar] 搜索文本不合法，已拦下");
            return;
        }
        if !self.similar_has_data() {
            self.similar_status = Some(NO_DATA_HINT.to_string());
            eprintln!("[similar] 库里没有图片数据，文本检索已拦下");
            return;
        }
        if !self.similar_available() {
            self.similar_status = Some("其它模型正在运行，暂不能搜索".to_string());
            return;
        }
        // 模型文件缺失时先确认下载：不让后台线程去报「模型无法使用」。
        if !self.ensure_models(ModelGroup::Embed, "相似度查找") {
            return;
        }
        self.similar_pending = Some(SimilarRequest::Text(text));
        self.dispatch_similar_pending(None);
    }

    /// 图片检索：用当前图片的向量在库里找相似图片。
    pub(super) fn request_similar_image(&mut self) {
        if self.similar_running {
            return;
        }
        if !self.similar_has_data() {
            self.similar_status = Some(NO_DATA_HINT.to_string());
            eprintln!("[similar] 库里没有图片数据，图片检索已拦下");
            return;
        }
        if self.video.has_video() {
            self.similar_status = Some("视频不支持图片搜索".to_string());
            eprintln!("[similar] 视频不支持图片搜索");
            return;
        }
        let Some(path) = self.current_path.clone() else {
            self.similar_status = Some("没有可用的图片".to_string());
            return;
        };
        if !self.similar_available() {
            self.similar_status = Some("其它模型正在运行，暂不能搜索".to_string());
            return;
        }
        // 模型文件缺失时先确认下载：不让后台线程去报「模型无法使用」。
        if !self.ensure_models(ModelGroup::Embed, "相似度查找") {
            return;
        }
        // 库里已有记录：直接用它的向量。
        if let Some(record) = self
            .embed_store_mut()
            .and_then(|store| store.find_by_path(&path))
        {
            eprintln!("[similar] 图片检索：使用库内记录 {}", path.display());
            self.start_similar_scan(record.vector, Some(path));
            return;
        }
        // 库里没有：临时算一次向量，不入库。
        eprintln!("[similar] 图片检索：{} 不在库里，临时计算向量", path.display());
        self.similar_pending = Some(SimilarRequest::Image(path));
        self.dispatch_similar_pending(None);
    }

    /// 提交挂起的检索请求。
    ///
    /// `prefer_gpu` 为 None 时按 GPU 探测结果决定：还没探测完就等着，
    /// 没有 GPU 时交给 CPU 确认框；Some 时直接指定后端。
    pub(super) fn dispatch_similar_pending(&mut self, prefer_gpu: Option<bool>) {
        let Some(request) = self.similar_pending.clone() else {
            return;
        };
        if prefer_gpu.is_none() {
            match self.embed_gpu {
                None => {
                    self.similar_status = Some("正在检测 GPU 支持，稍后开始搜索".to_string());
                    return;
                }
                // 没有 GPU：禁用 CPU 推理时直接拒绝，否则等 CPU 确认框给出结论。
                Some(false) => {
                    if !self.allow_cpu() {
                        self.similar_pending = None;
                        self.refuse_cpu_inference("相似度搜索");
                    }
                    return;
                }
                Some(true) => {}
            }
        }
        self.similar_pending = None;
        let prefer_gpu = prefer_gpu.unwrap_or(true);
        // 模型加载与读库都算第一阶段：搜索栏里显示「加载中」。
        self.similar_stage = Some(SearchStage::Loading);
        match request {
            SimilarRequest::Text(text) => {
                self.similar_running = true;
                eprintln!("[similar] 提交文本检索：{text}");
                self.embed_text_query(text);
                self.similar_waiting_text = true;
            }
            SimilarRequest::Image(path) => {
                self.similar_running = true;
                self.similar_vector_token = VECTOR_TOKEN_BASE + self.similar_vector_seq;
                self.similar_vector_seq += 1;
                let token = self.similar_vector_token;
                eprintln!("[similar] 提交临时向量计算 token={token} {}", path.display());
                self.embed_worker.embed_image(
                    token,
                    path,
                    prefer_gpu,
                    self.allow_cpu(),
                    self.model_paths().embed(),
                );
            }
        }
    }

    /// 这条向量结果是不是相似度查找的临时向量。
    pub(super) fn is_similar_vector_token(&self, token: u64) -> bool {
        token >= VECTOR_TOKEN_BASE
    }

    /// 收到临时向量：直接开始扫描，结果不入库。
    pub(super) fn similar_on_vector(&mut self, result: Result<EmbeddingRecord, String>) {
        match result {
            Ok(record) => {
                eprintln!("[similar] 临时向量计算完成，维度 {}", record.vector.len());
                let exclude = Some(record.path.clone());
                self.start_similar_scan(record.vector, exclude);
            }
            Err(err) => {
                eprintln!("[similar] 临时向量计算失败：{err}");
                self.similar_status = Some(err);
                self.similar_running = false;
                self.similar_stage = None;
            }
        }
    }

    /// 启动后台检索：读库、算相似度与逐张校验都在后台线程完成。
    fn start_similar_scan(&mut self, query: Vec<f32>, exclude: Option<PathBuf>) {
        // 扫描前先把记录库打开：没有记录库时后台线程会找不到日志文件。
        self.embed_store_mut();
        self.similar_token += 1;
        let token = self.similar_token;
        let dir = self.embed_store_dir.clone();
        let top_k = self
            .settings
            .embed_top_k
            .clamp(EMBED_TOP_K_MIN, EMBED_TOP_K_MAX);
        let cancel = Arc::new(AtomicBool::new(false));
        self.similar_cancel = Some(Arc::clone(&cancel));
        let (tx, rx) = channel();
        self.similar_rx = Some(rx);
        self.similar_running = true;
        self.similar_stage = Some(SearchStage::Loading);
        self.similar_results.clear();
        eprintln!("[similar] 开始读取记录库 token={token}，取前 {top_k} 条");
        std::thread::spawn(move || {
            let mut send = |msg: SearchMsg| {
                let _ = tx.send((token, msg));
            };
            let outcome = run_search_staged(
                SearchJob {
                    dir,
                    query,
                    top_k,
                    exclude,
                    cancel,
                },
                &mut send,
            );
            send(SearchMsg::Done(outcome));
        });
    }

    /// 收取后台检索的消息，并接住文本向量的返回。
    pub(super) fn poll_similar(&mut self, ctx: &egui::Context) {
        // 文本向量算完：开始检索。只有在等文本向量时才复制，避免每帧复制向量。
        let text_vector = if self.similar_waiting_text {
            self.embed_text_result().map(|vector| vector.to_vec())
        } else {
            None
        };
        if self.similar_waiting_text
            && let Some(query) = text_vector
        {
            self.similar_waiting_text = false;
            self.start_similar_scan(query, None);
        }
        // 检索消息：阶段切换逐条处理，命中逐条上屏。
        let mut finished = None;
        let mut disconnected = false;
        if let Some(rx) = self.similar_rx.take() {
            loop {
                match rx.try_recv() {
                    // 令牌不匹配说明是过期消息，直接丢掉。
                    Ok((token, _)) if token != self.similar_token => continue,
                    Ok((_, msg)) => match msg {
                        SearchMsg::Stage(stage) => {
                            eprintln!("[similar] 进入阶段 {stage:?}");
                            self.similar_stage = Some(stage);
                            ctx.request_repaint();
                        }
                        SearchMsg::Hit(hit) => self.push_similar_hit(hit, ctx),
                        SearchMsg::Done(outcome) => finished = Some(outcome),
                    },
                    Err(std::sync::mpsc::TryRecvError::Empty) => {
                        self.similar_rx = Some(rx);
                        break;
                    }
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }
        if let Some(outcome) = finished {
            self.similar_running = false;
            self.similar_cancel = None;
            self.similar_stage = None;
            self.finish_similar(outcome, ctx);
        } else if disconnected {
            // 线程没有回传结束消息就退出了：不能让界面一直卡在检索中。
            eprintln!("[similar] 检索线程意外结束");
            self.similar_running = false;
            self.similar_cancel = None;
            self.similar_stage = None;
            self.similar_status = Some("检索意外中断".to_string());
        }
        if self.similar_running {
            ctx.request_repaint_after(POLL_INTERVAL);
        }
    }

    /// 追加一条已校验的结果行：缩略图纹理在这里建。
    fn push_similar_hit(&mut self, hit: SimilarHit, ctx: &egui::Context) {
        let texture = hit.thumb.map(|thumb| {
            let image = egui::ColorImage::from_rgba_unmultiplied(
                [thumb.width, thumb.height],
                &thumb.pixels,
            );
            ctx.load_texture(
                format!("similar:{}", hit.path.display()),
                image,
                egui::TextureOptions::LINEAR,
            )
        });
        eprintln!(
            "[similar] 校验通过并上屏：{}（相似度 {:.4}）",
            hit.path.display(),
            hit.similarity
        );
        self.similar_results.push(SimilarRow {
            path: hit.path,
            name: hit.name,
            similarity: hit.similarity,
            texture,
        });
        ctx.request_repaint();
    }

    /// 检索收尾：作废失效记录，必要时给出空结果提示。
    fn finish_similar(&mut self, outcome: SearchOutcome, ctx: &egui::Context) {
        if outcome.cancelled {
            eprintln!("[similar] 检索已取消");
            return;
        }
        if let Some(err) = outcome.error {
            eprintln!("[similar] 检索失败：{err}");
            self.similar_status = Some(err);
            return;
        }
        // 作废失效记录：文件被改过的记录从库里删掉。
        if !outcome.invalidated.is_empty() {
            for path in &outcome.invalidated {
                eprintln!("[similar] 记录与文件不符，作废：{}", path.display());
            }
            if let Some(store) = self.embed_store_mut() {
                for path in &outcome.invalidated {
                    match store.remove(path) {
                        Ok(true) => {
                            eprintln!("[similar] 已删除失效记录：{}", path.display());
                        }
                        Ok(false) => {}
                        Err(err) => eprintln!("[similar] 删除失效记录失败：{err}"),
                    }
                }
            }
            self.similar_db_len = self
                .embed_store
                .as_ref()
                .map(|store| store.len())
                .unwrap_or(self.similar_db_len);
        }
        eprintln!(
            "[similar] 检索完成：扫过 {} 条，用时 {} ms，命中 {} 条",
            outcome.scanned,
            outcome.elapsed_ms,
            self.similar_results.len()
        );
        if self.similar_results.is_empty() {
            self.similar_status = Some(if outcome.scanned == 0 {
                "库里没有可比数据".to_string()
            } else {
                "没有找到相似图片".to_string()
            });
        }
        ctx.request_repaint();
    }

    /// 相似度查找窗口：搜索栏、结果列表与大库提示。
    pub(super) fn similar_panel(&mut self, ctx: &egui::Context) {
        if !self.similar_open {
            return;
        }
        let bg = self.settings.background;
        let fg = bg.foreground();
        let mut open = self.similar_open;
        let mut close_clicked = false;
        let mut text = self.similar_text.clone();
        let mut do_text = false;
        let mut do_image = false;
        let mut open_path: Option<PathBuf> = None;
        // 库长度每帧刷新：算完向量或清空缓存后按钮状态要立刻跟上。
        if let Some(store) = self.embed_store.as_ref() {
            self.similar_db_len = store.len();
        }
        // 检索进行中、别的模型在跑或库里没有数据时，按钮置灰。
        let has_data = self.similar_has_data();
        let busy = self.similar_running || !self.similar_available() || !has_data;
        let image_ok = self.similar_image_available();
        let results = self.similar_results.clone();
        let status = self.similar_status.clone();
        let db_len = self.similar_db_len;
        // 第一阶段在搜索栏里提示加载，第二阶段在栏下提示搜索中。
        let loading = self.similar_stage == Some(SearchStage::Loading);
        let ranking = self.similar_stage == Some(SearchStage::Ranking);

        egui::Window::new("similar")
            .open(&mut open)
            .resizable(false)
            .movable(false)
            .title_bar(false)
            .frame(window_frame(ctx, bg))
            // 固定在窗口上方正中央。
            .anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, WINDOW_MARGIN))
            .default_width(560.0)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let width = (ui.available_width() - 200.0).max(120.0);
                    let field = ui.add(
                        egui::TextEdit::singleline(&mut text)
                            .desired_width(width)
                            .hint_text("输入描述，例如：一只猫坐在沙发上"),
                    );
                    if loading {
                        // 画在输入框右侧：输入框里有内容时也能看到。
                        ui.painter().text(
                            egui::pos2(field.rect.right() - 8.0, field.rect.center().y),
                            egui::Align2::RIGHT_CENTER,
                            "加载中…",
                            egui::FontId::proportional(13.0),
                            fg,
                        );
                    }
                    // 库里没有数据时按钮的悬停提示换成原因。
                    let text_tip = if has_data {
                        "按文字内容查找相似图片"
                    } else {
                        NO_DATA_HINT
                    };
                    if ui
                        .add_enabled(!busy, egui::Button::new("搜索"))
                        .on_hover_text(text_tip)
                        .clicked()
                    {
                        do_text = true;
                    }
                    let image_tip = if !has_data {
                        NO_DATA_HINT
                    } else if self.video.has_video() {
                        "视频不支持图片搜索"
                    } else {
                        "按当前图片查找相似图片"
                    };
                    if ui
                        .add_enabled(!busy && image_ok, egui::Button::new("图片搜索"))
                        .on_hover_text(image_tip)
                        .clicked()
                    {
                        do_image = true;
                    }
                    if icons::button(ui, Icon::Close, CLOSE_ICON_SIZE, fg, true)
                        .on_hover_text("关闭")
                        .clicked()
                    {
                        close_clicked = true;
                    }
                });
                if !has_data {
                    ui.label(NO_DATA_HINT);
                }
                if let Some(status) = &status {
                    ui.label(status);
                }
                if ranking {
                    ui.label("搜索中…");
                }
                ui.separator();
                // 结果：缩略图 + 图片名 + 路径 + 相似度。
                for (index, row) in results.iter().enumerate() {
                    let group = ui.horizontal(|ui| {
                        match &row.texture {
                            Some(texture) => {
                                ui.add(egui::Image::new(texture).fit_to_exact_size(egui::vec2(
                                    THUMB_BOX,
                                    THUMB_BOX,
                                )));
                            }
                            None => {
                                ui.allocate_exact_size(
                                    egui::vec2(THUMB_BOX, THUMB_BOX),
                                    egui::Sense::hover(),
                                );
                            }
                        }
                        ui.vertical(|ui| {
                            ui.label(&row.name);
                            ui.label(egui::RichText::new(row.path.to_string_lossy()).small());
                            ui.label(format!("相似度 {:.4}", row.similarity));
                        });
                    });
                    // 整行可点：点了就跳到这张图片。
                    let rect = group.response.rect;
                    let response = ui.interact(
                        rect,
                        ui.scope_id().with(("similar_row", index)),
                        egui::Sense::click(),
                    );
                    if response.on_hover_text("打开这张图片").clicked() {
                        open_path = Some(row.path.clone());
                    }
                }
                if !results.is_empty() {
                    ui.separator();
                }
                // 大库提示：记录太多时扫描要很久。
                if needs_big_db_hint(db_len) {
                    ui.label(format!(
                        "库内已有 {db_len} 条记录，搜索需要扫描整个记录库，可能耗时较长。"
                    ));
                }
            });

        self.similar_text = text;
        if close_clicked {
            self.similar_close();
            return;
        }
        self.similar_open = open;
        if !self.similar_open {
            self.similar_close();
            return;
        }
        if do_text {
            self.request_similar_text();
        }
        if do_image {
            self.request_similar_image();
        }
        if let Some(path) = open_path {
            eprintln!("[similar] 打开结果图片：{}", path.display());
            // 走原有的打开流程：未保存的编辑与注释确认不会被绕过。
            self.open(&path);
        }
    }

    /// CPU 计算确认框：没有 GPU 时先确认再计算向量。
    pub(super) fn similar_cpu_confirm(&mut self, ctx: &egui::Context) {
        if self.similar_pending.is_none() || self.embed_gpu != Some(false) {
            return;
        }
        let bg = self.settings.background;
        let mut cancel = false;
        let mut confirm = false;
        let response = egui::Modal::new(egui::Id::unique("similar_cpu_confirm"))
            .frame(window_frame(ctx, bg))
            .show(ctx, |ui| {
                ui.label("当前没有可用的 GPU 推理后端，只能使用 CPU 计算向量。");
                ui.label("CPU 计算很慢，相似度搜索会明显变慢。是否继续？");
                ui.horizontal(|ui| {
                    if ui.button("取消").clicked() {
                        cancel = true;
                    }
                    if ui.button("继续搜索").clicked() {
                        confirm = true;
                    }
                });
            });
        if confirm {
            self.dispatch_similar_pending(Some(false));
            return;
        }
        if cancel || response.should_close() {
            eprintln!("[similar] 已取消 CPU 搜索");
            self.similar_pending = None;
            self.similar_status = None;
        }
    }
}
