//! 底部控制栏：主排的常用按钮与第二排的冷门功能位。

use super::*;

use crate::icons::{self, Icon};

/// 控制栏主排的高度（点）：图标按钮比图标多 6 点的点击余量。
const MAIN_ROW_HEIGHT: f32 = icons::ICON_SIZE + 6.0;
/// 控制栏边框的上下内边距合计（点）。
const FRAME_MARGIN_V: f32 = 12.0;

impl PhotoViewer {
    /// 控制栏面板应占的高度（含边框内边距）。
    ///
    /// egui 的面板按上一帧的尺寸排版，展开或收起的那一帧会先按旧高度排一次，
    /// 主排因此会跳一下再弹回来。这里按当前状态直接给出准确高度，
    /// 主排始终贴着窗口底边，不会错位。
    pub(super) fn controls_panel_height(&self, spacing_y: f32) -> f32 {
        MAIN_ROW_HEIGHT
            + if self.controls_expanded {
                SECOND_ROW_HEIGHT + spacing_y
            } else {
                0.0
            }
            + FRAME_MARGIN_V
    }

    /// 底部控制栏面板：高度按当前状态给出，展开收起时内容不会错位。
    pub(super) fn controls_panel(
        &mut self,
        ui: &mut egui::Ui,
        background: egui::Color32,
    ) -> egui::InnerResponse<()> {
        egui::Panel::bottom("controls")
            .exact_size(self.controls_panel_height(ui.spacing().item_spacing.y))
            .frame(
                egui::Frame::new()
                    .fill(background)
                    .inner_margin(egui::Margin::symmetric(8, 6)),
            )
            .show(ui, |ui| self.controls(ui))
    }

    /// 底部控制栏：主排放常用按钮，第二排放不常用的冷门功能。
    pub(super) fn controls(&mut self, ui: &mut egui::Ui) {
        if self.controls_expanded {
            // 展开时冷门功能排在主排上方。
            self.secondary_row(ui);
            // 两排之间画一条分隔线，展开后层次更清楚。
            let fg = self.settings.background.foreground();
            let rect = ui.max_rect();
            ui.painter().line_segment(
                [
                    egui::pos2(rect.left(), rect.top()),
                    egui::pos2(rect.right(), rect.top()),
                ],
                egui::Stroke::new(
                    1.0,
                    egui::Color32::from_rgba_unmultiplied(fg.r(), fg.g(), fg.b(), 60),
                ),
            );
        }
        self.main_row(ui);
    }

    /// 控制栏第二排：冷门功能位（查看信息、计算向量、批量计算向量）。
    pub(super) fn secondary_row(&mut self, ui: &mut egui::Ui) {
        let fg = self.settings.background.foreground();
        // 固定高度：展开后控制栏明显变成两行，给冷门功能留好位置。
        ui.horizontal(|ui| {
            let response = icons::button(ui, Icon::Info, icons::ICON_SIZE, fg, true)
                .on_hover_text("查看信息");
            if response.clicked() {
                self.toggle_info_window();
            }
            // 单张计算：没有图片或别的模型在跑时置灰。
            let enabled = self.embed_available();
            let tip = match self.embed_block_reason() {
                Some(reason) => format!("{reason}，暂不能计算向量"),
                None => "计算当前图片向量（Ctrl+E）".to_string(),
            };
            let response = icons::button(ui, Icon::Vector, icons::ICON_SIZE, fg, enabled)
                .on_hover_text(tip);
            if response.clicked() {
                self.request_embed_single();
            }
            // 批量计算：当前文件夹里的所有图片。
            let response = icons::button(ui, Icon::VectorAll, icons::ICON_SIZE, fg, enabled)
                .on_hover_text("为当前文件夹里的所有图片计算向量");
            if response.clicked() {
                self.request_embed_batch();
            }
            // 相似度查找：按文字或当前图片找相似图片。
            let response = icons::button(ui, Icon::Search, icons::ICON_SIZE, fg, self.similar_available())
                .on_hover_text("相似度查找（Ctrl+F）");
            if response.clicked() {
                self.toggle_similar_window();
            }
        });
    }

    /// 控制栏主排：展开按钮、图标按钮与当前图片信息。
    pub(super) fn main_row(&mut self, ui: &mut egui::Ui) {
        let fg = self.settings.background.foreground();
        // 视频模式：编辑、注释与缩放都不可用，OCR 仅在暂停时可用。
        let is_video = self.video.has_video();
        let mut toggle_settings = false;
        ui.horizontal(|ui| {
            // 最左侧的展开按钮：控制栏在一行与两行之间切换。
            let (icon, tip) = if self.controls_expanded {
                (Icon::ChevronDown, "收起控制栏第二排")
            } else {
                (Icon::ChevronUp, "展开控制栏第二排")
            };
            if icons::button(ui, icon, icons::ICON_SIZE, fg, true)
                .on_hover_text(tip)
                .clicked()
            {
                self.controls_expanded = !self.controls_expanded;
                eprintln!(
                    "[ui] 控制栏第二排已{}",
                    if self.controls_expanded { "展开" } else { "收起" }
                );
            }
            ui.separator();
            let response = icons::button(ui, Icon::Folder, icons::ICON_SIZE, fg, true)
                .on_hover_text("打开图片");
            if response.clicked() {
                self.open_dialog();
            }
            ui.separator();
            let enabled = !self.gallery.is_empty();
            // 列表不循环：首图没有上一张，末图没有下一张。
            // 视频不进入图片列表，视频模式下前后切换不可用。
            let has_prev = !is_video && self.index > 0;
            let has_next = !is_video && self.index + 1 < self.gallery.len();
            let response = icons::button(ui, Icon::ChevronLeft, icons::ICON_SIZE, fg, has_prev)
                .on_hover_text("上一张");
            if response.clicked() {
                self.step(-1);
            }
            let response = icons::button(ui, Icon::ChevronRight, icons::ICON_SIZE, fg, has_next)
                .on_hover_text("下一张");
            if response.clicked() {
                self.step(1);
            }
            ui.separator();
            // 视频固定按视口适配，缩放按钮不可用。
            let zoomable = enabled && !is_video;
            let response = icons::button(ui, Icon::Tile, icons::ICON_SIZE, fg, zoomable)
                .on_hover_text("平铺窗口（缩放到不超过窗口尺寸）");
            if response.clicked() {
                self.tile_to_window();
            }
            let response = icons::button(ui, Icon::Fit, icons::ICON_SIZE, fg, zoomable)
                .on_hover_text("适应窗口");
            if response.clicked() {
                self.reset_view();
            }
            let response = icons::button(ui, Icon::Actual100, icons::ICON_SIZE, fg, zoomable)
                .on_hover_text("缩放到 100%（原始像素 1:1）");
            if response.clicked() {
                self.zoom_to_actual();
            }
            ui.separator();
            // 视频播放中不能识别，暂停后可识别当前画面。
            let response = icons::button(ui, Icon::TextScan, icons::ICON_SIZE, fg, self.ocr_available())
                .on_hover_text(if self.embed_running {
                    "正在计算向量，暂不能识别"
                } else if is_video {
                    "识别视频当前画面（需先暂停）"
                } else {
                    "识别图片中的文字"
                });
            if response.clicked() {
                self.run_ocr();
            }
            let response = icons::button(ui, Icon::Edit, icons::ICON_SIZE, fg, self.edit_available())
                .on_hover_text("编辑图片");
            if response.clicked() {
                self.edit_open = !self.edit_open;
                // 浮动窗口都固定在右下角，同时打开会互相遮挡。
                if self.edit_open {
                    self.settings_open = false;
                    self.anno_open = false;
                    self.color_open = false;
                    self.anno_shape = None;
                    self.vlm_close();
                }
            }
            let response = icons::button(
                ui,
                Icon::ColorMix,
                icons::ICON_SIZE,
                fg,
                self.edit_available(),
            )
            .on_hover_text("颜色调整");
            if response.clicked() {
                self.color_open = !self.color_open;
                if self.color_open {
                    self.settings_open = false;
                    self.edit_open = false;
                    self.anno_open = false;
                    self.anno_shape = None;
                    self.vlm_close();
                }
            }
            let response = icons::button(
                ui,
                Icon::Annotate,
                icons::ICON_SIZE,
                fg,
                self.edit_available(),
            )
            .on_hover_text("注释图片");
            if response.clicked() {
                self.anno_open = !self.anno_open;
                if self.anno_open {
                    self.settings_open = false;
                    self.edit_open = false;
                    self.color_open = false;
                    self.vlm_close();
                } else {
                    // 收起注释窗口即结束注释模式。
                    self.anno_shape = None;
                }
            }
            let response = icons::button(ui, Icon::Chat, icons::ICON_SIZE, fg, self.vlm_available())
                .on_hover_text(if self.embed_running {
                    "正在计算向量，暂不能对话"
                } else {
                    "与当前图片对话（AI 推理）"
                });
            if response.clicked() {
                self.vlm_open = !self.vlm_open;
                if self.vlm_open {
                    // 浮动窗口都固定在右下角，同时打开会互相遮挡。
                    self.settings_open = false;
                    self.edit_open = false;
                    self.anno_open = false;
                    self.color_open = false;
                    self.anno_shape = None;
                    eprintln!("[ui] 打开 AI 对话窗口");
                } else {
                    self.vlm_close();
                }
            }
            ui.separator();
            ui.label(format!("{:.0}%", self.zoom_target));
            ui.label(self.status_text());
            // 识别进行时在状态栏显示进度条。
            if self.ocr_running {
                ui.add_space(6.0);
                ui.add(
                    egui::ProgressBar::new(self.ocr_progress.clamp(0.0, 1.0))
                        .desired_width(120.0)
                        .text(self.ocr_stage.clone()),
                );
            }
            // AI 模型加载中同样在状态栏显示进度条，样式与识别进度一致。
            if self.vlm_loading {
                ui.add_space(6.0);
                ui.add(
                    egui::ProgressBar::new(0.0)
                        .animate(true)
                        .desired_width(120.0)
                        .text("正在加载模型"),
                );
            }
            // 向量计算进度同样在状态栏显示，可随时取消。
            if self.embed_running {
                ui.add_space(6.0);
                ui.add(
                    egui::ProgressBar::new(self.embed_progress.clamp(0.0, 1.0))
                        .desired_width(120.0)
                        .text(self.embed_stage.clone()),
                );
                if ui.button("取消").clicked() {
                    self.embed_cancel();
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let response = icons::button(ui, Icon::Settings, icons::ICON_SIZE, fg, true)
                    .on_hover_text("设置");
                toggle_settings = response.clicked();
            });
        });
        if toggle_settings {
            self.settings_open = !self.settings_open;
            // 三个浮动窗口都固定在右下角，同时打开会互相遮挡。
            if self.settings_open {
                self.edit_open = false;
                self.anno_open = false;
                self.color_open = false;
                self.anno_shape = None;
                self.vlm_close();
            }
        }
    }

    /// OCR 是否可用：视频只在暂停时识别当前画面，图片随列表状态决定。
    pub(super) fn ocr_available(&self) -> bool {
        // 向量计算期间不能用其它模型。
        if self.embed_running {
            return false;
        }
        if self.video.has_video() {
            self.video.frame().is_some() && !self.video.is_playing()
        } else {
            self.current_path.is_some()
        }
    }

    /// 编辑与注释是否可用：视频模式下一律关闭。
    pub(super) fn edit_available(&self) -> bool {
        !self.video.has_video() && self.source.is_some()
    }

    pub(super) fn status_text(&self) -> String {
        if let Some(err) = &self.status {
            return err.clone();
        }
        // 视频模式：显示文件名与播放进度。
        if self.video.has_video() {
            let name = self
                .video
                .path()
                .and_then(|path| path.file_name().map(|name| name.to_string_lossy().into_owned()))
                .unwrap_or_default();
            return format!(
                "{}  {} / {}",
                name,
                format_time(self.video.position()),
                format_time(self.video.duration())
            );
        }
        // 还没打开任何图片。
        if self.current_path.is_none() {
            return if self.loading {
                "正在加载…".to_string()
            } else {
                "未打开图片".to_string()
            };
        }
        // 列表还没建好，或当前文件不在列表里：只报文件名，不报序号。
        if self.gallery.get(self.index) != self.current_path.as_ref() {
            return self.current_name();
        }
        format!(
            "{}/{}  {}",
            self.index + 1,
            self.gallery.len(),
            self.current_name()
        )
    }

    pub(super) fn open_dialog(&mut self) {
        // 系统文件对话框是阻塞调用，单独计时。
        perf_scope!("打开文件对话框");
        let picked = rfd::FileDialog::new()
            .add_filter(
                "图片",
                &[
                    "jpg", "jpeg", "png", "gif", "bmp", "webp", "tiff", "tif", "ico", "qoi", "tga",
                    "dds", "hdr", "exr",
                ],
            )
            .add_filter(
                "视频",
                &[
                    "mp4", "mkv", "avi", "mov", "wmv", "webm", "m4v", "flv", "ts", "mpeg", "mpg",
                    "3gp", "ogv", "mts", "m2ts", "vob", "asf", "rmvb", "divx",
                ],
            )
            .add_filter("相机 RAW", crate::raw::RAW_EXTENSIONS)
            .pick_file();
        if let Some(path) = picked {
            self.open(&path);
        }
    }
}
