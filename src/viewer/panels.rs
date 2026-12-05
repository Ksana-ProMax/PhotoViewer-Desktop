//! 浮动面板：设置、编辑图片、颜色调整、注释、换图确认与识别文字弹窗。

use super::*;
use super::widgets::*;

use super::model_panel::SettingsTab;
use crate::colormix::{ColorMixer, HUE_RANGE};
use crate::icons;
use crate::settings::BoxColor;

impl PhotoViewer {
    /// 设置面板：通用分页与模型相关分页；搜索框非空时改为列出全部命中的项目。
    pub(super) fn settings_window(&mut self, ctx: &egui::Context) -> Option<egui::Rect> {
        if !self.settings_open {
            // 窗口关着时清空搜索词：无论从哪条路径关闭，下次打开都回到普通展示。
            if !self.settings_search.is_empty() {
                eprintln!("[settings] 设置窗口已关闭，清空搜索词");
                self.settings_search.clear();
            }
            return None;
        }
        let bg = self.settings.background;
        let fg = bg.foreground();
        let mut open = self.settings_open;
        let mut close_clicked = false;
        let mut clear_cache = false;
        let old = self.settings.clone();
        // 搜索词先取出来：闭包里既要改搜索框又要改设置本身。
        let mut search = std::mem::take(&mut self.settings_search);
        let shown = egui::Window::new("设置")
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
            .show(ctx, |ui| {
                close_clicked = compact_title(ui, "设置", None, fg);
                ui.add(
                    egui::TextEdit::singleline(&mut search)
                        .hint_text("搜索设置项")
                        .desired_width(240.0),
                );
                ui.separator();
                let query = search.to_lowercase();
                if query.is_empty() {
                    // 分页：通用放原有设置项，模型相关放各模型文件的路径。
                    ui.horizontal(|ui| {
                        for tab in SettingsTab::ALL {
                            if ui
                                .selectable_label(self.settings_tab == tab, tab.label())
                                .clicked()
                            {
                                self.settings_tab = tab;
                            }
                        }
                    });
                    ui.separator();
                    match self.settings_tab {
                        SettingsTab::General => {
                            self.general_settings_grid(ui, "");
                            ui.separator();
                            if ui
                                .button("清除所有缓存")
                                .on_hover_text("清除全部图片的向量缓存文件")
                                .clicked()
                            {
                                clear_cache = true;
                            }
                        }
                        SettingsTab::Models => {
                            self.model_settings_tab(ui, "");
                        }
                    }
                } else {
                    // 搜索模式：不画分页按钮，直接列出两个分页里所有命中的项目。
                    let mut hit = false;
                    egui::ScrollArea::vertical()
                        .max_height(SETTINGS_SEARCH_MAX_HEIGHT)
                        .show(ui, |ui| {
                            hit |= self.general_settings_grid(ui, &query);
                            hit |= self.model_settings_tab(ui, &query);
                            if !hit {
                                ui.label("没有匹配的设置项");
                            }
                        });
                }
            });
        if close_clicked {
            open = false;
        }
        self.settings_open = open;
        // 关闭窗口时清空搜索词：留到下一帧由上面的早退分支处理也行，这里立刻清掉更干脆。
        if !open && !search.is_empty() {
            eprintln!("[settings] 关闭设置窗口，清空搜索词：{search}");
            search.clear();
        }
        self.settings_search = search;
        if clear_cache {
            self.request_clear_cache();
        }
        // 数值字段越界时钳制回合法范围。
        self.settings.clamp();
        if self.settings != old {
            self.settings_dirty = true;
            eprintln!("[settings] 变更: {old:?} -> {:?}", self.settings);
        }
        if self.settings.cache_count != old.cache_count {
            eprintln!("[settings] cache_count -> {}", self.settings.cache_count);
            self.apply_cache_settings();
            self.prefetch_neighbors();
        }
        if self.settings.ocr_cache_cap != old.ocr_cache_cap {
            eprintln!("[settings] ocr_cache_cap -> {}", self.settings.ocr_cache_cap);
            self.ocr_cache.set_cap(self.settings.ocr_cache_cap);
        }
        // 容量改动立刻生效：多出来的记录按最早入库淘汰。
        if self.settings.embed_db_cap != old.embed_db_cap {
            eprintln!(
                "[settings] embed_db_cap -> {}",
                self.settings.embed_db_cap
            );
            if let Some(store) = self.embed_store.as_mut()
                && let Err(err) = store.set_cap(self.settings.embed_db_cap)
            {
                eprintln!("[embed] 调整记录库容量失败：{err}");
                self.status = Some(err);
            }
        }
        shown.map(|inner| inner.response.rect)
    }

    /// 通用设置项网格；query 非空时只画命中的项目，返回是否画了任何一行。
    fn general_settings_grid(&mut self, ui: &mut egui::Ui, query: &str) -> bool {
        let fg = self.settings.background.foreground();
        let mut shown = false;
        egui::Grid::new("settings_grid")
            .num_columns(2)
            .striped(true)
            .show(ui, |ui| {
                let label = "背景色";
                if label_hit(label, query) {
                    shown = true;
                    ui.label(label);
                    egui::ComboBox::from_id_salt("background")
                        .selected_text(self.settings.background.label())
                        .show_ui(ui, |ui| {
                            for option in Background::ALL {
                                let selected = option == self.settings.background;
                                if ui.selectable_label(selected, option.label()).clicked() {
                                    self.settings.background = option;
                                }
                            }
                        });
                    ui.end_row();
                }

                let label = "缓存张数";
                if label_hit(label, query) {
                    shown = true;
                    ui.label(label);
                    stepper(ui, &mut self.settings.cache_count, 0..=20, 1.0, "", fg);
                    ui.end_row();
                }

                let label = "隐藏控制栏";
                if label_hit(label, query) {
                    shown = true;
                    ui.label(label);
                    ui.checkbox(&mut self.settings.hide_controls, "鼠标移到底部时显示");
                    ui.end_row();
                }

                let label = "缩放步进";
                if label_hit(label, query) {
                    shown = true;
                    ui.label(label);
                    stepper(ui, &mut self.settings.zoom_step, 1.0..=100.0, 1.0, "%", fg);
                    ui.end_row();
                }

                let label = "图片内边距";
                if label_hit(label, query) {
                    shown = true;
                    ui.label(label);
                    stepper(ui, &mut self.settings.padding, 0..=200, 1.0, "px", fg);
                    ui.end_row();
                }

                let label = "OCR 框颜色";
                if label_hit(label, query) {
                    shown = true;
                    ui.label(label);
                    egui::ComboBox::from_id_salt("ocr_box_color")
                        .selected_text(self.settings.ocr_box_color.label())
                        .show_ui(ui, |ui| {
                            for option in BoxColor::ALL {
                                let selected = option == self.settings.ocr_box_color;
                                if ui.selectable_label(selected, option.label()).clicked() {
                                    self.settings.ocr_box_color = option;
                                }
                            }
                        });
                    ui.end_row();
                }

                let label = "OCR 缓存张数";
                if label_hit(label, query) {
                    shown = true;
                    ui.label(label);
                    stepper(ui, &mut self.settings.ocr_cache_cap, 1..=500, 1.0, "", fg);
                    ui.end_row();
                }

                let label = "自动保存编辑";
                if label_hit(label, query) {
                    shown = true;
                    ui.label(label);
                    ui.checkbox(&mut self.settings.auto_save_edit, "切换图片时保存未保存的编辑");
                    ui.end_row();
                }

                let label = "向量库容量";
                if label_hit(label, query) {
                    shown = true;
                    ui.label(label);
                    stepper(
                        ui,
                        &mut self.settings.embed_db_cap,
                        crate::settings::EMBED_CAP_MIN..=crate::settings::EMBED_CAP_MAX,
                        100.0,
                        "",
                        fg,
                    );
                    ui.end_row();
                }

                let label = "自动计算向量";
                if label_hit(label, query) {
                    shown = true;
                    ui.label(label);
                    // 没有 GPU 时自动计算不可用：探测结果出来前也先锁着。
                    let gpu_ready = self.embed_gpu == Some(true);
                    let mut auto_embed = self.settings.auto_embed;
                    let mut response = ui.add_enabled(
                        gpu_ready,
                        egui::Checkbox::new(&mut auto_embed, "打开图片时自动计算"),
                    );
                    if self.embed_gpu.is_none() {
                        response = response.on_hover_text("正在检测 GPU 支持…");
                    } else if !gpu_ready {
                        response = response.on_hover_text("未检测到 GPU，无法自动计算向量");
                    }
                    if response.changed() {
                        self.settings.auto_embed = auto_embed;
                    }
                    ui.end_row();
                }

                let label = "图片查询结果数量";
                if label_hit(label, query) {
                    shown = true;
                    ui.label(label);
                    stepper(
                        ui,
                        &mut self.settings.embed_top_k,
                        crate::settings::EMBED_TOP_K_MIN..=crate::settings::EMBED_TOP_K_MAX,
                        1.0,
                        " 条",
                        fg,
                    );
                    ui.end_row();
                }
            });
        shown
    }

    /// 编辑面板：缩放、翻转、旋转与色调调整，底部为保存按钮。
    pub(super) fn edit_window(&mut self, ctx: &egui::Context) {
        if !self.edit_open {
            return;
        }
        let bg = self.settings.background;
        let fg = bg.foreground();
        let mut open = self.edit_open;
        let mut edit = self.edit;
        let mut auto_save = self.settings.auto_save_edit;
        let mut save = false;
        let mut save_copy = false;
        let mut reset = false;
        let mut close_clicked = false;
        let has_image = self.source.is_some();
        // RAW 不能重新编码，写回原图的入口要禁用。
        let is_raw = self.current_is_raw();

        egui::Window::new("编辑图片")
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
            .show(ctx, |ui| {
                close_clicked = compact_title(ui, "编辑图片", None, fg);
                ui.add_enabled_ui(has_image, |ui| {
                // 抬头与选项同行：左列是项目名，右列是对应的选项。
                egui::Grid::new("edit_grid")
                    .num_columns(2)
                    .spacing([10.0, 4.0])
                    .show(ui, |ui| {
                        ui.label("缩放");
                        ui.horizontal(|ui| {
                            if ui.selectable_label(edit.scale.is_none(), "原始").clicked() {
                                edit.scale = None;
                            }
                            for pct in editor::SCALE_STEPS {
                                if ui.selectable_label(edit.scale == Some(pct), format!("{pct}%"))
                                    .clicked()
                                {
                                    edit.scale = Some(pct);
                                }
                            }
                        });
                        ui.end_row();

                        ui.label("翻转");
                        ui.horizontal(|ui| {
                            if ui.selectable_label(edit.flip_h, "水平").clicked() {
                                edit.flip_h = !edit.flip_h;
                            }
                            if ui.selectable_label(edit.flip_v, "垂直").clicked() {
                                edit.flip_v = !edit.flip_v;
                            }
                        });
                        ui.end_row();

                        ui.label("旋转");
                        ui.horizontal(|ui| {
                            for deg in [90u16, 180, 270] {
                                if ui.button(format!("{deg}°")).clicked() {
                                    edit.rotate = (edit.rotate + deg) % 360;
                                }
                            }
                            ui.label(format!("当前 {}°", edit.rotate));
                        });
                        ui.end_row();

                        ui.label("亮度");
                        ui.add(
                            egui::Slider::new(&mut edit.brightness, -100.0..=100.0).suffix("%"),
                        );
                        ui.end_row();

                        ui.label("对比度");
                        ui.add(egui::Slider::new(&mut edit.contrast, -100.0..=100.0).suffix("%"));
                        ui.end_row();

                        ui.label("饱和度");
                        ui.add(
                            egui::Slider::new(&mut edit.saturation, -100.0..=100.0).suffix("%"),
                        );
                        ui.end_row();

                        ui.label("自然饱和度");
                        ui.add(
                            egui::Slider::new(&mut edit.natural_saturation, -100.0..=100.0)
                                .suffix("%"),
                        );
                        ui.end_row();
                    });
                ui.checkbox(&mut auto_save, "切换图片时自动保存");
                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button("重置").clicked() {
                        reset = true;
                    }
                    // RAW 不能重新编码：写回原图的入口禁用，只保留另存副本。
                    // 向量计算期间同样禁用：覆盖原图会让已算出的向量失效。
                    let save_btn = ui.add_enabled(
                        !is_raw && !self.embed_running,
                        egui::Button::new("保存到原图"),
                    );
                    if save_btn.clicked() {
                        save = true;
                    }
                    if ui.button("保存为副本").clicked() {
                        save_copy = true;
                    }
                });
                if is_raw {
                    ui.label("RAW 不能写回原图，保存结果写入同目录副本");
                }
                if self.embed_running {
                    ui.label("正在计算向量，暂不能覆盖原图");
                }
                });
            });

        if close_clicked {
            open = false;
        }
        self.edit_open = open;
        if auto_save != self.settings.auto_save_edit {
            self.settings.auto_save_edit = auto_save;
            self.settings_dirty = true;
            eprintln!("[edit] 自动保存 -> {auto_save}");
        }
        if reset {
            edit = EditState::default();
        }
        if edit != self.edit {
            self.edit = edit;
            // 修改立即生效：刷新预览并作废旧的识别结果。
            self.refresh_preview();
            self.clear_ocr();
        }
        if save {
            self.save_edits();
        }
        if save_copy {
            self.save_edit_copy();
        }
    }

    /// 颜色调整面板：选择颜色分区后调节色相、饱和度与明度，底部为重置与保存。
    pub(super) fn color_window(&mut self, ctx: &egui::Context) {
        if !self.color_open {
            return;
        }
        let bg = self.settings.background;
        let fg = bg.foreground();
        let mut open = self.color_open;
        let mut edit = self.edit;
        let mut band = self.color_band;
        let mut reset = false;
        let mut save = false;
        let mut save_as = false;
        let mut close_clicked = false;
        let has_image = self.source.is_some();
        // RAW 不能重新编码：写回原图的入口禁用。
        let is_raw = self.current_is_raw();

        egui::Window::new("颜色调整")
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
            .show(ctx, |ui| {
                close_clicked = compact_title(ui, "颜色调整", None, fg);
                ui.add_enabled_ui(has_image, |ui| {
                    // 第一排：颜色分区，点选切换正在调节的颜色。
                    ui.horizontal(|ui| {
                        for option in Band::ALL {
                            if band_button(ui, option, band == option, fg) {
                                band = option;
                            }
                        }
                    });
                    ui.add_space(4.0);
                    // 第二到四排：当前分区的色相、饱和度与明度。
                    let mut adjust = edit.color.get(band);
                    ui.label(format!("{} 色相", band.label()));
                    ui.add(
                        egui::Slider::new(&mut adjust.hue, -HUE_RANGE..=HUE_RANGE).suffix("°"),
                    );
                    ui.label(format!("{} 饱和度", band.label()));
                    ui.add(
                        egui::Slider::new(&mut adjust.saturation, -100.0..=100.0).suffix("%"),
                    );
                    ui.label(format!("{} 明度", band.label()));
                    ui.add(
                        egui::Slider::new(&mut adjust.luminance, -100.0..=100.0).suffix("%"),
                    );
                    edit.color.set(band, adjust);
                });
                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button("重置").clicked() {
                        reset = true;
                    }
                    // RAW 不能重新编码：写回原图的入口禁用，只保留另存副本。
                    // 向量计算期间同样禁用：覆盖原图会让已算出的向量失效。
                    let save_btn = ui.add_enabled(
                        !is_raw && !self.embed_running,
                        egui::Button::new("保存编辑"),
                    );
                    if save_btn.clicked() {
                        save = true;
                    }
                    if ui.button("另存为编辑").clicked() {
                        save_as = true;
                    }
                });
                if is_raw {
                    ui.label("RAW 不能写回原图，保存结果写入同目录副本");
                }
                if self.embed_running {
                    ui.label("正在计算向量，暂不能覆盖原图");
                }
            });

        if close_clicked {
            open = false;
        }
        self.color_open = open;
        self.color_band = band;
        if reset {
            // 重置只清颜色调整，编辑窗口里的亮度对比度等保持不变。
            edit.color = ColorMixer::default();
            eprintln!("[color] 重置颜色调整");
        }
        if edit != self.edit {
            self.edit = edit;
            // 修改立即生效：刷新预览并作废旧的识别结果。
            self.refresh_preview();
            self.clear_ocr();
        }
        if save {
            self.save_edits();
        }
        if save_as {
            self.save_edit_copy();
        }
    }

    /// 注释面板：形状、线条与填充颜色、粗细、透明度与保存操作。
    pub(super) fn annotation_window(&mut self, ctx: &egui::Context) {
        if !self.anno_open {
            return;
        }
        let bg = self.settings.background;
        let fg = bg.foreground();
        let mut open = self.anno_open;
        let mut shape = self.anno_shape;
        let mut color = self.anno_color;
        let mut fill = self.anno_fill;
        let mut width = self.anno_width;
        // 滑块用百分比，内部状态用 0~1 的不透明度。
        let mut opacity = self.anno_opacity * 100.0;
        let mut clear = false;
        let mut save = false;
        let mut save_copy = false;
        let mut close_clicked = false;
        // RAW 不能重新编码：写回原图的入口禁用。
        let is_raw = self.current_is_raw();

        egui::Window::new("注释")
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
            .show(ctx, |ui| {
                close_clicked = compact_title(ui, "注释", None, fg);
                let has_image = self.source.is_some();
                ui.add_enabled_ui(has_image, |ui| {
                    // 形状：点一下即进入该形状的注释模式，图标表示形状。
                    ui.horizontal(|ui| {
                        ui.label("绘制形状");
                        for option in annotation::Shape::ALL {
                            let selected = shape == Some(option);
                            let response = icons::toggle_button(
                                ui,
                                shape_icon(option),
                                icons::ICON_SIZE,
                                fg,
                                selected,
                            )
                            .on_hover_text(option.label());
                            if response.clicked() {
                                shape = Some(option);
                            }
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.label("线条颜色");
                        for option in annotation::Color::ALL {
                            if color_swatch(ui, option, color == option, fg) {
                                color = option;
                            }
                        }
                    });
                    // 填充色：直线与箭头没有内部区域，此时整行不可设置。
                    // 形状行在前，点击后本帧即可反映到填充色行的可用状态。
                    let fill_enabled = shape.is_none_or(|s| s.supports_fill());
                    ui.horizontal(|ui| {
                        ui.label("填充色");
                        ui.add_enabled_ui(fill_enabled, |ui| {
                            if no_fill_swatch(ui, fill.is_none(), fg) {
                                fill = None;
                            }
                            for option in annotation::Color::ALL {
                                if color_swatch(ui, option, fill == Some(option), fg) {
                                    fill = Some(option);
                                }
                            }
                        });
                    });
                    // 粗细滑块与标题同行。
                    ui.horizontal(|ui| {
                        ui.label("线条粗细");
                        ui.add(egui::Slider::new(&mut width, 0.1..=10.0).suffix("%"));
                    });
                    // 透明度滑块与标题同行。
                    ui.horizontal(|ui| {
                        ui.label("透明度");
                        ui.add(egui::Slider::new(&mut opacity, 0.0..=100.0).suffix("%"));
                    });
                    ui.separator();
                    ui.horizontal(|ui| {
                        if ui.button("清空").clicked() {
                            clear = true;
                        }
                        // RAW 不能重新编码：写回原图的入口禁用，只保留另存副本。
                        // 向量计算期间同样禁用：覆盖原图会让已算出的向量失效。
                        let save_btn = ui.add_enabled(
                            !is_raw && !self.embed_running,
                            egui::Button::new("保存到原图"),
                        );
                        if save_btn.clicked() {
                            save = true;
                        }
                        if ui.button("保存为副本").clicked() {
                            save_copy = true;
                        }
                    });
                    if is_raw {
                        ui.label("RAW 不能写回原图，保存结果写入同目录副本");
                    }
                    if self.embed_running {
                        ui.label("正在计算向量，暂不能覆盖原图");
                    }
                });
            });

        if close_clicked {
            open = false;
        }
        self.anno_open = open;
        self.anno_shape = shape;
        self.anno_color = color;
        self.anno_fill = fill;
        self.anno_width = width;
        self.anno_opacity = opacity / 100.0;
        // 窗口收起即结束注释模式，避免残留的形状等待下一次落笔。
        if !self.anno_open {
            self.anno_shape = None;
        }
        if clear {
            self.clear_annotations();
            self.status = Some("已清空注释".to_string());
        }
        if save {
            self.save_annotations();
        }
        if save_copy {
            self.save_annotation_copy();
        }
    }

    /// 换图确认框：提示注释会被清空，由用户决定是否继续换图。
    pub(super) fn switch_confirm(&mut self, ctx: &egui::Context) {
        if self.pending_switch.is_none() {
            return;
        }
        let bg = self.settings.background;
        let mut cancel = false;
        let mut confirm = false;
        let response = egui::Modal::new(egui::Id::unique("anno_switch_confirm"))
            .frame(window_frame(ctx, bg))
            .show(ctx, |ui| {
                ui.label("切换图片会清空当前图片的注释");
                ui.horizontal(|ui| {
                    if ui.button("取消").clicked() {
                        cancel = true;
                    }
                    if ui.button("确定").clicked() {
                        confirm = true;
                    }
                });
            });
        if cancel {
            self.pending_switch = None;
            eprintln!("[anno] 取消换图，保留当前图片的注释");
            return;
        }
        if confirm {
            let intent = self.pending_switch.take();
            // 注释先清空，再次换图不会重复弹框。
            self.clear_annotations();
            match intent {
                Some(SwitchIntent::Step(delta)) => {
                    self.step(delta);
                }
                Some(SwitchIntent::Open(path)) => self.open(&path),
                None => {}
            }
            return;
        }
        // 点背景或按 Esc 关闭：等同取消。
        if response.should_close() {
            self.pending_switch = None;
            eprintln!("[anno] 关闭确认框，取消换图");
        }
    }

    /// 右上角文本弹窗：显示选中文本框的内容，并提供复制按钮。
    pub(super) fn ocr_popup(&mut self, ctx: &egui::Context) {
        if !self.ocr_popup_open {
            return;
        }
        let Some(index) = self.ocr_selected else {
            self.ocr_popup_open = false;
            return;
        };
        let Some(item) = self.ocr_boxes.get(index) else {
            self.ocr_popup_open = false;
            return;
        };
        let text = item.text.clone();
        let score = item.score;
        let bg = self.settings.background;
        let fg = bg.foreground();
        let mut open = true;
        let mut copy = false;
        let mut close_clicked = false;
        // 弹窗内可编辑副本，允许手动选中复制。
        let mut editable = text.clone();
        egui::Window::new("识别文字")
            .open(&mut open)
            .resizable(false)
            .movable(false)
            .title_bar(false)
            .frame(window_frame(ctx, bg))
            .anchor(
                egui::Align2::RIGHT_TOP,
                egui::vec2(-WINDOW_MARGIN, WINDOW_MARGIN),
            )
            .show(ctx, |ui| {
                close_clicked = compact_title(ui, "识别文字", None, fg);
                ui.label(format!("置信度 {:.1}%", score * 100.0));
                ui.separator();
                if text.is_empty() {
                    ui.label("（未识别到文字）");
                } else {
                    ui.add(
                        egui::TextEdit::multiline(&mut editable)
                            .desired_width(280.0)
                            .font(egui::TextStyle::Monospace),
                    );
                }
                ui.separator();
                if ui.button("复制").clicked() {
                    copy = true;
                }
            });
        if copy {
            ctx.copy_text(text);
            self.status = Some("已复制到剪贴板".to_string());
        }
        if close_clicked {
            open = false;
        }
        self.ocr_popup_open = open;
    }
}

/// 颜色分区按钮：上方是色块，下方是名称，选中时色块加一圈描边。
fn band_button(
    ui: &mut egui::Ui,
    band: Band,
    selected: bool,
    fg: egui::Color32,
) -> bool {
    const WIDTH: f32 = 48.0;
    const HEIGHT: f32 = 40.0;
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(WIDTH, HEIGHT), egui::Sense::click());
    let center = rect.center();
    let swatch = center - egui::vec2(0.0, 7.0);
    let [r, g, b] = band.swatch();
    ui.painter()
        .circle_filled(swatch, 8.0, egui::Color32::from_rgb(r, g, b));
    if selected {
        ui.painter()
            .circle_stroke(swatch, 10.0, egui::Stroke::new(1.5, fg));
    }
    ui.painter().text(
        center + egui::vec2(0.0, 11.0),
        egui::Align2::CENTER_CENTER,
        band.label(),
        egui::FontId::proportional(11.0),
        fg,
    );
    response.on_hover_text(band.label()).clicked()
}
