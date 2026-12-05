//! 通用小工具：边缘判定、缩放锚点计算、坐标换算与窗口样式。

use super::*;

use crate::icons::{self, Icon};

/// 判断按下位置落在画布的哪个边缘。
pub(super) fn edge_of(view: egui::Rect, pos: egui::Pos2, ppp: f32) -> Edge {
    let edge = EDGE_PX / ppp;
    if view.width() <= edge * 2.0 {
        return Edge::None;
    }
    if pos.x <= view.left() + edge {
        Edge::Left
    } else if pos.x >= view.right() - edge {
        Edge::Right
    } else {
        Edge::None
    }
}

/// 单轴缩放锚点：图片超出视口时以光标为中心缩放，越接近视口大小时越偏向居中。
pub(super) fn axis_anchor(cursor: f32, offset: f32, image: f32, view: f32) -> f32 {
    axis_blend(image, view) * (cursor - offset)
}

/// 单轴的居中混合系数：图片与视口等大时为 0（完全居中），超出足够多时为 1（完全跟随光标）。
///
/// 系数在过渡区间内平滑变化，缩到与视口等大时偏移连续地回到 0，不会突然跳变。
pub(super) fn axis_blend(image: f32, view: f32) -> f32 {
    if view <= 0.0 {
        return 1.0;
    }
    let over = image - view;
    if over <= 0.0 {
        return 0.0;
    }
    let u = (over / (view * BLEND_RATIO)).clamp(0.0, 1.0);
    // 平滑插值：过渡两端速度为 0，接入与脱离光标锚点时都没有突变。
    u * u * (3.0 - 2.0 * u)
}

/// 单轴拖拽结果：图片未超出视口时回到视口中心，超出时限制在齐平范围内。
pub(super) fn axis_drag(center: f32, delta: f32, image: f32, view: f32) -> f32 {
    let half = image * 0.5;
    let half_view = view * 0.5;
    if image <= view {
        return 0.0;
    }
    let (min, max) = drag_range(center, half, half_view);
    (center + delta).clamp(min, max)
}

/// 单轴的可拖动范围：图片露出视口的一侧决定方向，两侧都露出时按盖住视口处理。
pub(super) fn drag_range(center: f32, half: f32, half_view: f32) -> (f32, f32) {
    let top_out = center - half < -half_view;
    let bottom_out = center + half > half_view;
    let min = if bottom_out { half_view - half } else { center };
    let max = if top_out { half - half_view } else { center };
    (min, max)
}

/// 射线法判断点是否落在多边形内。
pub(super) fn point_in_polygon(pos: egui::Pos2, points: &[egui::Pos2]) -> bool {
    if points.len() < 3 {
        return false;
    }
    let mut inside = false;
    for i in 0..points.len() {
        let a = points[i];
        let b = points[(i + 1) % points.len()];
        // 判断边是否跨越水平射线。
        if (a.y > pos.y) != (b.y > pos.y) {
            let x = (b.x - a.x) * (pos.y - a.y) / (b.y - a.y) + a.x;
            if pos.x < x {
                inside = !inside;
            }
        }
    }
    inside
}

/// 颜色圆圈：实心圆表示颜色，选中时外加一圈描边。
pub(super) fn color_swatch(
    ui: &mut egui::Ui,
    color: annotation::Color,
    selected: bool,
    fg: egui::Color32,
) -> bool {
    const SIZE: f32 = 18.0;
    let (rect, response) = ui.allocate_exact_size(egui::vec2(SIZE, SIZE), egui::Sense::click());
    let center = rect.center();
    let radius = SIZE * 0.5 - 2.0;
    ui.painter().circle_filled(center, radius, color.color());
    if selected {
        ui.painter()
            .circle_stroke(center, radius + 1.5, egui::Stroke::new(1.5, fg));
    }
    // 悬浮提示给出颜色名，方便区分相近颜色。
    response.on_hover_text(color.label()).clicked()
}

/// 空心圆：表示「不填充」，选中时外加一圈描边。
pub(super) fn no_fill_swatch(ui: &mut egui::Ui, selected: bool, fg: egui::Color32) -> bool {
    const SIZE: f32 = 18.0;
    let (rect, response) = ui.allocate_exact_size(egui::vec2(SIZE, SIZE), egui::Sense::click());
    let center = rect.center();
    let radius = SIZE * 0.5 - 2.0;
    ui.painter().circle_stroke(center, radius, egui::Stroke::new(1.5, fg));
    if selected {
        ui.painter()
            .circle_stroke(center, radius + 1.5, egui::Stroke::new(2.5, fg));
    }
    response.on_hover_text("不填充").clicked()
}

/// 形状对应的图标。
pub(super) fn shape_icon(shape: annotation::Shape) -> Icon {
    match shape {
        annotation::Shape::Rect => Icon::ShapeRect,
        annotation::Shape::Ellipse => Icon::ShapeEllipse,
        annotation::Shape::Line => Icon::ShapeLine,
        annotation::Shape::Arrow => Icon::ShapeArrow,
    }
}

/// 屏幕坐标转图片内的归一化坐标（0~1，原点在左上角）。
pub(super) fn normalized_point(pos: egui::Pos2, rect: egui::Rect) -> egui::Vec2 {
    if rect.width() <= 0.0 || rect.height() <= 0.0 {
        return egui::Vec2::ZERO;
    }
    egui::vec2(
        ((pos.x - rect.min.x) / rect.width()).clamp(0.0, 1.0),
        ((pos.y - rect.min.y) / rect.height()).clamp(0.0, 1.0),
    )
}

/// 把屏幕坐标夹回图片区域内。
pub(super) fn clamp_into_rect(pos: egui::Pos2, rect: egui::Rect) -> egui::Pos2 {
    egui::pos2(
        pos.x.clamp(rect.min.x, rect.max.x),
        pos.y.clamp(rect.min.y, rect.max.y),
    )
}

/// 浮动窗口的外框：底色跟随设置里的背景色。
pub(super) fn window_frame(ctx: &egui::Context, bg: Background) -> egui::Frame {
    let fg = bg.foreground();
    egui::Frame::window(&ctx.global_style())
        .fill(bg.color())
        .stroke(egui::Stroke::new(
            1.0,
            egui::Color32::from_rgba_unmultiplied(fg.r(), fg.g(), fg.b(), 60),
        ))
        .inner_margin(egui::Margin::symmetric(8, 6))
}

/// 让 egui 的配色跟随背景色：窗口、弹出菜单与文字统一用同一套颜色。
pub(super) fn apply_background_style(style: &mut egui::Style, bg: Background) {
    let fg = bg.foreground();
    let fill = bg.widget_fill();
    let hover = bg.widget_fill_hover();
    let visuals = &mut style.visuals;
    visuals.override_text_color = Some(fg);
    visuals.faint_bg_color = fill;
    visuals.extreme_bg_color = fill;
    visuals.text_edit_bg_color = Some(fill);
    visuals.window_fill = bg.color();
    visuals.panel_fill = bg.color();
    for (widget, color) in [
        (&mut visuals.widgets.noninteractive, fill),
        (&mut visuals.widgets.inactive, fill),
        (&mut visuals.widgets.hovered, hover),
        (&mut visuals.widgets.active, hover),
        (&mut visuals.widgets.open, hover),
    ] {
        widget.bg_fill = color;
        widget.weak_bg_fill = color;
        widget.fg_stroke = egui::Stroke::new(1.0, fg);
    }
}

/// 设置项标签是否命中搜索词：标签包含搜索词即命中，忽略大小写；query 需已转小写。
pub(super) fn label_hit(label: &str, query: &str) -> bool {
    query.is_empty() || label.to_lowercase().contains(query)
}

/// 自绘的紧凑标题栏：标题与副标题在左、关闭按钮在右，比 egui 默认标题栏略矮。
pub(super) fn compact_title(
    ui: &mut egui::Ui,
    title: &str,
    detail: Option<&str>,
    fg: egui::Color32,
) -> bool {
    let mut close = false;
    ui.horizontal(|ui| {
        ui.add_space(2.0);
        ui.label(title);
        if let Some(detail) = detail {
            ui.label(detail);
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if icons::button(ui, Icon::Close, CLOSE_ICON_SIZE, fg, true).clicked() {
                close = true;
            }
        });
    });
    close
}

/// 数值调节控件：左右箭头按钮加可拖拽的数值框，按钮按步长增减并限制在范围内。
pub(super) fn stepper<T: egui::emath::Numeric>(
    ui: &mut egui::Ui,
    value: &mut T,
    range: std::ops::RangeInclusive<T>,
    step: f64,
    suffix: &str,
    fg: egui::Color32,
) {
    let (min, max) = (range.start().to_f64(), range.end().to_f64());
    ui.horizontal(|ui| {
        if icons::button(ui, Icon::ChevronLeft, STEP_ICON_SIZE, fg, true).clicked() {
            *value = T::from_f64((value.to_f64() - step).clamp(min, max));
        }
        let mut drag = egui::DragValue::new(value).range(range);
        if !suffix.is_empty() {
            drag = drag.suffix(suffix);
        }
        ui.add(drag);
        if icons::button(ui, Icon::ChevronRight, STEP_ICON_SIZE, fg, true).clicked() {
            *value = T::from_f64((value.to_f64() + step).clamp(min, max));
        }
    });
}
