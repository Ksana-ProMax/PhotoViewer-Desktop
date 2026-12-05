//! embedding 交互：单张计算、批量计算、自动计算与 CPU 确认。

use super::*;

use super::widgets::window_frame;
use crate::embedding::EmbeddingEngine;
use crate::embedding_store::{self, EmbeddingStore};
use crate::embedding_worker;
use crate::gallery;
use crate::model_paths::ModelGroup;

/// 按勾选组合枚举批量计算的图片：未勾选 RAW 时去掉相机 RAW 文件。
fn batch_image_list(dir: &Path, recursive: bool, include_raw: bool) -> Vec<PathBuf> {
    let list = if recursive {
        gallery::list_images_recursive(dir)
    } else {
        gallery::list_images(dir)
    };
    if include_raw {
        return list;
    }
    list.into_iter()
        .filter(|path| !crate::raw::is_raw_path(path))
        .collect()
}

/// 后台探测 GPU 可用性：探测要建 DirectML 会话，放到界面上会卡住首帧。
pub(super) fn spawn_gpu_probe() -> Receiver<bool> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let gpu = EmbeddingEngine::gpu_available();
        eprintln!(
            "[embed] GPU 探测结果：{}",
            if gpu { "可用" } else { "不可用" }
        );
        let _ = tx.send(gpu);
    });
    rx
}

impl PhotoViewer {
    /// 计算向量的入口是否可用：需要已打开图片，且没有其它模型在跑。
    pub(super) fn embed_available(&self) -> bool {
        !self.video.has_video()
            && self.current_path.is_some()
            && self.embed_block_reason().is_none()
    }

    /// 计算向量被挡住的原因：没有原因时返回 None。
    pub(super) fn embed_block_reason(&self) -> Option<&'static str> {
        if self.embed_running {
            return Some("正在计算向量");
        }
        // 相似度查找要扫描整个记录库，期间不写入库。
        if self.similar_running {
            return Some("正在搜索相似图片");
        }
        if self.ocr_running {
            return Some("识别进行中");
        }
        if self.vlm_running || self.vlm_loading {
            return Some("AI 推理进行中");
        }
        None
    }

    /// 请求计算当前图片的向量。
    pub(super) fn request_embed_single(&mut self) {
        let Some(path) = self.current_path.clone() else {
            return;
        };
        if self.video.has_video() {
            eprintln!("[embed] 视频不支持向量计算");
            return;
        }
        if let Some(reason) = self.embed_block_reason() {
            eprintln!("[embed] {reason}，暂不计算向量");
            return;
        }
        // 权限预检：没有写权限就不算，算完也存不下。
        if let Err(err) = embedding_store::ensure_writable(&self.embed_store_dir) {
            eprintln!("[embed] 存储目录不可写，已放弃计算：{err}");
            self.status = Some(format!("无法保存向量：{err}"));
            return;
        }
        // 模型文件缺失时先确认下载：不让后台线程去报「模型无法使用」。
        if !self.ensure_models(ModelGroup::Embed, "向量计算") {
            return;
        }
        self.embed_pending = Some(EmbedRequest::Single(path));
        self.dispatch_embed_pending();
    }

    /// 请求批量计算当前文件夹里的所有图片。
    pub(super) fn request_embed_batch(&mut self) {
        let Some(path) = self.current_path.clone() else {
            return;
        };
        if self.video.has_video() {
            eprintln!("[embed] 视频不支持向量计算");
            return;
        }
        if let Some(reason) = self.embed_block_reason() {
            eprintln!("[embed] {reason}，暂不计算向量");
            return;
        }
        let dir = path
            .parent()
            .filter(|dir| !dir.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        // 模型文件缺失时先确认下载：不让后台线程去报「模型无法使用」。
        if !self.ensure_models(ModelGroup::Embed, "向量计算") {
            return;
        }
        // 本层没有图片也照常打开确认框：子文件夹里可能有图片。
        eprintln!("[embed] 批量计算请求，目录 {}", dir.display());
        self.embed_batch_dir = Some(dir.to_path_buf());
        self.embed_batch_recursive = false;
        self.embed_batch_raw = false;
        self.embed_batch_list = None;
    }

    /// 收起批量确认框：清掉目录、勾选状态与列表缓存。
    fn close_batch_confirm(&mut self) {
        self.embed_batch_dir = None;
        self.embed_batch_recursive = false;
        self.embed_batch_raw = false;
        self.embed_batch_list = None;
    }

    /// 提交挂起的请求：GPU 还没探测完就等着，没有 GPU 时交给 CPU 确认框。
    fn dispatch_embed_pending(&mut self) {
        let Some(request) = self.embed_pending.clone() else {
            return;
        };
        match self.embed_gpu {
            None => {
                self.status = Some("正在检测 GPU 支持，稍后开始计算".to_string());
                return;
            }
            // 没有 GPU：禁用 CPU 推理时直接拒绝，否则等 CPU 确认框给出结论。
            Some(false) => {
                if !self.allow_cpu() {
                    self.embed_pending = None;
                    self.close_batch_confirm();
                    self.refuse_cpu_inference("向量计算");
                }
                return;
            }
            Some(true) => {}
        }
        self.embed_pending = None;
        match request {
            EmbedRequest::Single(path) => self.start_embed_single(path, true),
            EmbedRequest::Batch(paths) => self.start_embed_batch(paths, true),
        }
    }

    /// 启动单张计算。
    fn start_embed_single(&mut self, path: PathBuf, prefer_gpu: bool) {
        self.embed_token += 1;
        let token = self.embed_token;
        self.embed_running = true;
        self.embed_batch = false;
        self.embed_progress = 0.0;
        self.embed_stage = "准备中".to_string();
        eprintln!("[embed] 开始计算向量 token={token} {}", path.display());
        self.embed_worker.embed_image(
            token,
            path,
            prefer_gpu,
            self.allow_cpu(),
            self.model_paths().embed(),
        );
    }

    /// 启动批量计算。
    fn start_embed_batch(&mut self, paths: Vec<PathBuf>, prefer_gpu: bool) {
        self.embed_token += 1;
        let token = self.embed_token;
        self.embed_running = true;
        self.embed_batch = true;
        self.embed_progress = 0.0;
        self.embed_stage = "准备中".to_string();
        eprintln!("[embed] 开始批量计算 token={token}，共 {} 张", paths.len());
        self.embed_worker.embed_folder(
            token,
            paths,
            prefer_gpu,
            self.allow_cpu(),
            self.model_paths().embed(),
        );
    }

    /// 取消在途的批量计算：令牌前进让在途结果过期。
    pub(super) fn embed_cancel(&mut self) {
        if !self.embed_running {
            return;
        }
        eprintln!("[embed] 取消在途的向量计算");
        self.embed_worker.cancel();
        self.embed_token += 1;
        self.embed_running = false;
        self.embed_batch = false;
        self.embed_progress = 0.0;
        self.embed_stage.clear();
    }

    /// 收取后台线程的计算结果：令牌不匹配的旧消息直接丢弃。
    pub(super) fn poll_embed(&mut self, ctx: &egui::Context) {
        let gpu_changed = self.poll_gpu_probe();
        while let Ok(msg) = self.embed_worker.msgs.try_recv() {
            match msg {
                embedding_worker::Msg::Progress {
                    token,
                    fraction,
                    label,
                } => {
                    if token != self.embed_token {
                        continue;
                    }
                    self.embed_progress = fraction;
                    self.embed_stage = label;
                    ctx.request_repaint_after(POLL_INTERVAL);
                }
                embedding_worker::Msg::LoadFailed { token, error } => {
                    // 检索用的临时向量与文本向量各有自己的令牌：按令牌收尾对应的状态。
                    if self.is_similar_vector_token(token) || token == self.embed_text_token {
                        self.similar_waiting_text = false;
                        self.similar_running = false;
                        self.similar_stage = None;
                        self.similar_status = Some(error.clone());
                    }
                    if token == self.embed_token {
                        self.embed_running = false;
                        self.embed_batch = false;
                        self.embed_progress = 0.0;
                        self.embed_stage.clear();
                    }
                    self.report_model_error(error);
                    ctx.request_repaint();
                }
                embedding_worker::Msg::ImageDone { token, result } => {
                    // 相似度查找的临时向量：只用于本次检索，不入库。
                    if self.is_similar_vector_token(token) {
                        self.similar_on_vector(result);
                        ctx.request_repaint();
                        continue;
                    }
                    if token != self.embed_token {
                        continue;
                    }
                    match result {
                        Ok(record) => self.insert_embed_record(record),
                        Err(err) => {
                            eprintln!("[embed] 计算失败：{err}");
                            self.status = Some(err);
                        }
                    }
                    // 批量任务由 FolderDone 收尾，单张任务到这里就结束。
                    if !self.embed_batch {
                        self.embed_running = false;
                        self.embed_progress = 0.0;
                        self.embed_stage.clear();
                    }
                    ctx.request_repaint();
                }
                embedding_worker::Msg::TextDone { token, result } => {
                    // 文本查询有自己的令牌：图片计算的令牌前进不会把它的结果丢掉。
                    if token == self.embed_text_token {
                        match result {
                            Ok(vector) => {
                                eprintln!("[embed] 文本向量计算完成，维度 {}", vector.len());
                                self.embed_text_vector = Some(vector);
                            }
                            Err(err) => {
                                eprintln!("[embed] 文本向量计算失败：{err}");
                                self.status = Some(err.clone());
                                // 相似度查找在等这条向量：失败要收尾，否则界面一直停在加载中。
                                if self.similar_waiting_text {
                                    eprintln!("[similar] 文本向量失败，检索收尾");
                                    self.similar_waiting_text = false;
                                    self.similar_running = false;
                                    self.similar_stage = None;
                                    self.similar_status = Some(err);
                                }
                            }
                        }
                        ctx.request_repaint();
                        continue;
                    }
                    if token != self.embed_token {
                        continue;
                    }
                    match result {
                        Ok(vector) => {
                            eprintln!("[embed] 文本向量计算完成，维度 {}", vector.len());
                        }
                        Err(err) => {
                            eprintln!("[embed] 文本向量计算失败：{err}");
                            self.status = Some(err);
                        }
                    }
                    self.embed_running = false;
                    ctx.request_repaint();
                }
                embedding_worker::Msg::FolderDone {
                    token,
                    count,
                    error,
                } => {
                    if token != self.embed_token {
                        continue;
                    }
                    self.embed_running = false;
                    self.embed_batch = false;
                    self.embed_progress = 0.0;
                    self.embed_stage.clear();
                    eprintln!("[embed] 批量计算结束，成功 {count} 张");
                    self.status = Some(format!("批量计算完成：{count} 张"));
                    if let Some(err) = error {
                        self.status = Some(err);
                    }
                    ctx.request_repaint();
                }
            }
        }
        if self.embed_running {
            ctx.request_repaint_after(POLL_INTERVAL);
        }
        if gpu_changed {
            ctx.request_repaint();
        }
        self.maybe_start_auto_embed();
    }

    /// 把计算结果写进记录库。
    fn insert_embed_record(&mut self, record: embedding_store::EmbeddingRecord) {
        let path = record.path.clone();
        let outcome = match self.embed_store_mut() {
            Some(store) => match store.insert(record) {
                Ok(()) => Ok(store.len()),
                Err(err) => Err(err),
            },
            None => Err("记录库未打开".to_string()),
        };
        match outcome {
            Ok(len) => eprintln!("[embed] 已入库 {}（库内 {len} 条）", path.display()),
            Err(err) => {
                eprintln!("[embed] 入库失败：{err}");
                self.status = Some(err);
            }
        }
    }

    /// 记录库：首次使用时才打开，避免启动就扫描日志。
    pub(super) fn embed_store_mut(&mut self) -> Option<&mut EmbeddingStore> {
        if self.embed_store.is_none() {
            let dir = self.embed_store_dir.clone();
            match EmbeddingStore::open(dir, self.settings.embed_db_cap) {
                Ok(store) => self.embed_store = Some(store),
                Err(err) => {
                    eprintln!("[embed] 打开记录库失败：{err}");
                    self.status = Some(err);
                    return None;
                }
            }
        }
        self.embed_store.as_mut()
    }

    /// 收取 GPU 探测结果：返回状态是否发生变化。
    fn poll_gpu_probe(&mut self) -> bool {
        if self.embed_gpu.is_some() {
            return false;
        }
        let Some(rx) = &self.embed_gpu_rx else {
            return false;
        };
        let Ok(gpu) = rx.try_recv() else {
            return false;
        };
        self.embed_gpu_rx = None;
        self.embed_gpu = Some(gpu);
        if !gpu && self.settings.auto_embed {
            // 没有 GPU 就不能自动计算：存档里的开关强制关掉。
            eprintln!("[embed] 没有可用 GPU，自动计算向量已强制关闭");
            self.settings.auto_embed = false;
            self.settings_dirty = true;
            self.status = Some("未检测到 GPU，已关闭自动计算向量".to_string());
        }
        // 探测结果到了，挂起的请求可以继续。
        self.dispatch_embed_pending();
        self.dispatch_similar_pending(None);
        true
    }

    /// CPU 计算确认框：确认后才开始计算，取消则不做任何事。
    pub(super) fn embed_cpu_confirm(&mut self, ctx: &egui::Context) {
        if self.embed_pending.is_none() || self.embed_gpu != Some(false) {
            return;
        }
        let bg = self.settings.background;
        let mut cancel = false;
        let mut confirm = false;
        let response = egui::Modal::new(egui::Id::unique("embed_cpu_confirm"))
            .frame(window_frame(ctx, bg))
            .show(ctx, |ui| {
                ui.label("当前没有可用的 GPU 推理后端，只能使用 CPU 计算向量。");
                ui.label("CPU 计算很慢，批量计算会让电脑卡死。是否继续？");
                ui.horizontal(|ui| {
                    if ui.button("取消").clicked() {
                        cancel = true;
                    }
                    if ui.button("继续计算").clicked() {
                        confirm = true;
                    }
                });
            });
        if confirm {
            let request = self.embed_pending.take();
            match request {
                Some(EmbedRequest::Single(path)) => self.start_embed_single(path, false),
                Some(EmbedRequest::Batch(paths)) => self.start_embed_batch(paths, false),
                None => {}
            }
            return;
        }
        if cancel || response.should_close() {
            eprintln!("[embed] 已取消 CPU 计算");
            self.embed_pending = None;
            self.close_batch_confirm();
        }
    }

    /// 批量计算的确认框：确认后才开始整个文件夹的计算。
    ///
    /// 列表按勾选组合枚举一次并缓存；勾选变化后下一帧重算。
    pub(super) fn embed_batch_confirm(&mut self, ctx: &egui::Context) {
        let Some(dir) = self.embed_batch_dir.clone() else {
            return;
        };
        if self.embed_batch_list.is_none() {
            let list = batch_image_list(&dir, self.embed_batch_recursive, self.embed_batch_raw);
            eprintln!(
                "[embed] 批量确认框列表：{} 张（子文件夹 {}，RAW {}）",
                list.len(),
                self.embed_batch_recursive,
                self.embed_batch_raw
            );
            self.embed_batch_list = Some(list);
        }
        let count = self.embed_batch_list.as_ref().map(|list| list.len()).unwrap_or(0);
        let bg = self.settings.background;
        let mut recursive = self.embed_batch_recursive;
        let mut raw = self.embed_batch_raw;
        let mut cancel = false;
        let mut confirm = false;
        let response = egui::Modal::new(egui::Id::unique("embed_batch_confirm"))
            .frame(window_frame(ctx, bg))
            .show(ctx, |ui| {
                let scope = if recursive {
                    "当前文件夹及其子文件夹"
                } else {
                    "当前文件夹"
                };
                ui.label(format!("将为{scope}里的 {count} 张图片计算向量。"));
                ui.checkbox(&mut recursive, "包含子文件夹的图片");
                ui.checkbox(&mut raw, "包含 RAW 文件");
                ui.label("批量计算期间不能使用其它模型，也不能覆盖原图。");
                ui.horizontal(|ui| {
                    if ui.button("取消").clicked() {
                        cancel = true;
                    }
                    if ui.button("开始计算").clicked() {
                        confirm = true;
                    }
                });
            });
        // 勾选变了：作废缓存，下一帧按新组合重新枚举。
        if recursive != self.embed_batch_recursive || raw != self.embed_batch_raw {
            self.embed_batch_recursive = recursive;
            self.embed_batch_raw = raw;
            self.embed_batch_list = None;
        }
        if confirm {
            // 确认时按当前勾选取列表：勾选刚翻开的这一帧缓存可能还没重算。
            let list = self
                .embed_batch_list
                .clone()
                .unwrap_or_else(|| batch_image_list(&dir, recursive, raw));
            self.close_batch_confirm();
            if list.is_empty() {
                eprintln!("[embed] 没有可计算向量的图片，已放弃批量计算");
                self.status = Some("没有可计算向量的图片".to_string());
                return;
            }
            // 批量开始前再预检一次权限：存不下就不算。
            if let Err(err) = embedding_store::ensure_writable(&self.embed_store_dir) {
                eprintln!("[embed] 存储目录不可写，已放弃批量计算：{err}");
                self.status = Some(format!("无法保存向量：{err}"));
                return;
            }
            self.embed_pending = Some(EmbedRequest::Batch(list));
            self.dispatch_embed_pending();
            return;
        }
        if cancel || response.should_close() {
            eprintln!("[embed] 已取消批量计算");
            self.close_batch_confirm();
        }
    }

    /// 提交一次文本向量计算：结果放在 `embed_text_vector` 里，文字搜索直接取用。
    ///
    /// 文本查询用独立的令牌，不会被图片计算的任务令牌前进丢掉。
    #[allow(dead_code)]
    pub(super) fn embed_text_query(&mut self, text: String) -> u64 {
        self.embed_text_token += 1;
        let token = self.embed_text_token;
        self.embed_text_vector = None;
        // 已知没有 GPU 时走 CPU；还不知道时先按 GPU 请求，引擎内部会自行回退。
        let prefer_gpu = self.embed_gpu != Some(false);
        eprintln!("[embed] 提交文本向量计算 token={token}：{text}");
        self.embed_worker.embed_text(
            token,
            text,
            prefer_gpu,
            self.allow_cpu(),
            self.model_paths().embed(),
        );
        token
    }

    /// 最近一次文本向量计算的结果：还没算完时是 None。
    #[allow(dead_code)]
    pub(super) fn embed_text_result(&self) -> Option<&[f32]> {
        self.embed_text_vector.as_deref()
    }

    /// 自动计算：打开图片后库里没有记录就排队。
    pub(super) fn embed_auto_request(&mut self, path: &Path) {
        if !self.settings.auto_embed {
            return;
        }
        // 库里已有这条记录就不用再算。
        if self
            .embed_store
            .as_ref()
            .is_some_and(|store| store.contains_path(path))
        {
            return;
        }
        if self.embed_auto_pending.as_deref() == Some(path) {
            return;
        }
        eprintln!("[embed] 自动计算排队：{}", path.display());
        self.embed_auto_pending = Some(path.to_path_buf());
        self.maybe_start_auto_embed();
    }

    /// 自动计算的排队处理：等 OCR/VLM 结束后再算，不打断其它模型。
    pub(super) fn maybe_start_auto_embed(&mut self) {
        let Some(path) = self.embed_auto_pending.clone() else {
            return;
        };
        if self.embed_running {
            return;
        }
        // 其它模型在跑就等：不能打断它们。
        if self.ocr_running || self.vlm_running || self.vlm_loading {
            return;
        }
        // 相似度查找期间不写库：搜索要扫描整个记录库。
        if self.similar_running {
            return;
        }
        // 没有 GPU 就不用自动计算。
        if self.embed_gpu != Some(true) {
            return;
        }
        self.embed_auto_pending = None;
        // 权限预检：没有写权限就不算。
        if let Err(err) = embedding_store::ensure_writable(&self.embed_store_dir) {
            eprintln!("[embed] 存储目录不可写，自动计算已放弃：{err}");
            self.status = Some(format!("无法保存向量：{err}"));
            return;
        }
        self.start_embed_single(path, true);
    }
}
