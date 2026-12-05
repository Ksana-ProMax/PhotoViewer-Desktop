//! VLM 对话窗口：后端探测、提问输入与流式回答显示。

use super::*;
use super::widgets::*;

use crate::model_paths::ModelGroup;
use crate::vlm::VlmEngine;

impl PhotoViewer {
    /// VLM 是否可用：需要已打开的图片，视频模式不可用。
    pub(super) fn vlm_available(&self) -> bool {
        // 向量计算期间不能用其它模型。
        if self.embed_running {
            return false;
        }
        !self.video.has_video() && self.current_path.is_some()
    }

    /// 推理后端：首次调用时探测并缓存，避免每帧重复探测。
    pub(super) fn vlm_probe_backend(&mut self) -> Backend {
        if let Some(backend) = &self.vlm_backend {
            return backend.clone();
        }
        perf_scope!("探测 VLM 后端");
        let backend = VlmEngine::probe();
        eprintln!("[vlm] 探测到后端: {backend:?}");
        self.vlm_backend = Some(backend.clone());
        backend
    }

    /// 取消在途推理：令牌前进让在途消息过期。
    fn vlm_abort(&mut self) {
        if self.vlm_running {
            eprintln!("[vlm] 取消在途推理");
            self.vlm_worker.cancel();
        }
        // 令牌前进：在途消息按过期丢弃，不会写进新对话。
        self.vlm_token += 1;
        self.vlm_running = false;
        self.vlm_loading = false;
    }

    /// 对话按图片归档：换图时把当前对话存进缓存，并取回新图的缓存。
    fn vlm_sync_cache(&mut self) {
        if self.vlm_chat_path == self.current_path {
            return;
        }
        if let Some(old) = self.vlm_chat_path.take() {
            let messages = std::mem::take(&mut self.vlm_messages);
            if messages.is_empty() {
                self.vlm_cache.remove(&old);
            } else {
                eprintln!("[vlm] 缓存 {} 条对话: {}", messages.len(), old.display());
                self.vlm_cache.insert(old, messages);
            }
        }
        self.vlm_messages = self
            .current_path
            .as_ref()
            .and_then(|path| self.vlm_cache.get(path).cloned())
            .unwrap_or_default();
        eprintln!(
            "[vlm] 切换到 {} 的对话，共 {} 条",
            self.current_name(),
            self.vlm_messages.len()
        );
        self.vlm_chat_path = self.current_path.clone();
    }

    /// 换图时调用：取消在途推理，对话按图片归档而不是丢弃。
    pub(super) fn vlm_reset(&mut self) {
        self.vlm_abort();
        self.vlm_prompt.clear();
        self.vlm_error = None;
        self.vlm_pending = None;
        self.vlm_sync_cache();
    }

    /// 关闭对话窗口：取消在途推理，并清空对话与全部缓存。
    pub(super) fn vlm_close(&mut self) {
        self.vlm_open = false;
        self.vlm_abort();
        self.vlm_prompt.clear();
        self.vlm_error = None;
        self.vlm_pending = None;
        self.vlm_messages.clear();
        self.vlm_chat_path = None;
        eprintln!("[vlm] 关闭对话窗口，清空 {} 份缓存", self.vlm_cache.len());
        self.vlm_cache.clear();
    }

    /// 清空当前图片的对话：在途推理一并取消，缓存里的这份对话也删掉。
    fn vlm_clear_chat(&mut self) {
        self.vlm_abort();
        self.vlm_messages.clear();
        self.vlm_error = None;
        if let Some(path) = self.vlm_chat_path.clone() {
            self.vlm_cache.remove(&path);
        }
        eprintln!("[vlm] 已清空当前对话");
    }

    /// 把流式增量追加到最后一条 AI 消息；没有占位消息时新建一条。
    fn vlm_append_delta(&mut self, text: &str) {
        match self.vlm_messages.last_mut() {
            Some(last) if last.from_ai => last.text.push_str(text),
            _ => self.vlm_messages.push(VlmMessage {
                from_ai: true,
                text: text.to_string(),
            }),
        }
    }

    /// 提交一次推理。
    fn vlm_submit(&mut self, path: PathBuf, prompt: String) {
        self.vlm_sync_cache();
        self.vlm_token += 1;
        let token = self.vlm_token;
        self.vlm_running = true;
        self.vlm_loading = false;
        self.vlm_error = None;
        self.vlm_messages.push(VlmMessage {
            from_ai: false,
            text: prompt.clone(),
        });
        // 先占一条空的 AI 消息，流式增量直接追加到它上面。
        self.vlm_messages.push(VlmMessage {
            from_ai: true,
            text: String::new(),
        });
        self.vlm_prompt.clear();
        eprintln!("[vlm] 提交推理 token={token} 图片={}", path.display());
        self.vlm_worker.infer(
            token,
            path,
            prompt,
            self.model_paths().vlm(),
            self.allow_cpu(),
        );
    }

    /// 发送提问：只有 CPU 可推理时先要用户确认。
    fn vlm_send(&mut self) {
        if self.vlm_running {
            return;
        }
        // 向量计算期间不能用其它模型。
        if self.embed_running {
            eprintln!("[vlm] 向量计算进行中，忽略提问");
            self.status = Some("正在计算向量，暂不能提问".to_string());
            return;
        }
        let prompt = self.vlm_prompt.trim().to_string();
        if prompt.is_empty() {
            self.status = Some("请输入问题".to_string());
            return;
        }
        let Some(path) = self.current_path.clone() else {
            self.status = Some("没有可用的图片".to_string());
            return;
        };
        // 模型文件缺失时先确认下载：不让后台线程去报「模型无法使用」。
        if !self.ensure_models(ModelGroup::Vlm, "AI 对话") {
            return;
        }
        // CPU 推理很慢，先确认再开始；禁用 CPU 推理时直接拒绝并弹窗。
        if matches!(self.vlm_probe_backend(), Backend::Cpu) {
            if !self.allow_cpu() {
                self.refuse_cpu_inference("AI 对话");
                return;
            }
            self.vlm_pending = Some(prompt);
            return;
        }
        self.vlm_submit(path, prompt);
    }

    /// 收取后台线程的推理消息：令牌不匹配的旧消息直接丢弃。
    pub(super) fn poll_vlm(&mut self, ctx: &egui::Context) {
        while let Ok(msg) = self.vlm_worker.msgs.try_recv() {
            match msg {
                vlm_worker::Msg::Loading { token } => {
                    if token != self.vlm_token {
                        continue;
                    }
                    self.vlm_loading = true;
                    eprintln!("[vlm] 后台正在加载模型");
                    ctx.request_repaint();
                }
                vlm_worker::Msg::Delta { token, text } => {
                    if token != self.vlm_token {
                        continue;
                    }
                    self.vlm_loading = false;
                    self.vlm_append_delta(&text);
                    ctx.request_repaint();
                }
                vlm_worker::Msg::LoadFailed { token, error } => {
                    if token != self.vlm_token {
                        continue;
                    }
                    self.vlm_running = false;
                    self.vlm_loading = false;
                    self.vlm_error = Some(error.clone());
                    self.report_model_error(error);
                    ctx.request_repaint();
                }
                vlm_worker::Msg::Done { token, result } => {
                    if token != self.vlm_token {
                        continue;
                    }
                    self.vlm_running = false;
                    self.vlm_loading = false;
                    match result {
                        Ok(text) => {
                            eprintln!("[vlm] 推理完成，{} 字节", text.len());
                        }
                        Err(err) => {
                            eprintln!("[vlm] 推理失败: {err}");
                            self.vlm_error = Some(err);
                        }
                    }
                    ctx.request_repaint();
                }
            }
        }
        // 推理进行中持续请求重绘，流式增量才会显示出来。
        if self.vlm_running {
            ctx.request_repaint_after(POLL_INTERVAL);
        }
    }

    /// VLM 对话窗口：后端信息、流式回答与底部输入框。
    pub(super) fn vlm_panel(&mut self, ctx: &egui::Context) {
        if !self.vlm_open {
            return;
        }
        // 换图后把对话切到新图片：缓存旧图对话，取回新图已有的对话。
        self.vlm_sync_cache();
        let bg = self.settings.background;
        let fg = bg.foreground();
        // 首次打开时探测一次后端：探测结果缓存复用。
        let backend = self.vlm_probe_backend();
        let backend_label = match &backend {
            Backend::Gpu { device } => format!("GPU · {device}"),
            Backend::Cpu => "CPU".to_string(),
        };
        let running = self.vlm_running;
        let error = self.vlm_error.clone();
        let messages = self.vlm_messages.clone();
        let mut open = self.vlm_open;
        let mut close_clicked = false;
        let mut send = false;
        let mut clear = false;

        egui::Window::new("vlm")
            .open(&mut open)
            .resizable(false)
            .movable(false)
            .title_bar(false)
            .frame(window_frame(ctx, bg))
            // 固定在右下角，并避开底部控制栏。
            .anchor(
                egui::Align2::RIGHT_BOTTOM,
                egui::vec2(-WINDOW_MARGIN, -(WINDOW_MARGIN + self.controls_height)),
            )
            .default_width(360.0)
            .show(ctx, |ui| {
                // 标题、后端信息与关闭按钮同处一行。
                close_clicked = compact_title(ui, "AI 对话", Some(&format!("后端：{backend_label}")), fg);
                if running {
                    ui.label("推理中…");
                }
                if let Some(err) = &error {
                    ui.colored_label(egui::Color32::from_rgb(230, 120, 110), err);
                }
                ui.separator();
                // 对话区：AI 的回复加深底色，与用户提问区分开。
                egui::ScrollArea::vertical()
                    .max_height(220.0)
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        for msg in &messages {
                            if msg.text.is_empty() {
                                continue;
                            }
                            let text = if msg.from_ai {
                                format!("AI：{}", msg.text)
                            } else {
                                format!("你：{}", msg.text)
                            };
                            let label = egui::Label::new(egui::RichText::new(text).monospace())
                                .selectable(true);
                            if msg.from_ai {
                                egui::Frame::new()
                                    .fill(bg.block_fill())
                                    .stroke(egui::Stroke::new(
                                        1.0,
                                        egui::Color32::from_rgba_unmultiplied(
                                            fg.r(),
                                            fg.g(),
                                            fg.b(),
                                            40,
                                        ),
                                    ))
                                    .inner_margin(egui::Margin::symmetric(6, 4))
                                    .show(ui, |ui| {
                                        ui.add(label);
                                    });
                            } else {
                                ui.add(label);
                            }
                            ui.add_space(4.0);
                        }
                    });
                ui.separator();
                // 底部是输入框与发送、清空按钮。
                ui.add(
                    egui::TextEdit::multiline(&mut self.vlm_prompt)
                        .desired_width(320.0)
                        .desired_rows(2)
                        .hint_text("描述你想问图片的问题…"),
                );
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(!running && !self.embed_running, egui::Button::new("发送"))
                        .clicked()
                    {
                        send = true;
                    }
                    if ui.button("清空对话").clicked() {
                        clear = true;
                    }
                });
            });

        if close_clicked {
            open = false;
        }
        self.vlm_open = open;
        if !self.vlm_open {
            // 关闭窗口：取消在途推理，并清空对话与缓存。
            self.vlm_close();
            return;
        }
        if clear {
            self.vlm_clear_chat();
        }
        if send {
            self.vlm_send();
        }
    }

    /// CPU 推理确认框：确认后才开始推理。
    pub(super) fn vlm_cpu_confirm(&mut self, ctx: &egui::Context) {
        if self.vlm_pending.is_none() {
            return;
        }
        let bg = self.settings.background;
        let mut cancel = false;
        let mut confirm = false;
        let response = egui::Modal::new(egui::Id::unique("vlm_cpu_confirm"))
            .frame(window_frame(ctx, bg))
            .show(ctx, |ui| {
                ui.label("当前没有可用的 GPU 推理后端，只能使用 CPU 推理。");
                ui.label("CPU 推理很慢，可能让电脑卡死。是否继续？");
                ui.horizontal(|ui| {
                    if ui.button("取消").clicked() {
                        cancel = true;
                    }
                    if ui.button("继续推理").clicked() {
                        confirm = true;
                    }
                });
            });
        if confirm {
            self.vlm_confirm_cpu(true);
            return;
        }
        if cancel {
            self.vlm_confirm_cpu(false);
            return;
        }
        // 点背景或按 Esc 关闭：等同取消。
        if response.should_close() {
            eprintln!("[vlm] 关闭确认框，取消 CPU 推理");
            self.vlm_confirm_cpu(false);
        }
    }

    /// CPU 推理确认结果：确认后才提交，取消则放弃这次提问。
    fn vlm_confirm_cpu(&mut self, confirm: bool) {
        let Some(prompt) = self.vlm_pending.take() else {
            return;
        };
        if !confirm {
            eprintln!("[vlm] 已取消 CPU 推理");
            return;
        }
        if let Some(path) = self.current_path.clone() {
            self.vlm_submit(path, prompt);
        }
    }
}
