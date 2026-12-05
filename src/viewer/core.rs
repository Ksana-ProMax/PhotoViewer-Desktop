//! 数据流：打开与换图、后台加载、编辑与注释保存、OCR 识别。

use super::*;
use std::sync::mpsc::channel;

use crate::gallery;
use crate::loader;
use crate::model_paths::ModelGroup;

impl PhotoViewer {
    /// 打开指定图片，并把同目录图片作为前后切换的范围。
    ///
    /// 只登记路径就返回：目录扫描在后台完成，界面先画出来，加载期间显示「正在加载」。
    pub fn open(&mut self, path: &Path) {
        perf_scope!("打开图片");
        // 视频走独立的播放模式，不进入图片目录列表。
        if crate::video::is_video_path(path) {
            self.open_video(path);
            return;
        }
        // 识别进行中拒绝换图，避免结果与当前图片错位。
        if self.ocr_running {
            eprintln!("[open] 识别进行中，忽略打开请求");
            return;
        }
        // 换图前先处理未保存的注释：有注释时按设置自动保存或推迟等确认。
        if !self.prepare_switch(SwitchIntent::Open(path.to_path_buf())) {
            return;
        }
        // 退出视频模式：图片与视频互斥显示。
        self.close_video();
        // 换图前先处理未保存的编辑。
        self.finish_edits();
        // 登记待打开的图片，上一次未完成的扫描结果作废。
        self.pending_open = Some(path.to_path_buf());
        self.open_rx = None;
        // 清掉上一个目录的列表：扫描结果回来之前，前后切换没有意义。
        self.gallery.clear();
        self.index = 0;
        self.prefetched_focus = None;
        // 立刻给反馈：画面清空并提示「正在加载」。
        self.clear_display();
        self.loading = true;
        self.load_failed = false;
        self.status = None;
        eprintln!("[open] 已登记待打开图片 {}", path.display());
        // 首图不等目录扫描：先提交解码，扫描在后台并行。
        self.load_path(path.to_path_buf());
    }

    /// 打开视频：切换到视频模式，图片的编辑与注释功能随之关闭。
    pub(super) fn open_video(&mut self, path: &Path) {
        perf_scope!("打开视频");
        // 换图前先处理未保存的注释：有注释时按设置自动保存或推迟等确认。
        if !self.prepare_switch(SwitchIntent::Open(path.to_path_buf())) {
            return;
        }
        // 视频与图片互斥：先退出图片模式的残留状态。
        self.finish_edits();
        self.clear_annotations();
        self.close_panels();
        self.clear_ocr_view();
        self.cancel_ocr();
        // 视频帧的识别结果不进缓存。
        self.ocr_cacheable = false;
        self.source = None;
        self.tex = None;
        self.tex_px = [0, 0];
        self.video_tex = None;
        // 视频模式不占用图片路径。
        self.current_path = None;
        self.clear_display();
        self.loading = true;
        self.load_failed = false;
        self.status = None;
        match self.video.open(path) {
            Ok(()) => {
                eprintln!("[video] 已登记待打开视频 {}", path.display());
            }
            Err(err) => {
                eprintln!("[video] 打开失败: {err}");
                self.loading = false;
                self.load_failed = true;
                self.status = Some(err);
            }
        }
    }

    /// 退出视频模式：停止播放并清掉视频相关状态。
    pub(super) fn close_video(&mut self) {
        if !self.video.has_video() {
            return;
        }
        eprintln!("[video] 退出视频模式");
        self.video.close();
        self.video_tex = None;
        self.clear_ocr_view();
    }

    /// 播放/暂停切换：恢复播放时永久清空本页的识别结果。
    pub(super) fn toggle_video_playback(&mut self) {
        if self.video.is_playing() {
            self.video.pause();
            return;
        }
        self.video.play();
        // 恢复播放后本页识别结果永久作废，且结果不进缓存。
        self.clear_ocr_view();
        self.cancel_ocr();
    }

    /// 处理待打开的图片：目录扫描在后台线程，结果回来后再提交解码。
    pub(super) fn pump_open(&mut self) {
        // 发起后台扫描。
        if let Some(path) = self.pending_open.take() {
            self.start_open_scan(path);
        }
        // 扫描还没结束就先等着，画面保持加载提示。
        let Some(rx) = &self.open_rx else {
            return;
        };
        let result = match rx.try_recv() {
            Ok(result) => result,
            // 扫描还在进行。
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            // 扫描线程异常退出：按打开失败处理，不让界面一直卡在加载中。
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                Err("目录扫描中断".to_string())
            }
        };
        self.open_rx = None;
        match result {
            Ok(gallery) => {
                self.gallery = gallery;
                // 索引按当前显示的图片定位：列表可能不是这次打开时扫描的那一批。
                self.index = self
                    .current_path
                    .as_ref()
                    .and_then(|path| self.gallery.iter().position(|item| item == path))
                    .unwrap_or(0);
                self.prefetched_focus = None;
                self.apply_cache_settings();
                // 列表就位：这时才能算前后邻居。
                self.prefetch_neighbors();
            }
            Err(err) => {
                eprintln!("[open] 打开失败: {err}");
                self.loading = false;
                self.load_failed = true;
                self.status = Some("图片加载失败".to_string());
            }
        }
    }

    /// 后台扫描目录，得到同目录图片列表。
    pub(super) fn start_open_scan(&mut self, path: PathBuf) {
        let (tx, rx) = channel();
        self.open_rx = Some(rx);
        std::thread::spawn(move || {
            // 文件不存在或不是普通文件，直接算打开失败。
            if !path.is_file() {
                let _ = tx.send(Err(format!("文件不存在: {}", path.display())));
                return;
            }
            let dir = path
                .parent()
                .filter(|dir| !dir.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            let gallery = gallery::list_images(dir);
            let _ = tx.send(Ok(gallery));
        });
    }

    /// 清空当前画面：换图与加载期间只显示加载提示。
    pub(super) fn clear_display(&mut self) {
        self.source = None;
        self.tex = None;
        self.tex_px = [0, 0];
        self.want_px = None;
        self.want_since = None;
        self.resizing = false;
        self.texture_stale = false;
        self.content_size = [0, 0];
    }

    /// 复位视图：缩放回到初始设定（适配视口），平移与锚点清零。
    pub(super) fn reset_view(&mut self) {
        // 缩放不跨图片延续：新图按打开时的初始设定显示。
        if self.zoom_manual {
            eprintln!(
                "[zoom] 复位缩放到初始设定: {}% -> 适配视口",
                self.zoom_target
            );
        }
        self.zoom_manual = false;
        self.zoom = 100.0;
        self.zoom_target = 100.0;
        self.zoom_base = 100.0;
        self.zoom_anchor = None;
        self.pan = egui::Vec2::ZERO;
        self.pan_drag = egui::Vec2::ZERO;
    }

    /// 重新加载当前列表项（前后切换时用）。
    pub(super) fn load_current(&mut self) {
        let Some(path) = self.gallery.get(self.index).cloned() else {
            return;
        };
        self.load_path(path);
    }

    /// 加载指定路径的图片：复位视图并提交解码。
    ///
    /// 解码与目录扫描互不依赖：首图不必等列表建好。
    pub(super) fn load_path(&mut self, path: PathBuf) {
        perf_scope!("加载图片");
        // 启动时首图已在后台解码：令牌已经预分配，这里不能再自增。
        let preloaded = self.preload.as_deref() == Some(path.as_path());
        self.preload = None;
        if preloaded {
            // 端到端从真正提交解码的那一刻算起。
            self.load_started = self.preload_started.take();
        } else {
            // 记下发起时刻，用于在解码回调里算端到端耗时。
            self.load_started = Some(Instant::now());
            self.token += 1;
            self.content_version += 1;
        }
        self.current_path = Some(path.clone());
        self.clear_display();
        self.loading = true;
        self.load_failed = false;
        self.status = None;
        // 换图即回到打开时的初始设定，缩放不延续上一张。
        eprintln!("[zoom] 换图 {}: 缩放复位为初始设定", self.current_name());
        self.reset_view();
        // 换图后设置与编辑窗口自动收起，避免遮挡新图。
        self.close_panels();
        // 换图后编辑状态清空，预览不再适用。
        self.edit = EditState::default();
        self.preview = None;
        self.edit_token += 1;
        // 换图后注释清空：注释只属于当前图片。
        self.clear_annotations();
        self.restore_ocr_boxes();
        if preloaded {
            eprintln!("[load] 首图已在后台解码，直接等待结果");
        } else {
            self.loader.load(self.token, self.content_version, path);
        }
    }

    /// 换图后从缓存恢复该图片的识别结果；没有缓存则清空画框。
    pub(super) fn restore_ocr_boxes(&mut self) {
        self.ocr_selected = None;
        self.ocr_popup_open = false;
        let path = self.current_path.clone();
        self.ocr_boxes = match path {
            Some(path) => self
                .ocr_cache
                .get(&path)
                .cloned()
                .unwrap_or_default(),
            None => Vec::new(),
        };
    }

    /// 识别结果是否允许写入缓存：视频帧与编辑中的预览都不写。
    pub(super) fn ocr_cache_allowed(&self) -> bool {
        self.ocr_cacheable && self.preview.is_none()
    }

    /// 当前显示内容的文件路径：视频模式是视频文件，否则是当前图片。
    pub(super) fn current_content_path(&self) -> Option<PathBuf> {
        if self.video.has_video() {
            self.video.path()
        } else {
            self.current_path.clone()
        }
    }

    /// 当前显示的图片：编辑预览优先，否则是原图。
    pub(super) fn display_image(&self) -> Option<Arc<RgbaImage>> {
        self.preview.clone().or_else(|| self.source.clone())
    }

    /// 加载中的提示文字：失败优先提示失败，否则提示正在加载。
    pub(super) fn loading_hint(&self) -> &'static str {
        if self.load_failed {
            "图片加载失败"
        } else {
            "正在加载…"
        }
    }

    /// 画布上没有图片时的提示文字。
    pub(super) fn empty_hint(&self) -> &'static str {
        if self.load_failed {
            "图片加载失败"
        } else if self.loading {
            "正在加载…"
        } else {
            "拖放图片到窗口，或点击下方『打开图片』"
        }
    }

    /// 视频画面的提示文字：失败优先提示失败，否则提示正在加载。
    pub(super) fn video_hint(&self) -> &'static str {
        if self.load_failed {
            "视频加载失败"
        } else {
            "正在加载视频…"
        }
    }

    /// 内容尺寸：编辑后的全分辨率结果优先，否则用显示图片的尺寸。
    pub(super) fn content_of(&self, display: &RgbaImage) -> [usize; 2] {
        if self.content_size[0] == 0 || self.content_size[1] == 0 {
            [display.width() as usize, display.height() as usize]
        } else {
            self.content_size
        }
    }

    /// 更换显示内容并重建纹理。
    pub(super) fn set_display(&mut self, image: Arc<RgbaImage>) {
        self.content_version += 1;
        self.mark_texture_stale();
        self.loader.replace(self.token, self.content_version, image);
    }

    /// 标记纹理待更新：保留旧纹理继续显示，新纹理就绪后无缝替换。
    pub(super) fn mark_texture_stale(&mut self) {
        self.tex_px = [0, 0];
        self.texture_stale = true;
    }

    /// 按当前编辑参数提交预览渲染，结果由后台线程回传。
    pub(super) fn refresh_preview(&mut self) {
        let Some(source) = self.source.clone() else {
            return;
        };
        // 令牌前进，在途的旧结果自动作废。
        self.edit_token += 1;
        // 参数回到默认时不再需要预览，直接显示原图。
        if !self.edit.is_modified() {
            self.preview = None;
            self.content_size = [source.width() as usize, source.height() as usize];
            self.set_display(source);
            return;
        }
        let (width, height) = self.edit.output_size(source.width(), source.height());
        self.content_size = [width as usize, height as usize];
        // 记下发起时刻，用于在预览回调里算端到端耗时。
        self.preview_started = Some(Instant::now());
        self.editor
            .render(self.edit_token, self.source_id, source, self.edit);
    }

    /// 收取后台渲染出的编辑预览。
    pub(super) fn poll_editor(&mut self) {
        while let Ok(msg) = self.editor.msgs.try_recv() {
            match msg {
                editor::Msg::Rendered { token, image } => {
                    if token != self.edit_token {
                        continue;
                    }
                    eprintln!("[edit] 预览就绪 {}x{}", image.width(), image.height());
                    // 端到端：从改参数到预览就绪。
                    perf_since!(
                        self.preview_started,
                        "编辑预览就绪 {}x{}",
                        image.width(),
                        image.height()
                    );
                    self.preview = Some(image.clone());
                    self.set_display(image);
                }
            }
        }
    }

    /// 清空当前图片的识别结果：图片被编辑后旧坐标失效。
    pub(super) fn clear_ocr(&mut self) {
        self.clear_ocr_view();
        if let Some(path) = &self.current_path {
            self.ocr_cache.remove(path);
        }
        // 在途的识别同样作废，否则旧坐标会画到新图上。
        self.cancel_ocr();
    }

    /// 清空画面上的识别结果，不动缓存：视频页的结果不入缓存也不再恢复。
    pub(super) fn clear_ocr_view(&mut self) {
        if !self.ocr_boxes.is_empty() {
            eprintln!("[ocr] 清空画面识别结果 {} 个区域", self.ocr_boxes.len());
        }
        self.ocr_boxes.clear();
        self.ocr_selected = None;
        self.ocr_popup_open = false;
    }

    /// 作废在途的识别任务：结果回来时不再上屏。
    pub(super) fn cancel_ocr(&mut self) {
        if !self.ocr_running {
            return;
        }
        eprintln!("[ocr] 作废在途的识别任务");
        self.ocr_running = false;
        self.ocr_progress = 0.0;
        self.ocr_stage.clear();
        self.ocr_token += 1;
    }

    /// 保存编辑结果并覆盖原图。
    pub(super) fn save_edits(&mut self) {
        perf_scope!("保存编辑");
        // 向量计算期间不能覆盖原图：算出来的向量会与磁盘上的文件对不上。
        if self.embed_running {
            eprintln!("[edit] 向量计算进行中，拒绝覆盖原图");
            self.status = Some("正在计算向量，暂不能覆盖原图".to_string());
            return;
        }
        let Some(path) = self.current_path.clone() else {
            return;
        };
        let Some(source) = self.source.clone() else {
            return;
        };
        if !self.edit.is_modified() {
            self.status = Some("没有需要保存的修改".to_string());
            return;
        }
        let edited = self.edit.apply(source.as_ref());
        let raw_file = crate::raw::is_raw_path(&path);
        let target = overwrite_target(&path, "_edited");
        if raw_file && target.exists() {
            eprintln!("[edit] 副本已存在，将被覆盖: {}", target.display());
        }
        match editor::save_to(&target, &edited) {
            Ok(()) => {
                eprintln!(
                    "[edit] 已保存 {} ({}x{})",
                    target.display(),
                    edited.width(),
                    edited.height()
                );
                let edited = Arc::new(edited);
                self.source = Some(edited.clone());
                self.preview = None;
                self.edit = EditState::default();
                self.source_id += 1;
                self.edit_token += 1;
                self.content_size = [edited.width() as usize, edited.height() as usize];
                // 原文件已改写，缓存里的旧图必须失效；RAW 副本不改原文件，缓存仍然有效。
                if !raw_file {
                    self.loader.invalidate(&path);
                }
                self.set_display(edited);
                self.clear_ocr();
                self.status = Some(if raw_file {
                    format!("RAW 原文件未改动，已另存为 {}", file_name_of(&target))
                } else {
                    "已保存并覆盖原图".to_string()
                });
            }
            Err(err) => {
                eprintln!("[edit] 保存失败: {err}");
                self.status = Some(err);
            }
        }
    }

    /// 放弃当前所有编辑，恢复原图。
    pub(super) fn discard_edits(&mut self) {
        eprintln!("[edit] 放弃当前编辑");
        self.edit = EditState::default();
        self.preview = None;
        self.edit_token += 1;
        if let Some(source) = self.source.clone() {
            self.content_size = [source.width() as usize, source.height() as usize];
            self.set_display(source);
        }
        self.clear_ocr();
    }

    /// 换图前处理未保存的编辑：按设置自动保存或放弃。
    pub(super) fn finish_edits(&mut self) {
        if !self.edit.is_modified() {
            return;
        }
        // 向量计算期间不能覆盖原图：自动保存也要让路。
        if self.embed_running {
            eprintln!("[edit] 向量计算进行中，跳过自动保存");
            self.discard_edits();
            return;
        }
        if self.settings.auto_save_edit {
            eprintln!("[edit] 自动保存开启，换图前保存");
            self.save_edits();
        } else {
            self.discard_edits();
        }
    }

    /// 当前文件是否是相机 RAW：RAW 不能重新编码，写回原图的入口要禁用。
    pub(super) fn current_is_raw(&self) -> bool {
        self.current_path
            .as_deref()
            .is_some_and(crate::raw::is_raw_path)
    }

    /// 另存为副本：把当前编辑结果写成同目录的副本，原文件不动。
    pub(super) fn save_edit_copy(&mut self) {
        perf_scope!("另存为副本");
        let Some(path) = self.current_path.clone() else {
            return;
        };
        let Some(source) = self.source.clone() else {
            return;
        };
        if !self.edit.is_modified() {
            self.status = Some("没有需要保存的修改".to_string());
            return;
        }
        let edited = self.edit.apply(source.as_ref());
        let target = copy_target(&path, "_edited");
        if target.exists() {
            eprintln!("[copy] 副本已存在，将被覆盖: {}", target.display());
        }
        match editor::save_to(&target, &edited) {
            Ok(()) => {
                eprintln!(
                    "[copy] 已另存为 {} ({}x{})",
                    target.display(),
                    edited.width(),
                    edited.height()
                );
                let name = target
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                self.status = Some(format!("已另存为 {name}"));
            }
            Err(err) => {
                eprintln!("[copy] 另存为失败: {err}");
                self.status = Some(err);
            }
        }
    }

    /// 收起浮动窗口：设置、编辑与注释面板在换图时关闭。
    pub(super) fn close_panels(&mut self) {
        if self.settings_open || self.edit_open || self.anno_open || self.color_open {
            eprintln!("[ui] 换图，自动关闭设置、编辑、颜色调整与注释窗口");
        }
        self.settings_open = false;
        self.edit_open = false;
        self.anno_open = false;
        self.color_open = false;
        self.anno_shape = None;
        // 换图后取消在途推理并清空对话：旧图的回答不带到新图。
        self.vlm_reset();
    }

    /// 清空当前图片的注释，并退出注释模式。
    pub(super) fn clear_annotations(&mut self) {
        if !self.annotations.is_empty() {
            eprintln!("[anno] 清空 {} 条注释", self.annotations.len());
        }
        self.annotations.clear();
        self.anno_shape = None;
        self.anno_drag = None;
        self.anno_log_sig = None;
    }

    /// 换图前的注释处理：无注释直接放行，有注释则推迟等待用户确认。
    ///
    /// 返回 false 表示换图被推迟，换图请求已记在 `pending_switch` 里。
    pub(super) fn prepare_switch(&mut self, intent: SwitchIntent) -> bool {
        if self.annotations.is_empty() {
            return true;
        }
        eprintln!("[anno] 存在未保存的注释，换图推迟等待确认");
        self.pending_switch = Some(intent);
        false
    }

    /// 保存注释并覆盖原图：底图取当前编辑结果，注释就地绘制后写盘。
    pub(super) fn save_annotations(&mut self) {
        perf_scope!("保存注释");
        // 向量计算期间不能覆盖原图：算出来的向量会与磁盘上的文件对不上。
        if self.embed_running {
            eprintln!("[anno] 向量计算进行中，拒绝覆盖原图");
            self.status = Some("正在计算向量，暂不能覆盖原图".to_string());
            return;
        }
        if self.annotations.is_empty() {
            self.status = Some("没有需要保存的注释".to_string());
            return;
        }
        let Some(path) = self.current_path.clone() else {
            return;
        };
        let Some(source) = self.source.clone() else {
            return;
        };
        // 底图用编辑后的结果，保证写回文件的内容与屏幕一致。
        let mut composed = self.edit.apply(source.as_ref());
        if self.edit.is_modified() {
            eprintln!("[anno] 保存注释时一并写入未保存的编辑");
        }
        annotation::draw_on_image(&mut composed, &self.annotations);
        let raw_file = crate::raw::is_raw_path(&path);
        let target = overwrite_target(&path, "_annotated");
        if raw_file && target.exists() {
            eprintln!("[anno] 副本已存在，将被覆盖: {}", target.display());
        }
        match editor::save_to(&target, &composed) {
            Ok(()) => {
                eprintln!(
                    "[anno] 已保存 {} ({}x{})",
                    target.display(),
                    composed.width(),
                    composed.height()
                );
                let composed = Arc::new(composed);
                self.source = Some(composed.clone());
                self.preview = None;
                self.edit = EditState::default();
                self.source_id += 1;
                self.edit_token += 1;
                self.content_size = [composed.width() as usize, composed.height() as usize];
                // 原文件已改写，缓存里的旧图必须失效；RAW 副本不改原文件，缓存仍然有效。
                if !raw_file {
                    self.loader.invalidate(&path);
                }
                self.set_display(composed);
                self.clear_ocr();
                // 注释已经写进文件，列表清空。
                self.annotations.clear();
                self.anno_drag = None;
                self.status = Some(if raw_file {
                    format!("RAW 原文件未改动，已另存为 {}", file_name_of(&target))
                } else {
                    "已保存注释并覆盖原图".to_string()
                });
            }
            Err(err) => {
                eprintln!("[anno] 保存失败: {err}");
                self.status = Some(err);
            }
        }
    }

    /// 另存为副本：把注释画到当前编辑结果上写成同目录副本，原图与注释列表都不动。
    pub(super) fn save_annotation_copy(&mut self) {
        perf_scope!("另存注释副本");
        if self.annotations.is_empty() {
            self.status = Some("没有需要保存的注释".to_string());
            return;
        }
        let Some(path) = self.current_path.clone() else {
            return;
        };
        let Some(source) = self.source.clone() else {
            return;
        };
        // 底图用编辑后的结果，保证副本内容与屏幕一致。
        let mut composed = self.edit.apply(source.as_ref());
        annotation::draw_on_image(&mut composed, &self.annotations);
        let target = copy_target(&path, "_annotated");
        if target.exists() {
            eprintln!("[anno] 副本已存在，将被覆盖: {}", target.display());
        }
        match editor::save_to(&target, &composed) {
            Ok(()) => {
                eprintln!(
                    "[anno] 已另存为 {} ({}x{})",
                    target.display(),
                    composed.width(),
                    composed.height()
                );
                let name = target
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                self.status = Some(format!("已另存为 {name}"));
            }
            Err(err) => {
                eprintln!("[anno] 另存为失败: {err}");
                self.status = Some(err);
            }
        }
    }

    /// 前后切换同目录图片：到首尾就停住，不循环。返回是否真的换了图。
    pub(super) fn step(&mut self, delta: i32) -> bool {
        perf_scope!("切换图片");
        if self.gallery.len() < 2 {
            return false;
        }
        // 识别进行中禁止换图，避免结果与当前图片错位。
        if self.ocr_running {
            eprintln!("[switch] 识别进行中，忽略换图请求");
            return false;
        }
        let len = self.gallery.len() as i32;
        // 换图前先处理未保存的注释：有注释时按设置自动保存或推迟等确认。
        if !self.prepare_switch(SwitchIntent::Step(delta)) {
            return false;
        }
        // 换图前先处理未保存的编辑。
        self.finish_edits();
        // 首尾不循环：越界就停在边界上。
        let next = (self.index as i32 + delta).clamp(0, len - 1);
        if next == self.index as i32 {
            eprintln!(
                "[switch] 已在边界，停留于 {}/{} {}",
                self.index + 1,
                self.gallery.len(),
                self.current_name()
            );
            return false;
        }
        self.index = next as usize;
        eprintln!(
            "[switch] {}/{} {}",
            self.index + 1,
            self.gallery.len(),
            self.current_name()
        );
        self.load_current();
        true
    }

    /// 当前图片的文件名，用于日志与状态栏。
    pub(super) fn current_name(&self) -> String {
        self.current_path
            .as_ref()
            .and_then(|path| path.file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    /// 后台静默预取前后若干张图片，并写入缓存。
    ///
    /// 首图还在解码时先不预取：冷启动时磁盘是瓶颈，别让邻图跟首图抢带宽。
    pub(super) fn prefetch_neighbors(&mut self) {
        if self.loading {
            return;
        }
        let count = self.settings.cache_count;
        let len = self.gallery.len();
        if len == 0 || count == 0 {
            return;
        }
        // 同一张图不重复预取。
        if self.prefetched_focus == Some(self.index) {
            return;
        }
        self.prefetched_focus = Some(self.index);
        self.loader.set_focus(self.index);
        let mut wanted: Vec<PathBuf> = Vec::new();
        // 列表不循环：前后邻居越界即停。
        for distance in 1..=count {
            let next = self.index.checked_add(distance).filter(|i| *i < len);
            let prev = self.index.checked_sub(distance);
            if next.is_none() && prev.is_none() {
                break;
            }
            if let Some(next) = next {
                wanted.push(self.gallery[next].clone());
            }
            if let Some(prev) = prev
                && Some(prev) != next
            {
                wanted.push(self.gallery[prev].clone());
            }
        }
        let queued = wanted.len();
        for path in wanted {
            self.loader.prefetch(self.index, path);
        }
        eprintln!(
            "[prefetch] queued {queued} images, cached {}",
            self.loader.cached_count()
        );
    }

    /// 把设置中的缓存张数同步到缓存容量。
    pub(super) fn apply_cache_settings(&mut self) {
        self.loader.set_cache_cap(self.settings.cache_count * 2 + 3);
    }

    /// 收取后台线程的解码与缩放结果。
    pub(super) fn poll(&mut self, ctx: &egui::Context) {
        while let Ok(msg) = self.loader.msgs.try_recv() {
            match msg {
                loader::Msg::Decoded { token, result } => {
                    if token != self.token {
                        continue;
                    }
                    self.loading = false;
                    match result {
                        Ok(rgba) => {
                            eprintln!(
                                "[decode] {} ({}x{})",
                                self.current_name(),
                                rgba.width(),
                                rgba.height()
                            );
                            // 端到端：从提交加载到图片可用于显示。
                            perf_since!(
                                self.load_started,
                                "图片可用 {} ({}x{})",
                                self.current_name(),
                                rgba.width(),
                                rgba.height()
                            );
                            self.source = Some(rgba);
                            if let Some(source) = &self.source {
                                self.content_size = [source.width() as usize, source.height() as usize];
                            }
                            // 原图换了，预览基准图也要跟着换。
                            self.source_id += 1;
                            // 首图已读完磁盘：这时才开始预取邻图。
                            self.prefetch_neighbors();
                            // 打开图片后按设置自动计算向量。
                            if let Some(path) = self.current_path.clone() {
                                self.embed_auto_request(&path);
                            }
                        }
                        Err(err) => {
                            // 失败原因写进日志，界面上只提示「图片加载失败」。
                            eprintln!("[load] 图片加载失败 {}: {err}", self.current_name());
                            self.source = None;
                            self.load_failed = true;
                            self.status = Some("图片加载失败".to_string());
                        }
                    }
                }
                loader::Msg::Resized {
                    token,
                    version,
                    px,
                    rgba,
                } => {
                    if token != self.token {
                        self.resizing = false;
                        continue;
                    }
                    self.resizing = false;
                    // 内容已经换过，这张纹理过期，丢弃即可。
                    if version != self.content_version {
                        continue;
                    }
                    let color = egui::ColorImage::from_rgba_unmultiplied(
                        [rgba.width() as usize, rgba.height() as usize],
                        rgba.as_raw(),
                    );
                    eprintln!("[texture] {} {}x{}", self.current_name(), px[0], px[1]);
                    // 端到端：从请求纹理到新纹理可用。
                    perf_since!(
                        self.resize_started,
                        "纹理就绪 {} {}x{}",
                        self.current_name(),
                        px[0],
                        px[1]
                    );
                    self.tex = Some(ctx.load_texture("photo", color, egui::TextureOptions::LINEAR));
                    self.tex_px = px;
                    self.texture_stale = false;
                }
            }
        }
    }

    /// 收取后台线程的 OCR 进度与结果。
    pub(super) fn poll_ocr(&mut self, ctx: &egui::Context) {
        while let Ok(msg) = self.ocr.msgs.try_recv() {
            match msg {
                ocr_worker::Msg::Progress {
                    token,
                    fraction,
                    label,
                } => {
                    if token != self.ocr_token {
                        continue;
                    }
                    self.ocr_progress = fraction;
                    self.ocr_stage = label;
                    ctx.request_repaint_after(POLL_INTERVAL);
                }
                ocr_worker::Msg::LoadFailed { token, error } => {
                    if token != self.ocr_token {
                        continue;
                    }
                    self.ocr_running = false;
                    self.ocr_progress = 0.0;
                    self.ocr_stage.clear();
                    self.ocr_path = None;
                    self.ocr_boxes.clear();
                    self.report_model_error(error);
                    ctx.request_repaint();
                }
                ocr_worker::Msg::Done { token, result } => {
                    if token != self.ocr_token {
                        continue;
                    }
                    self.ocr_running = false;
                    self.ocr_progress = 0.0;
                    self.ocr_stage.clear();
                    // 结果按发起时的路径入缓存，不受当前索引影响。
                    let task_path = self.ocr_path.take();
                    match result {
                        Ok(boxes) => {
                            eprintln!(
                                "[ocr] {} 完成，{} 个文本区域",
                                self.current_name(),
                                boxes.len()
                            );
                            // 端到端：从点击识别到结果返回。
                            perf_since!(
                                self.ocr_started,
                                "识别完成 {}，{} 个区域",
                                self.current_name(),
                                boxes.len()
                            );
                            if let Some(path) = task_path.clone()
                                && self.ocr_cache_allowed()
                            {
                                self.ocr_cache.put(path, boxes.clone());
                            }
                            // 只有任务对应的仍是当前内容时才上屏。
                            let current = self.current_content_path();
                            if current == task_path {
                                self.ocr_boxes = boxes;
                            }
                            self.ocr_selected = None;
                        }
                        Err(err) => {
                            eprintln!("[ocr] 失败: {err}");
                            self.status = Some(err);
                            self.ocr_boxes.clear();
                        }
                    }
                }
            }
        }
    }

    /// 触发当前内容的 OCR 识别。图片复用缓存，视频只识别暂停时的当前帧。
    pub(super) fn run_ocr(&mut self) {
        if self.ocr_running {
            return;
        }
        // 向量计算期间不能用其它模型：识别入口置灰，这里再挡一次。
        if self.embed_running {
            eprintln!("[ocr] 向量计算进行中，忽略识别请求");
            return;
        }
        // 视频：只识别暂停时的当前画面。
        if self.video.has_video() {
            self.run_video_ocr();
            return;
        }
        let Some(path) = self.current_path.clone() else {
            return;
        };
        // 编辑中的图片尺寸与原图不同，识别坐标对不上缓存，不走缓存。
        let cacheable = self.preview.is_none();
        // 图片的识别结果可以进缓存。
        self.ocr_cacheable = true;
        // 缓存命中直接上屏，无需再次推理。
        if cacheable
            && let Some(boxes) = self.ocr_cache.get(&path).cloned()
        {
            eprintln!(
                "[ocr] 命中缓存 {} ({} 区域，缓存共 {} 张)",
                self.current_name(),
                boxes.len(),
                self.ocr_cache.len()
            );
            self.ocr_boxes = boxes;
            self.ocr_selected = None;
            self.ocr_popup_open = false;
            return;
        }
        let Some(display) = self.display_image() else {
            self.status = Some("图片尚未加载完成".to_string());
            return;
        };
        // 禁用 CPU 推理时，没有 DirectML 就直接拒绝并弹窗。
        if !self.allow_cpu() && !crate::ort_env::directml_available() {
            self.refuse_cpu_inference("OCR 识别");
            return;
        };
        // 模型文件缺失时先确认下载：不让后台线程去报「模型无法使用」。
        if !self.ensure_models(ModelGroup::Ocr, "OCR 识别") {
            return;
        }

        self.ocr_token += 1;
        self.ocr_running = true;
        self.ocr_progress = 0.0;
        self.ocr_stage = "准备中".to_string();
        self.ocr_path = Some(path.clone());
        self.ocr_boxes.clear();
        self.ocr_selected = None;
        self.ocr_popup_open = false;
        // 记下发起时刻，用于在结果返回时算端到端耗时。
        self.ocr_started = Some(Instant::now());
        eprintln!("[ocr] 开始识别 {}", self.current_name());
        self.ocr.recognize(
            self.ocr_token,
            path,
            display.as_ref().clone(),
            self.model_paths().ocr(),
            self.allow_cpu(),
        );
    }

    /// 识别视频当前帧：只在暂停时执行，结果不进缓存。
    fn run_video_ocr(&mut self) {
        if self.video.is_playing() {
            eprintln!("[ocr] 视频播放中，拒绝识别");
            self.status = Some("视频播放中无法识别，暂停后再试".to_string());
            return;
        }
        let Some(frame) = self.video.frame() else {
            self.status = Some("视频画面尚未就绪".to_string());
            return;
        };
        let Some(path) = self.video.path() else {
            return;
        };
        // 禁用 CPU 推理时，没有 DirectML 就直接拒绝并弹窗。
        if !self.allow_cpu() && !crate::ort_env::directml_available() {
            self.refuse_cpu_inference("OCR 识别");
            return;
        }
        // 模型文件缺失时先确认下载：不让后台线程去报「模型无法使用」。
        if !self.ensure_models(ModelGroup::Ocr, "OCR 识别") {
            return;
        }
        self.ocr_token += 1;
        self.ocr_running = true;
        self.ocr_progress = 0.0;
        self.ocr_stage = "准备中".to_string();
        self.ocr_path = Some(path.clone());
        self.clear_ocr_view();
        // 视频帧的识别结果不进缓存：恢复播放后不再恢复。
        self.ocr_cacheable = false;
        // 记下发起时刻，用于在结果返回时算端到端耗时。
        self.ocr_started = Some(Instant::now());
        eprintln!("[ocr] 开始识别视频当前帧");
        self.ocr.recognize(
            self.ocr_token,
            path,
            frame.as_ref().clone(),
            self.model_paths().ocr(),
            self.allow_cpu(),
        );
    }

    /// 收取视频解码线程的帧，并更新纹理。
    pub(super) fn poll_video(&mut self, ctx: &egui::Context) {
        if !self.video.has_video() {
            return;
        }
        if self.video.poll()
            && let Some(frame) = self.video.frame()
        {
            let size = [frame.width() as usize, frame.height() as usize];
            let color = egui::ColorImage::from_rgba_unmultiplied(size, frame.as_raw());
            // 同名纹理会整体替换，每帧只保留最新一张。
            self.video_tex = Some(ctx.load_texture("video", color, egui::TextureOptions::LINEAR));
            self.image_size = size;
            self.loading = false;
        }
        if let Some(err) = self.video.take_error() {
            eprintln!("[video] 播放失败: {err}");
            self.status = Some(err);
            self.loading = false;
            self.load_failed = true;
        }
        // 播放中持续请求重绘，帧才能按节奏上屏。
        if self.video.is_playing() {
            ctx.request_repaint_after(Duration::from_millis(16));
        }
    }
}
/// 副本路径：原图同目录，文件名加指定后缀，扩展名保持不变。
fn copy_path(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_stem().unwrap_or_default().to_os_string();
    name.push(suffix);
    if let Some(ext) = path.extension() {
        name.push(".");
        name.push(ext);
    }
    path.with_file_name(name)
}

/// 覆盖保存的目标：普通图片写回原图；RAW 无法编码，改存 PNG 副本，原文件不动。
fn overwrite_target(path: &Path, raw_suffix: &str) -> PathBuf {
    if !crate::raw::is_raw_path(path) {
        return path.to_path_buf();
    }
    let mut target = copy_path(path, raw_suffix);
    target.set_extension("png");
    target
}

/// 另存副本的目标：RAW 副本用 PNG 扩展名，其余保持原格式。
fn copy_target(path: &Path, suffix: &str) -> PathBuf {
    let mut target = copy_path(path, suffix);
    if crate::raw::is_raw_path(path) {
        target.set_extension("png");
    }
    target
}

/// 文件名，用于状态提示。
fn file_name_of(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}