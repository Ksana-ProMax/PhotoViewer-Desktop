//! 画布：图片显示、缩放与平移、OCR 框与注释的绘制及指针交互。

use super::*;
use super::widgets::*;

use crate::geometry;
use crate::icons::{self, Icon};

impl PhotoViewer {
    /// 确认纹理分辨率与视口匹配，必要时提交缩放任务。
    pub(super) fn ensure_texture(&mut self, want: [usize; 2], immediate: bool) {
        if self.tex.is_some() && self.tex_px == want && !self.texture_stale {
            return;
        }
        if self.resizing {
            return;
        }
        let now = Instant::now();
        if self.want_px != Some(want) {
            self.want_px = Some(want);
            self.want_since = Some(now);
            // 手动缩放是离散操作，立即重建纹理；适配视口则等窗口稳定。
            if immediate {
                self.start_resize(want);
                return;
            }
        }
        let settled = self
            .want_since
            .is_some_and(|since| now.duration_since(since) >= RESIZE_DEBOUNCE);
        // 内容变了（编辑预览）时不等防抖，直接重建，避免画面停顿。
        if self.tex.is_none() || self.texture_stale || settled {
            self.start_resize(want);
        }
    }

    pub(super) fn start_resize(&mut self, want: [usize; 2]) {
        self.resizing = true;
        // 记下发起时刻，用于在纹理回调里算端到端耗时。
        self.resize_started = Some(Instant::now());
        self.loader
            .resize(self.token, self.content_version, want);
    }

    /// 滚轮缩放：累计到一格就切换到下一挡，缩放中心跟随光标。
    pub(super) fn handle_zoom_input(&mut self, ctx: &egui::Context) {
        if self.source.is_none() {
            return;
        }
        // 按滚轮格数累计，避免不同设备上滚动幅度差异影响手感。
        let notches = ctx.input(|i| {
            i.events
                .iter()
                .filter_map(|event| match event {
                    egui::Event::MouseWheel { unit, delta, .. } => match unit {
                        egui::MouseWheelUnit::Line => Some(delta.y),
                        egui::MouseWheelUnit::Point => Some(delta.y / POINTS_PER_NOTCH),
                        egui::MouseWheelUnit::Page => Some(delta.y * 10.0),
                    },
                    _ => None,
                })
                .sum::<f32>()
        });
        if notches == 0.0 {
            return;
        }
        self.wheel = (self.wheel + notches).clamp(-2.0, 2.0);
        let mouse = ctx.input(|i| i.pointer.hover_pos());
        if self.wheel >= 1.0 {
            self.wheel -= 1.0;
            self.zoom_step(1, mouse);
        } else if self.wheel <= -1.0 {
            self.wheel += 1.0;
            self.zoom_step(-1, mouse);
        }
        // 还有剩余滚动量时继续消费，避免快速滚动被吞掉。
        if self.wheel.abs() >= 1.0 {
            ctx.request_repaint();
        }
    }

    /// 切换到下一挡缩放比例，`mouse` 为缩放锚点（None 表示以视口中心为锚点）。
    pub(super) fn zoom_step(&mut self, dir: i32, mouse: Option<egui::Pos2>) {
        if !self.zoom_manual {
            // 首次缩放把当前图片的适配比例作为挡位基准。
            self.zoom_base = self.fit_zoom;
            self.zoom_manual = true;
        }
        let next = geometry::zoom_gear(
            self.zoom_base,
            self.zoom_target,
            self.settings.zoom_step,
            dir,
        );
        eprintln!(
            "[zoom] {}% -> {}% (step {}%)",
            self.zoom_target,
            next,
            self.settings.zoom_step
        );
        self.zoom_target = next;
        self.set_zoom_anchor(mouse);
    }

    /// 平铺窗口：图片等比缩放到刚好不超过窗口尺寸，允许放大也允许缩小。
    ///
    /// 目标比例取宽高两个方向里更紧的一个，缩放后图片宽高都不超过窗口。
    pub(super) fn tile_to_window(&mut self) {
        let Some(display) = self.display_image() else {
            eprintln!("[zoom] 平铺窗口失败：当前没有图片");
            return;
        };
        let content = self.content_of(display.as_ref());
        // 视口按物理像素算，缩放比例才能和窗口尺寸直接比较。
        let avail = [self.view_size.x * self.ppp, self.view_size.y * self.ppp];
        if avail[0] <= 0.0 || avail[1] <= 0.0 {
            eprintln!("[zoom] 平铺窗口失败：视口尺寸未知");
            return;
        }
        let target = geometry::tile_scale_pct(content, avail);
        eprintln!(
            "[zoom] 平铺窗口：{}x{} -> {:.0}x{:.0}（窗口 {:.0}x{:.0}），缩放 {:.1}%",
            content[0],
            content[1],
            content[0] as f32 * target / 100.0,
            content[1] as f32 * target / 100.0,
            avail[0],
            avail[1],
            target
        );
        // 平铺是一次明确的缩放设定：进入手动缩放，后续滚轮以它为挡位基准。
        self.zoom_manual = true;
        self.zoom_base = target;
        self.zoom_target = target;
        self.zoom_anchor = None;
        self.pan = egui::Vec2::ZERO;
        self.pan_drag = egui::Vec2::ZERO;
    }

    /// 缩放到 100%：以图片中心为锚点，缩放后图片中心停在原位。
    ///
    /// 缩放后图片在某一边小于窗口时，该边改为居中；两边都小于窗口时整图居中。
    pub(super) fn zoom_to_actual(&mut self) {
        let Some(display) = self.display_image() else {
            eprintln!("[zoom] 缩放到 100% 失败：当前没有图片");
            return;
        };
        let content = self.content_of(display.as_ref());
        // 100% 即原始像素 1:1，与窗口比较时用物理像素。
        let window = [self.view_size.x * self.ppp, self.view_size.y * self.ppp];
        let fits = [
            content[0] as f32 <= window[0],
            content[1] as f32 <= window[1],
        ];
        eprintln!(
            "[zoom] 缩放到 100%：{}x{} 原始像素，当前 {}%，窗口 {:.0}x{:.0} 物理像素，横向居中 {}，纵向居中 {}",
            content[0],
            content[1],
            self.zoom_target,
            window[0],
            window[1],
            fits[0],
            fits[1]
        );
        // 挡位基准与滚轮缩放一致：首次手动缩放以当前图片的适配比例为基准。
        if !self.zoom_manual {
            self.zoom_base = self.fit_zoom;
        }
        self.zoom_manual = true;
        self.zoom_target = 100.0;
        // 锚点取图片中心：缩放过程中图片中心相对窗口的位置保持不变。
        let anchor = egui::pos2(
            self.view_center.x + self.pan.x,
            self.view_center.y + self.pan.y,
        );
        self.set_zoom_anchor(Some(anchor));
    }

    /// 记录缩放锚点：锚点对应的图像点在缩放过程中保持不动。
    pub(super) fn set_zoom_anchor(&mut self, mouse: Option<egui::Pos2>) {
        let raw = match mouse {
            Some(pos) => (pos - self.view_center).to_vec2(),
            None => egui::Vec2::ZERO,
        };
        // 光标在图片之外时夹到图片范围内。
        let half = self.view_image_size * 0.5;
        let cursor = egui::vec2(
            raw.x.clamp(self.pan.x - half.x, self.pan.x + half.x),
            raw.y.clamp(self.pan.y - half.y, self.pan.y + half.y),
        );
        let img = (cursor - self.pan) * (100.0 / self.zoom) * self.ppp;
        let (cursor, img) = self.cover_anchor(cursor, img);
        self.zoom_anchor = Some((cursor, img));
        // 拖拽偏移并入新的锚点。
        self.pan_drag = egui::Vec2::ZERO;
    }

    /// 缩放中心的修正：缩小时若会露出空白，就把中心挪到盖住视口的位置。
    ///
    /// 缩小让图片相对视口变小，锚在光标上的图片会滑出视口，视口边缘留下空白。
    /// 这里先按目标比例算出缩小后的偏移，越界时改用盖住视口的锚点，缩放全程不留空白。
    fn cover_anchor(&self, cursor: egui::Vec2, img: egui::Vec2) -> (egui::Vec2, egui::Vec2) {
        let ppp = self.ppp;
        // 原始像素尺寸：由当前显示尺寸与当前比例反推。
        let content = self.view_image_size * ppp * (100.0 / self.zoom);
        let view = self.view_size * ppp;
        let s_cur = self.zoom / 100.0;
        let s_next = self.zoom_target / 100.0;
        // 两个轴各自判断：图片是否超出视口、缩小后会不会露出空白。
        let mut centers = egui::Vec2::ZERO;
        let mut points = egui::Vec2::ZERO;
        for index in 0..2 {
            let image = content[index];
            let view_px = view[index];
            let pan = self.pan[index] * ppp;
            let cur = cursor[index] * ppp;
            let im = img[index];
            let (new_cursor, new_img) =
                geometry::adjust_anchor(s_cur, s_next, image, view_px, pan, cur, im);
            if (new_cursor - cur).abs() > 0.01 || (new_img - im).abs() > 0.01 {
                eprintln!(
                    "[zoom] 缩放中心调整：{} 轴缩小会露出空白，自然偏移 {:.1}（上限 {:.1}），中心 {:.1} -> {:.1}，图像点 {:.1} -> {:.1}",
                    ["x", "y"][index],
                    cur - im * s_next,
                    ((image * s_next - view_px) * 0.5).max(0.0),
                    cur,
                    new_cursor,
                    im,
                    new_img
                );
            }
            centers[index] = new_cursor / ppp;
            points[index] = new_img;
        }
        (centers, points)
    }

    /// 缩放锚点带来的偏移：按轴判断，未超出视口的轴固定居中，过渡区平滑混合。
    pub(super) fn anchor_pan(&self) -> egui::Vec2 {
        let Some((cursor, img)) = self.zoom_anchor else {
            return egui::Vec2::ZERO;
        };
        let offset = img * (self.zoom / 100.0) / self.ppp;
        egui::vec2(
            axis_anchor(cursor.x, offset.x, self.view_image_size.x, self.view_size.x),
            axis_anchor(cursor.y, offset.y, self.view_image_size.y, self.view_size.y),
        )
    }

    /// 图片相对视口中心的偏移：锚点与拖拽合并。
    pub(super) fn image_pan(&self) -> egui::Vec2 {
        self.anchor_pan() + self.pan_drag
    }

    /// 按当前比例更新图片的显示尺寸（点）。
    pub(super) fn refresh_view_size(&mut self, content: Option<[usize; 2]>) {
        if let Some(content) = content {
            self.view_image_size = egui::vec2(
                content[0] as f32 * self.zoom / 100.0 / self.ppp,
                content[1] as f32 * self.zoom / 100.0 / self.ppp,
            );
        }
    }

    /// 未超出视口的轴不能保留拖拽偏移，否则图片会偏出视口。
    pub(super) fn normalize_pan_drag(&mut self) {
        if self.view_image_size.x <= self.view_size.x {
            self.pan_drag.x = 0.0;
        }
        if self.view_image_size.y <= self.view_size.y {
            self.pan_drag.y = 0.0;
        }
    }

    /// 各轴是否超出视口的状态变化时打日志，便于确认缩放行为是否符合预期。
    pub(super) fn log_fit_state(&mut self) {
        let overflow = [
            self.view_image_size.x > self.view_size.x,
            self.view_image_size.y > self.view_size.y,
        ];
        if overflow != self.fit_overflow {
            eprintln!(
                "[zoom] 超出视口 {:?} -> {:?}（显示 {:?}，视口 {:?}，居中系数 {:?}）",
                self.fit_overflow,
                overflow,
                self.view_image_size,
                self.view_size,
                [
                    axis_blend(self.view_image_size.x, self.view_size.x),
                    axis_blend(self.view_image_size.y, self.view_size.y),
                ]
            );
            self.fit_overflow = overflow;
        }
    }

    /// 缩放动画：指数逼近目标比例，避免瞬间跳变。
    pub(super) fn animate_zoom(&mut self, ctx: &egui::Context) {
        if (self.zoom - self.zoom_target).abs() < 0.01 {
            self.zoom = self.zoom_target;
            return;
        }
        let dt = ctx.input(|i| i.stable_dt).clamp(0.0, 0.1);
        let factor = 1.0 - (-dt / ZOOM_TAU).exp();
        self.zoom += (self.zoom_target - self.zoom) * factor;
        ctx.request_repaint();
    }

    /// 画布：按缩放比例显示图片，滚轮以光标为中心缩放，可拖动平移。
    pub(super) fn canvas(&mut self, ui: &mut egui::Ui) {
        // 视频模式走独立的渲染分支：固定适配视口，底部带播放条。
        if self.video.has_video() {
            self.canvas_video(ui);
            return;
        }
        let ctx = ui.ctx();
        let ppp = ctx.pixels_per_point();
        let view = ui.max_rect();
        // 内边距：图片与窗口四边的距离。视口向内收缩后得到内容区，
        // 图片在内容区里居中和平移，拖到边缘时与窗口仍留出这段距离。
        let pad = (self.settings.padding as f32 / ppp)
            .min(view.width() * 0.25)
            .min(view.height() * 0.25);
        let area = egui::vec2(
            (view.width() - pad * 2.0).max(1.0),
            (view.height() - pad * 2.0).max(1.0),
        );
        let avail_px = [area.x * ppp, area.y * ppp];
        self.view_center = view.center().to_vec2();
        self.view_size = area;
        self.ppp = ppp;
        let response = ui.interact(
            view,
            ui.make_persistent_id("canvas"),
            egui::Sense::click_and_drag(),
        );

        // 显示内容与内容尺寸先算好：适配比例要赶在滚轮缩放之前得出，
        // 否则换图当帧的缩放会取到上一张图片的基准。
        let display = self.display_image();
        let content = display.as_ref().map(|image| self.content_of(image));
        let fit = content.map(|content| geometry::fit_scale_pct(content, avail_px));
        if let Some(value) = fit {
            self.fit_zoom = value;
        }
        // 显示尺寸先于滚轮处理更新：缩放锚点要据此判断图片是否超出视口。
        self.refresh_view_size(content);
        self.pan = self.image_pan();
        self.handle_zoom_input(ctx);

        let (Some(display), Some(content), Some(fit)) = (display, content, fit) else {
            ui.painter().text(
                view.center(),
                egui::Align2::CENTER_CENTER,
                self.empty_hint(),
                egui::FontId::proportional(16.0),
                self.settings.background.foreground(),
            );
            if self.loading {
                ctx.request_repaint_after(POLL_INTERVAL);
            }
            // 画面为空时只处理指针：这里没有内容尺寸，不会发纹理请求。
            let _ = self.handle_pointer(ctx, &response, view);
            return;
        };

        // 显示尺寸是真正画出来的像素，识别坐标以此为准。
        let display_size = [display.width() as usize, display.height() as usize];
        if self.zoom_manual {
            self.animate_zoom(ctx);
        } else {
            self.zoom = fit;
            self.zoom_target = fit;
            self.zoom_base = fit;
            self.zoom_anchor = None;
            self.pan_drag = egui::Vec2::ZERO;
        }

        // 当前显示的图片尺寸（点）。
        self.refresh_view_size(Some(content));
        self.normalize_pan_drag();
        self.pan = self.image_pan();
        self.log_fit_state();
        let switched = self.handle_pointer(ctx, &response, view);

        let max_side = ctx.input(|i| i.max_texture_side);
        let target = geometry::scale_px(content, self.zoom_target, max_side);
        let want = [
            target[0].round().max(1.0) as usize,
            target[1].round().max(1.0) as usize,
        ];
        // 换图后画面已清空，本帧的内容尺寸已作废：再按它请求纹理会多生成一张
        // 无人观看的全分辨率纹理，换图因此慢上半秒。改为等新图就绪后再请求。
        if switched {
            eprintln!(
                "[texture] 换图后跳过本帧纹理请求（原内容 {}x{}）",
                content[0], content[1]
            );
        } else {
            self.ensure_texture(want, self.zoom_manual);
        }

        let rect = egui::Rect::from_center_size(view.center() + self.pan, self.view_image_size);
        self.image_rect = rect;
        self.image_size = display_size;
        match &self.tex {
            Some(tex) => {
                ui.painter().image(
                    tex.id(),
                    rect,
                    egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                    egui::Color32::WHITE,
                );
            }
            None => {
                // 纹理还在生成：只提示加载状态，不再显示占位文案。
                ui.painter().text(
                    view.center(),
                    egui::Align2::CENTER_CENTER,
                    self.loading_hint(),
                    egui::FontId::proportional(16.0),
                    self.settings.background.foreground(),
                );
            }
        }
        self.draw_ocr_boxes(ui.painter(), rect, display_size);
        // 注释画在 OCR 框之上，避免被框线遮挡。
        self.handle_annotation_input(ctx, &response, rect);
        self.draw_annotations(ui.painter(), rect);
        if self.resizing || self.tex_px != want {
            ctx.request_repaint_after(POLL_INTERVAL);
        }
    }

    /// 画布：视频模式。画面按视口适配，视频下方是播放进度条。
    pub(super) fn canvas_video(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx();
        let ppp = ctx.pixels_per_point();
        let view = ui.max_rect();
        let pad = (self.settings.padding as f32 / ppp)
            .min(view.width() * 0.25)
            .min(view.height() * 0.25);
        // 下方留出播放条的位置：画面在剩余区域里居中，进度条永远落在画面之下。
        let strip = VIDEO_BAR_HEIGHT + VIDEO_BAR_GAP;
        let area = egui::Rect::from_min_max(
            egui::pos2(view.min.x + pad, view.min.y + pad),
            egui::pos2(
                view.max.x - pad,
                (view.max.y - pad - strip).max(view.min.y + pad + 1.0),
            ),
        );
        let avail_px = [area.width() * ppp, area.height() * ppp];
        self.view_center = area.center().to_vec2();
        self.view_size = area.size();
        self.ppp = ppp;

        let Some(frame) = self.video.frame() else {
            ui.painter().text(
                view.center(),
                egui::Align2::CENTER_CENTER,
                self.video_hint(),
                egui::FontId::proportional(16.0),
                self.settings.background.foreground(),
            );
            ctx.request_repaint_after(POLL_INTERVAL);
            return;
        };
        // 视频固定按视口适配，不支持手动缩放。
        let content = [frame.width() as usize, frame.height() as usize];
        let fit = geometry::fit_scale_pct(content, avail_px);
        self.zoom = fit;
        self.zoom_target = fit;
        self.zoom_base = fit;
        self.zoom_manual = false;
        self.zoom_anchor = None;
        self.pan = egui::Vec2::ZERO;
        self.pan_drag = egui::Vec2::ZERO;
        self.refresh_view_size(Some(content));

        let rect = egui::Rect::from_center_size(area.center(), self.view_image_size);
        self.image_rect = rect;
        self.image_size = content;
        // 画面区域接收点击：命中识别框时弹出识别文字。
        let response = ui.interact(
            rect,
            ui.make_persistent_id("video"),
            egui::Sense::click(),
        );
        match &self.video_tex {
            Some(tex) => {
                ui.painter().image(
                    tex.id(),
                    rect,
                    egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                    egui::Color32::WHITE,
                );
            }
            None => {
                ui.painter().text(
                    view.center(),
                    egui::Align2::CENTER_CENTER,
                    "正在解码视频…",
                    egui::FontId::proportional(16.0),
                    self.settings.background.foreground(),
                );
            }
        }
        // 识别框画在视频画面之上，坐标以当前帧的像素尺寸为准。
        self.draw_ocr_boxes(ui.painter(), rect, content);
        self.handle_video_pointer(ctx, &response);
        self.video_playback_bar(ui, rect, view);
    }

    /// 视频画面的指针处理：点击识别框弹出文字，点空白处取消选中。
    pub(super) fn handle_video_pointer(
        &mut self,
        ctx: &egui::Context,
        response: &egui::Response,
    ) {
        if !response.clicked() {
            return;
        }
        let Some(pos) = response
            .interact_pointer_pos()
            .or_else(|| ctx.input(|i| i.pointer.hover_pos()))
        else {
            return;
        };
        if let Some(index) = self.ocr_box_at(pos, self.image_rect, self.image_size) {
            self.ocr_selected = Some(index);
            self.ocr_popup_open = true;
            eprintln!("[ocr] 选中文本框 #{index}");
            return;
        }
        self.ocr_selected = None;
        self.ocr_popup_open = false;
    }

    /// 视频下方的播放条：左侧播放/暂停按钮，右侧进度条与时间。
    pub(super) fn video_playback_bar(
        &mut self,
        ui: &mut egui::Ui,
        video_rect: egui::Rect,
        view: egui::Rect,
    ) {
        let fg = self.settings.background.foreground();
        let width = video_rect.width().clamp(220.0, 520.0);
        let mut rect = egui::Rect::from_min_max(
            egui::pos2(
                video_rect.center().x - width / 2.0,
                video_rect.max.y + VIDEO_BAR_GAP,
            ),
            egui::pos2(video_rect.center().x + width / 2.0, 0.0),
        );
        rect.max.y = rect.min.y + VIDEO_BAR_HEIGHT;
        // 画面顶到视口底部时把播放条贴回视口内。
        if rect.max.y > view.max.y {
            rect = rect.translate(egui::vec2(0.0, view.max.y - rect.max.y));
        }
        ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
            ui.horizontal(|ui| {
                let icon = if self.video.is_playing() {
                    Icon::Pause
                } else {
                    Icon::Play
                };
                let tip = if self.video.is_playing() {
                    "暂停"
                } else {
                    "播放"
                };
                if icons::button(ui, icon, icons::ICON_SIZE, fg, true)
                    .on_hover_text(tip)
                    .clicked()
                {
                    self.toggle_video_playback();
                }
                let duration = self.video.duration();
                let mut position = self.video.position();
                let slider = egui::Slider::new(&mut position, 0.0..=duration.max(0.001))
                    .show_value(false)
                    .trailing_fill(true);
                if ui.add(slider).changed() {
                    self.video.seek(position);
                }
                ui.label(format!(
                    "{} / {}",
                    format_time(position),
                    format_time(duration)
                ));
            });
        });
    }

    /// 在画布上绘制 OCR 文本框。坐标由原图像素映射到当前显示区域。
    pub(super) fn draw_ocr_boxes(&self, painter: &egui::Painter, rect: egui::Rect, original: [usize; 2]) {
        if self.ocr_boxes.is_empty() || original[0] == 0 || original[1] == 0 {
            return;
        }
        let color = self.settings.ocr_box_color.color();
        let scale_x = rect.width() / original[0] as f32;
        let scale_y = rect.height() / original[1] as f32;
        let selected = self.ocr_selected;
        for (index, item) in self.ocr_boxes.iter().enumerate() {
            let points: Vec<egui::Pos2> = item
                .quad
                .iter()
                .map(|&(x, y)| egui::pos2(rect.min.x + x * scale_x, rect.min.y + y * scale_y))
                .collect();
            // 选中的框加粗，便于区分。
            let width = if Some(index) == selected { 2.5 } else { 1.5 };
            painter.add(egui::Shape::closed_line(
                points,
                egui::Stroke::new(width, color),
            ));
        }
    }

    /// 命中检测：找出鼠标位置所在的文本框序号。
    pub(super) fn ocr_box_at(&self, pos: egui::Pos2, rect: egui::Rect, original: [usize; 2]) -> Option<usize> {
        if self.ocr_boxes.is_empty() || original[0] == 0 || original[1] == 0 {
            return None;
        }
        let scale_x = rect.width() / original[0] as f32;
        let scale_y = rect.height() / original[1] as f32;
        // 从后往前找，优先命中后绘制的（视觉上更靠上）。
        self.ocr_boxes.iter().enumerate().rev().find_map(|(index, item)| {
            let points: Vec<egui::Pos2> = item
                .quad
                .iter()
                .map(|&(x, y)| egui::pos2(rect.min.x + x * scale_x, rect.min.y + y * scale_y))
                .collect();
            if point_in_polygon(pos, &points) {
                Some(index)
            } else {
                None
            }
        })
    }

    /// 处理画布指针：拖动平移图片，点击文本框弹出文字，点击左右边缘换图。返回是否换了图。
    pub(super) fn handle_pointer(
        &mut self,
        ctx: &egui::Context,
        response: &egui::Response,
        view: egui::Rect,
    ) -> bool {
        // 注释模式下一律跳过：不平移、不边缘换图、不弹 OCR 文字框。
        if self.anno_shape.is_some() {
            return false;
        }
        let ppp = ctx.pixels_per_point();
        // 拖动平移：只有图片超出视口的轴才能移动。
        if response.dragged() {
            self.apply_drag(response.drag_delta());
            self.pan = self.image_pan();
        }
        // 点击左右边缘换图；拖动过则不会触发 clicked。
        if response.clicked() {
            let pos = response
                .interact_pointer_pos()
                .or_else(|| ctx.input(|i| i.pointer.hover_pos()))
                .unwrap_or_else(|| view.center());
            // 先判断是否点中文本框，命中则弹出该框文字，不再换图。
            if let Some(index) = self.ocr_box_at(pos, self.image_rect, self.image_size) {
                self.ocr_selected = Some(index);
                self.ocr_popup_open = true;
                eprintln!("[ocr] 选中文本框 #{index}");
                return false;
            }
            self.ocr_selected = None;
            self.ocr_popup_open = false;
            return match edge_of(view, pos, ppp) {
                Edge::Left => self.step(-1),
                Edge::Right => self.step(1),
                Edge::None => false,
            };
        }
        false
    }

    /// 处理注释绘制：按下记起点，拖动时实时预览，松手落笔。
    ///
    /// 只有画布自身的按下才生效：点在浮动窗口上的鼠标不会误触发画布逻辑。
    pub(super) fn handle_annotation_input(
        &mut self,
        ctx: &egui::Context,
        response: &egui::Response,
        rect: egui::Rect,
    ) {
        let Some(shape) = self.anno_shape else {
            return;
        };
        // 换图确认框弹出时不接收画布输入。
        if self.pending_switch.is_some() {
            return;
        }
        let released = ctx.input(|i| i.pointer.button_released(egui::PointerButton::Primary));
        // 拖动中：终点跟随鼠标并夹在图片区域内。
        if let Some((start, _)) = self.anno_drag {
            if let Some(pos) = ctx.input(|i| i.pointer.hover_pos()) {
                let end = normalized_point(clamp_into_rect(pos, rect), rect);
                self.anno_drag = Some((start, end));
            }
            if released {
                self.commit_annotation(shape, rect);
            }
            return;
        }
        // 新的按下：按下与松开同帧时标记已被清除，用 clicked 兜底。
        if !response.is_pointer_button_down_on() && !response.clicked() {
            return;
        }
        let Some(pos) = response.interact_pointer_pos() else {
            return;
        };
        if !rect.contains(pos) {
            // 按在图片外面：直接结束注释模式，不画任何注释。
            eprintln!("[anno] 图片外按下，结束注释模式");
            self.anno_shape = None;
            return;
        }
        let start = normalized_point(pos, rect);
        self.anno_drag = Some((start, start));
        if released {
            self.commit_annotation(shape, rect);
        }
    }

    /// 落笔：把当前拖拽的图形加入注释列表，并结束注释模式。
    pub(super) fn commit_annotation(&mut self, shape: annotation::Shape, rect: egui::Rect) {
        let Some((start, end)) = self.anno_drag.take() else {
            return;
        };
        // 直线与箭头没有内部区域，填充色自动失效。
        let fill = if shape.supports_fill() { self.anno_fill } else { None };
        let anno = annotation::Annotation {
            shape,
            color: self.anno_color,
            fill,
            opacity: self.anno_opacity,
            width_pct: self.anno_width,
            start,
            end,
        };
        eprintln!(
            "[anno] 添加注释: {:?} 颜色 {:?} 填充 {:?} 透明度 {:.0}% 粗细 {}%，屏幕起点 {:?} 终点 {:?}",
            anno.shape,
            anno.color,
            anno.fill,
            anno.opacity * 100.0,
            anno.width_pct,
            annotation::screen_point(start, rect),
            annotation::screen_point(end, rect)
        );
        self.annotations.push(anno);
        // 一次只画一条，落笔后需要重新点形状按钮。
        self.anno_shape = None;
    }

    /// 在画布上叠加注释：拖拽中的临时图形一并画出，实现实时预览。
    pub(super) fn draw_annotations(&mut self, painter: &egui::Painter, rect: egui::Rect) {
        if self.annotations.is_empty() && self.anno_drag.is_none() {
            return;
        }
        annotation::paint(painter, &self.annotations, rect);
        if let (Some(shape), Some((start, end))) = (self.anno_shape, self.anno_drag) {
            let preview = annotation::Annotation {
                shape,
                color: self.anno_color,
                fill: if shape.supports_fill() {
                    self.anno_fill
                } else {
                    None
                },
                opacity: self.anno_opacity,
                width_pct: self.anno_width,
                start,
                end,
            };
            annotation::paint(painter, &[preview], rect);
        }
        // 落笔位置日志：打印归一化坐标映射回的屏幕点，
        // 与鼠标点击位置一致即说明没有错位（仅在条数或图片位置变化时打印）。
        let sig = (
            self.annotations.len(),
            [rect.min.x.round() as i32, rect.min.y.round() as i32],
        );
        if self.anno_log_sig != Some(sig) {
            self.anno_log_sig = Some(sig);
            let sample = self
                .annotations
                .first()
                .map(|ann| annotation::screen_point(ann.start, rect));
            // 箭头额外打印箭身与尖端的屏幕坐标：箭身终点必须早于尖端，
            // 否则笔宽矩形会从三角形里穿出去。
            let arrow = self
                .annotations
                .first()
                .filter(|ann| ann.shape == annotation::Shape::Arrow)
                .map(|ann| {
                    let size = egui::Vec2::new(rect.width(), rect.height());
                    let geo = annotation::screen_geometry(
                        ann.shape,
                        ann.start,
                        ann.end,
                        rect,
                        annotation::stroke_width(ann.width_pct, size),
                    );
                    annotation::arrow_summary(&geo)
                });
            eprintln!(
                "[anno] 叠加绘制 {} 条注释，图片矩形 min=({:.1},{:.1}) size=({:.1},{:.1})，首条起点屏幕坐标 {:?}{}",
                self.annotations.len(),
                rect.min.x,
                rect.min.y,
                rect.width(),
                rect.height(),
                sample,
                match arrow {
                    Some(summary) => format!("，{summary}"),
                    None => String::new(),
                }
            );
        }
    }

    /// 应用拖拽位移：按图片超出视口的方向决定可拖动范围。
    ///
    /// 图片哪一侧露在视口外，就只能朝该方向拖到齐平为止；
    /// 图片未超出视口的轴直接回到视口中心。
    pub(super) fn apply_drag(&mut self, delta: egui::Vec2) {
        let current = self.image_pan();
        let next = egui::vec2(
            axis_drag(
                current.x,
                delta.x,
                self.view_image_size.x,
                self.view_size.x,
            ),
            axis_drag(
                current.y,
                delta.y,
                self.view_image_size.y,
                self.view_size.y,
            ),
        );
        // 拖拽偏移并入新的锚点。
        let anchor = self.anchor_pan();
        self.pan_drag = next - anchor;
    }
}
