//! 矢量图标：直接用图元绘制，避免依赖字体里的符号字形。
//! 控制栏与注释面板共用这一套图标。

use eframe::egui::{self, Color32, CornerRadius, Pos2, Stroke};

/// 界面图标。
pub enum Icon {
    Folder,
    ChevronLeft,
    ChevronRight,
    ChevronUp,
    ChevronDown,
    Tile,
    Fit,
    Actual100,
    Settings,
    TextScan,
    Edit,
    ColorMix,
    Annotate,
    /// 矩形（注释形状）。
    ShapeRect,
    /// 椭圆形（注释形状）。
    ShapeEllipse,
    /// 直线（注释形状）。
    ShapeLine,
    /// 箭头（注释形状）。
    ShapeArrow,
    Close,
    Play,
    Pause,
    /// 图片信息。
    Info,
    /// 对话气泡。
    Chat,
    /// 特征向量：方框里的点阵。
    Vector,
    /// 批量特征向量：叠在一起的两个方框。
    VectorAll,
    /// 放大镜：相似度查找。
    Search,
}

/// 图标外框尺寸（点）。
pub const ICON_SIZE: f32 = 20.0;

impl Icon {
    /// 以 `center` 为中心绘制图标，`size` 为外框边长。
    pub fn paint(&self, painter: &egui::Painter, center: Pos2, size: f32, color: Color32) {
        match self {
            Icon::Folder => folder(painter, center, size, color),
            Icon::ChevronLeft => chevron(painter, center, size, color, egui::vec2(-1.0, 0.0)),
            Icon::ChevronRight => chevron(painter, center, size, color, egui::vec2(1.0, 0.0)),
            Icon::ChevronUp => chevron(painter, center, size, color, egui::vec2(0.0, -1.0)),
            Icon::ChevronDown => chevron(painter, center, size, color, egui::vec2(0.0, 1.0)),
            Icon::Tile => tile(painter, center, size, color),
            Icon::Fit => fit(painter, center, size, color),
            Icon::Actual100 => actual_100(painter, center, size, color),
            Icon::Settings => settings(painter, center, size, color),
            Icon::TextScan => text_scan(painter, center, size, color),
            Icon::Edit => edit(painter, center, size, color),
            Icon::ColorMix => color_mix(painter, center, size, color),
            Icon::Annotate => annotate(painter, center, size, color),
            Icon::ShapeRect => shape_rect(painter, center, size, color),
            Icon::ShapeEllipse => shape_ellipse(painter, center, size, color),
            Icon::ShapeLine => shape_line(painter, center, size, color),
            Icon::ShapeArrow => shape_arrow(painter, center, size, color),
            Icon::Close => close(painter, center, size, color),
            Icon::Play => play(painter, center, size, color),
            Icon::Pause => pause(painter, center, size, color),
            Icon::Info => info(painter, center, size, color),
            Icon::Chat => chat(painter, center, size, color),
            Icon::Vector => vector(painter, center, size, color),
            Icon::VectorAll => vector_all(painter, center, size, color),
            Icon::Search => search(painter, center, size, color),
        }
    }
}

/// 图标按钮：只画图标，文字放到悬浮提示里。
pub fn button(
    ui: &mut egui::Ui,
    icon: Icon,
    size: f32,
    color: Color32,
    enabled: bool,
) -> egui::Response {
    let sense = if enabled {
        egui::Sense::click()
    } else {
        egui::Sense::hover()
    };
    // 点击区域比图标略大，便于点按。
    let (rect, response) = ui.allocate_exact_size(egui::vec2(size + 6.0, size + 6.0), sense);
    if ui.is_rect_visible(rect) {
        let radius = CornerRadius::same(4);
        if enabled && (response.hovered() || response.is_pointer_button_down_on()) {
            let tint = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 32);
            ui.painter().rect_filled(rect, radius, tint);
        }
        let color = if enabled { color } else { color.gamma_multiply(0.4) };
        icon.paint(ui.painter(), rect.center(), size, color);
    }
    response
}

/// 可选中的图标按钮：选中时在图标外画一圈描边，用于形状选择。
pub fn toggle_button(
    ui: &mut egui::Ui,
    icon: Icon,
    size: f32,
    color: Color32,
    selected: bool,
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(size + 6.0, size + 6.0), egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let radius = CornerRadius::same(4);
        if response.hovered() || response.is_pointer_button_down_on() {
            let tint = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 32);
            ui.painter().rect_filled(rect, radius, tint);
        }
        icon.paint(ui.painter(), rect.center(), size, color);
        if selected {
            ui.painter().rect_stroke(
                rect,
                radius,
                Stroke::new(1.5, color),
                egui::StrokeKind::Middle,
            );
        }
    }
    response
}

fn stroke_of(size: f32) -> f32 {
    (size * 0.085).clamp(1.2, 3.0)
}

/// 文件夹：主体矩形加顶部标签。
fn folder(painter: &egui::Painter, center: Pos2, size: f32, color: Color32) {
    let s = size;
    let tab = egui::Rect::from_min_max(
        egui::pos2(center.x - 0.40 * s, center.y - 0.34 * s),
        egui::pos2(center.x - 0.06 * s, center.y - 0.14 * s),
    );
    let body = egui::Rect::from_min_max(
        egui::pos2(center.x - 0.40 * s, center.y - 0.20 * s),
        egui::pos2(center.x + 0.40 * s, center.y + 0.32 * s),
    );
    let radius = CornerRadius::same(3);
    painter.rect_filled(tab, radius, color);
    painter.rect_filled(body, radius, color);
}

/// 箭头：沿给定方向画一个尖角，方向取单位向量。
fn chevron(painter: &egui::Painter, center: Pos2, size: f32, color: Color32, dir: egui::Vec2) {
    let s = size;
    let tip = center + dir * 0.22 * s;
    let back = center - dir * 0.10 * s;
    // 尖角的两条边沿着与箭头垂直的方向展开。
    let side = egui::Vec2::new(-dir.y, dir.x) * 0.30 * s;
    let points = vec![back + side, tip, back - side];
    painter.add(egui::Shape::line(
        points,
        Stroke::new(stroke_of(s), color),
    ));
}

/// 平铺窗口：外框是窗口，斜向双箭头表示图片按比例撑到窗口边界。
fn tile(painter: &egui::Painter, center: Pos2, size: f32, color: Color32) {
    let s = size;
    let w = stroke_of(s);
    let frame = egui::Rect::from_min_max(
        egui::pos2(center.x - 0.40 * s, center.y - 0.32 * s),
        egui::pos2(center.x + 0.40 * s, center.y + 0.32 * s),
    );
    painter.add(egui::Shape::rect_stroke(
        frame,
        CornerRadius::from(0.06 * s),
        Stroke::new(w, color),
        egui::StrokeKind::Middle,
    ));
    // 斜向双箭头：两端各一个箭头尖，表示向窗口边界撑开。
    let from = egui::pos2(center.x - 0.19 * s, center.y + 0.13 * s);
    let to = egui::pos2(center.x + 0.19 * s, center.y - 0.13 * s);
    painter.add(egui::Shape::line_segment([from, to], Stroke::new(w, color)));
    let head = 0.11 * s;
    for (tip, tail) in [(to, from), (from, to)] {
        let dir = (tip - tail).normalized();
        let perp = egui::vec2(-dir.y, dir.x) * head;
        painter.add(egui::Shape::line_segment([tip - perp, tip], Stroke::new(w, color)));
        painter.add(egui::Shape::line_segment([tip + perp, tip], Stroke::new(w, color)));
    }
}

/// 适应窗口：四角括号。
fn fit(painter: &egui::Painter, center: Pos2, size: f32, color: Color32) {
    let s = size;
    let w = stroke_of(s);
    let half = 0.32 * s;
    let arm = 0.16 * s;
    let (x0, x1) = (center.x - half, center.x + half);
    let (y0, y1) = (center.y - half, center.y + half);
    let corners = [
        (egui::pos2(x0, y0), egui::pos2(x0 + arm, y0), egui::pos2(x0, y0 + arm)),
        (egui::pos2(x1, y0), egui::pos2(x1 - arm, y0), egui::pos2(x1, y0 + arm)),
        (egui::pos2(x0, y1), egui::pos2(x0 + arm, y1), egui::pos2(x0, y1 - arm)),
        (egui::pos2(x1, y1), egui::pos2(x1 - arm, y1), egui::pos2(x1, y1 - arm)),
    ];
    for (corner, horizontal, vertical) in corners {
        painter.add(egui::Shape::line_segment(
            [corner, horizontal],
            Stroke::new(w, color),
        ));
        painter.add(egui::Shape::line_segment(
            [corner, vertical],
            Stroke::new(w, color),
        ));
    }
}

/// 100% 缩放：矢量写出的「1:1」，表示原始像素一比一显示。
fn actual_100(painter: &egui::Painter, center: Pos2, size: f32, color: Color32) {
    let s = size;
    let w = stroke_of(s);
    let top = center.y - 0.20 * s;
    let bottom = center.y + 0.20 * s;
    // 数字 1：一竖加左上斜杠。
    let digit = |x: f32| {
        painter.add(egui::Shape::line_segment(
            [egui::pos2(x, top), egui::pos2(x, bottom)],
            Stroke::new(w, color),
        ));
        painter.add(egui::Shape::line_segment(
            [egui::pos2(x - 0.09 * s, top + 0.07 * s), egui::pos2(x, top)],
            Stroke::new(w, color),
        ));
    };
    digit(center.x - 0.17 * s);
    digit(center.x + 0.17 * s);
    // 冒号：上下两个点。
    for dy in [-0.09 * s, 0.09 * s] {
        painter.circle_filled(egui::pos2(center.x, center.y + dy), 0.028 * s, color);
    }
}

/// 设置：三条带滑块的横线。
fn settings(painter: &egui::Painter, center: Pos2, size: f32, color: Color32) {
    let s = size;
    let w = stroke_of(s);
    let knob = 0.09 * s;
    let rows = [(-0.28, -0.14), (0.0, 0.16), (0.28, -0.06)];
    for (dy, knob_dx) in rows {
        let y = center.y + dy * s;
        painter.add(egui::Shape::line_segment(
            [
                egui::pos2(center.x - 0.36 * s, y),
                egui::pos2(center.x + 0.36 * s, y),
            ],
            Stroke::new(w, color),
        ));
        painter.circle_filled(
            egui::pos2(center.x + knob_dx * s, y),
            knob,
            color,
        );
    }
}

/// 编辑：斜放的铅笔。
fn edit(painter: &egui::Painter, center: Pos2, size: f32, color: Color32) {
    let s = size;
    let w = stroke_of(s);
    // 笔身：从左下指向右上的矩形。
    let dir = egui::vec2(
        std::f32::consts::FRAC_1_SQRT_2,
        -std::f32::consts::FRAC_1_SQRT_2,
    );
    let perp = egui::vec2(-dir.y, dir.x);
    let half_len = 0.30 * s;
    let half_w = 0.09 * s;
    let center = center + egui::vec2(0.04 * s, -0.04 * s);
    let tail = center - dir * half_len;
    let head = center + dir * half_len * 0.35;
    let corners = [
        tail + perp * half_w,
        head + perp * half_w,
        head - perp * half_w,
        tail - perp * half_w,
    ];
    painter.add(egui::Shape::convex_polygon(
        corners.to_vec(),
        Color32::TRANSPARENT,
        egui::Stroke::new(w, color),
    ));
    // 笔尖：两条短线收成一点。
    let tip = center + dir * half_len;
    painter.add(egui::Shape::line_segment(
        [head + perp * half_w, tip],
        egui::Stroke::new(w, color),
    ));
    painter.add(egui::Shape::line_segment(
        [head - perp * half_w, tip],
        egui::Stroke::new(w, color),
    ));
}

/// 颜色调整：三个交叠的半透明圆，像调色盘一样混色。
fn color_mix(painter: &egui::Painter, center: Pos2, size: f32, color: Color32) {
    let s = size;
    let radius = 0.19 * s;
    let spots = [
        (
            egui::vec2(-0.15 * s, 0.11 * s),
            Color32::from_rgba_unmultiplied(232, 74, 64, 150),
        ),
        (
            egui::vec2(0.15 * s, 0.11 * s),
            Color32::from_rgba_unmultiplied(74, 196, 96, 150),
        ),
        (
            egui::vec2(0.0, -0.13 * s),
            Color32::from_rgba_unmultiplied(74, 118, 232, 150),
        ),
    ];
    for (offset, tint) in spots {
        let at = center + offset;
        painter.circle_filled(at, radius, tint);
        painter.circle_stroke(at, radius, Stroke::new(stroke_of(s) * 0.8, color));
    }
}

/// 注释：圆角画框内一支指向右上角的箭头。
fn annotate(painter: &egui::Painter, center: Pos2, size: f32, color: Color32) {
    let s = size;
    let w = stroke_of(s);
    // 画框：居中的圆角矩形轮廓。
    let half = 0.33 * s;
    let frame = egui::Rect::from_min_max(
        egui::pos2(center.x - half, center.y - half),
        egui::pos2(center.x + half, center.y + half),
    );
    painter.add(egui::Shape::rect_stroke(
        frame,
        CornerRadius::from(0.08 * s),
        Stroke::new(w, color),
        egui::StrokeKind::Middle,
    ));
    // 箭头：左下指向右上，尖端两条短边收成箭头。
    let tail = egui::pos2(center.x - 0.16 * s, center.y + 0.16 * s);
    let tip = egui::pos2(center.x + 0.14 * s, center.y - 0.14 * s);
    painter.add(egui::Shape::line_segment([tail, tip], Stroke::new(w, color)));
    let leg = 0.10 * s;
    painter.add(egui::Shape::line_segment(
        [tip, egui::pos2(tip.x - leg, tip.y)],
        Stroke::new(w, color),
    ));
    painter.add(egui::Shape::line_segment(
        [tip, egui::pos2(tip.x, tip.y + leg)],
        Stroke::new(w, color),
    ));
}

/// 文字扫描：取景框四角加内部横线，表示识别文本。
fn text_scan(painter: &egui::Painter, center: Pos2, size: f32, color: Color32) {
    let s = size;
    let w = stroke_of(s);
    let half = 0.32 * s;
    let arm = 0.14 * s;
    let (x0, x1) = (center.x - half, center.x + half);
    let (y0, y1) = (center.y - half, center.y + half);
    let corners = [
        (egui::pos2(x0, y0), egui::pos2(x0 + arm, y0), egui::pos2(x0, y0 + arm)),
        (egui::pos2(x1, y0), egui::pos2(x1 - arm, y0), egui::pos2(x1, y0 + arm)),
        (egui::pos2(x0, y1), egui::pos2(x0 + arm, y1), egui::pos2(x0, y1 - arm)),
        (egui::pos2(x1, y1), egui::pos2(x1 - arm, y1), egui::pos2(x1, y1 - arm)),
    ];
    for (corner, horizontal, vertical) in corners {
        painter.add(egui::Shape::line_segment(
            [corner, horizontal],
            Stroke::new(w, color),
        ));
        painter.add(egui::Shape::line_segment(
            [corner, vertical],
            Stroke::new(w, color),
        ));
    }
    // 框内的两条文本线。
    for dy in [-0.10 * s, 0.12 * s] {
        painter.add(egui::Shape::line_segment(
            [
                egui::pos2(x0 + arm * 0.7, center.y + dy),
                egui::pos2(x1 - arm * 0.7, center.y + dy),
            ],
            Stroke::new(w * 0.8, color),
        ));
    }
}

/// 矩形：圆角矩形轮廓，表示绘制形状。
fn shape_rect(painter: &egui::Painter, center: Pos2, size: f32, color: Color32) {
    let s = size;
    let w = stroke_of(s);
    let half = 0.32 * s;
    let frame = egui::Rect::from_min_max(
        egui::pos2(center.x - half, center.y - half),
        egui::pos2(center.x + half, center.y + half),
    );
    painter.add(egui::Shape::rect_stroke(
        frame,
        CornerRadius::from(0.06 * s),
        Stroke::new(w, color),
        egui::StrokeKind::Middle,
    ));
}

/// 椭圆形：椭圆轮廓，表示绘制形状。
fn shape_ellipse(painter: &egui::Painter, center: Pos2, size: f32, color: Color32) {
    let s = size;
    let w = stroke_of(s);
    // 采样一圈点连成闭合折线：egui 没有椭圆描边图元。
    let samples = 48;
    let rx = 0.34 * s;
    let ry = 0.26 * s;
    let mut points = Vec::with_capacity(samples + 1);
    for i in 0..samples {
        let angle = i as f32 / samples as f32 * std::f32::consts::TAU;
        points.push(egui::pos2(
            center.x + rx * angle.cos(),
            center.y + ry * angle.sin(),
        ));
    }
    points.push(points[0]);
    painter.add(egui::Shape::line(points, Stroke::new(w, color)));
}

/// 直线：一条斜线段，表示绘制形状。
fn shape_line(painter: &egui::Painter, center: Pos2, size: f32, color: Color32) {
    let s = size;
    let w = stroke_of(s);
    painter.add(egui::Shape::line_segment(
        [
            egui::pos2(center.x - 0.32 * s, center.y + 0.26 * s),
            egui::pos2(center.x + 0.32 * s, center.y - 0.26 * s),
        ],
        Stroke::new(w, color),
    ));
}

/// 箭头：斜线加一个箭头尖，表示绘制形状。
fn shape_arrow(painter: &egui::Painter, center: Pos2, size: f32, color: Color32) {
    let s = size;
    let w = stroke_of(s);
    let tail = egui::pos2(center.x - 0.32 * s, center.y + 0.26 * s);
    let tip = egui::pos2(center.x + 0.30 * s, center.y - 0.24 * s);
    painter.add(egui::Shape::line_segment([tail, tip], Stroke::new(w, color)));
    // 箭头尖的两条短边。
    let leg = 0.13 * s;
    painter.add(egui::Shape::line_segment(
        [tip, egui::pos2(tip.x - leg, tip.y)],
        Stroke::new(w, color),
    ));
    painter.add(egui::Shape::line_segment(
        [tip, egui::pos2(tip.x, tip.y + leg)],
        Stroke::new(w, color),
    ));
}

/// 关闭：两条交叉短线。
fn close(painter: &egui::Painter, center: Pos2, size: f32, color: Color32) {
    let s = size;
    let w = stroke_of(s);
    let half = 0.22 * s;
    painter.add(egui::Shape::line_segment(
        [
            egui::pos2(center.x - half, center.y - half),
            egui::pos2(center.x + half, center.y + half),
        ],
        Stroke::new(w, color),
    ));
    painter.add(egui::Shape::line_segment(
        [
            egui::pos2(center.x + half, center.y - half),
            egui::pos2(center.x - half, center.y + half),
        ],
        Stroke::new(w, color),
    ));
}

/// 播放：实心三角形。
fn play(painter: &egui::Painter, center: Pos2, size: f32, color: Color32) {
    let s = size;
    let half = 0.22 * s;
    let points = vec![
        egui::pos2(center.x - half * 0.8, center.y - half),
        egui::pos2(center.x + half, center.y),
        egui::pos2(center.x - half * 0.8, center.y + half),
    ];
    painter.add(egui::Shape::convex_polygon(
        points,
        color,
        egui::Stroke::NONE,
    ));
}

/// 暂停：两条竖条。
fn pause(painter: &egui::Painter, center: Pos2, size: f32, color: Color32) {
    let s = size;
    let half_h = 0.22 * s;
    let half_w = 0.07 * s;
    for dx in [-0.11 * s, 0.11 * s] {
        let bar = egui::Rect::from_min_max(
            egui::pos2(center.x + dx - half_w, center.y - half_h),
            egui::pos2(center.x + dx + half_w, center.y + half_h),
        );
        painter.rect_filled(bar, CornerRadius::same(1), color);
    }
}

/// 图片信息：圆圈里的感叹号竖线加圆点。
fn info(painter: &egui::Painter, center: Pos2, size: f32, color: Color32) {
    let s = size;
    let w = stroke_of(s);
    let radius = 0.34 * s;
    painter.circle_stroke(center, radius, Stroke::new(w, color));
    // 竖线在圆心略偏下，圆点在上方。
    let top = center.y - 0.02 * s;
    let bottom = center.y + 0.15 * s;
    painter.add(egui::Shape::line_segment(
        [egui::pos2(center.x, top), egui::pos2(center.x, bottom)],
        Stroke::new(w, color),
    ));
    painter.circle_filled(
        egui::pos2(center.x, center.y - 0.13 * s),
        0.035 * s,
        color,
    );
}

/// 对话气泡：圆角矩形加左下角小尾巴。
fn chat(painter: &egui::Painter, center: Pos2, size: f32, color: Color32) {
    let s = size;
    let w = stroke_of(s);
    let body = egui::Rect::from_min_max(
        egui::pos2(center.x - 0.36 * s, center.y - 0.34 * s),
        egui::pos2(center.x + 0.36 * s, center.y + 0.20 * s),
    );
    painter.rect_stroke(body, CornerRadius::same(4), Stroke::new(w, color), egui::StrokeKind::Middle);
    // 尾巴：从左下角折出的一小段折线。
    let tail_top = egui::pos2(center.x - 0.26 * s, center.y + 0.19 * s);
    let tail_tip = egui::pos2(center.x - 0.36 * s, center.y + 0.38 * s);
    let tail_end = egui::pos2(center.x - 0.10 * s, center.y + 0.19 * s);
    painter.add(egui::Shape::line_segment([tail_top, tail_tip], Stroke::new(w, color)));
    painter.add(egui::Shape::line_segment([tail_tip, tail_end], Stroke::new(w, color)));
}

/// 特征向量：方框里的一组特征点。
fn vector(painter: &egui::Painter, center: Pos2, size: f32, color: Color32) {
    let s = size;
    let body = egui::Rect::from_min_max(
        egui::pos2(center.x - 0.34 * s, center.y - 0.30 * s),
        egui::pos2(center.x + 0.34 * s, center.y + 0.30 * s),
    );
    painter.rect_stroke(
        body,
        CornerRadius::same(3),
        Stroke::new(stroke_of(s), color),
        egui::StrokeKind::Middle,
    );
    // 3×3 特征点。
    for row in 0..3 {
        for col in 0..3 {
            let point = egui::pos2(
                body.left() + (col as f32 + 0.5) * body.width() / 3.0,
                body.top() + (row as f32 + 0.5) * body.height() / 3.0,
            );
            painter.circle_filled(point, 0.045 * s, color);
        }
    }
}

/// 批量特征向量：两个错开的方框，表示一批图片。
fn vector_all(painter: &egui::Painter, center: Pos2, size: f32, color: Color32) {
    let s = size;
    let w = stroke_of(s);
    let back = egui::Rect::from_min_max(
        egui::pos2(center.x - 0.38 * s, center.y - 0.32 * s),
        egui::pos2(center.x + 0.14 * s, center.y + 0.20 * s),
    );
    let front = egui::Rect::from_min_max(
        egui::pos2(center.x - 0.14 * s, center.y - 0.20 * s),
        egui::pos2(center.x + 0.38 * s, center.y + 0.32 * s),
    );
    painter.rect_stroke(back, CornerRadius::same(3), Stroke::new(w, color), egui::StrokeKind::Middle);
    painter.rect_stroke(front, CornerRadius::same(3), Stroke::new(w, color), egui::StrokeKind::Middle);
    for row in 0..2 {
        for col in 0..2 {
            let point = egui::pos2(
                front.left() + (col as f32 + 0.5) * front.width() / 2.0,
                front.top() + (row as f32 + 0.5) * front.height() / 2.0,
            );
            painter.circle_filled(point, 0.04 * s, color);
        }
    }
}

/// 放大镜：镜圈加手柄，表示按内容查找。
fn search(painter: &egui::Painter, center: Pos2, size: f32, color: Color32) {
    let s = size;
    let w = stroke_of(s);
    let radius = 0.24 * s;
    let lens = center - egui::vec2(0.07 * s, 0.07 * s);
    painter.circle_stroke(lens, radius, Stroke::new(w, color));
    painter.add(egui::Shape::line_segment(
        [
            lens + egui::vec2(radius * 0.72, radius * 0.72),
            center + egui::vec2(0.33 * s, 0.33 * s),
        ],
        Stroke::new(w, color),
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 所有图标都要能画出来：绘制过程不应 panic。
    #[test]
    fn every_icon_paints_without_panic() {
        let icons = [
            Icon::Folder,
            Icon::ChevronLeft,
            Icon::ChevronRight,
            Icon::ChevronUp,
            Icon::ChevronDown,
            Icon::Tile,
            Icon::Fit,
            Icon::Actual100,
            Icon::Settings,
            Icon::TextScan,
            Icon::Edit,
            Icon::ColorMix,
            Icon::Annotate,
            Icon::ShapeRect,
            Icon::ShapeEllipse,
            Icon::ShapeLine,
            Icon::ShapeArrow,
            Icon::Close,
            Icon::Play,
            Icon::Pause,
            Icon::Info,
            Icon::Chat,
            Icon::Vector,
            Icon::VectorAll,
        ];
        let ctx = egui::Context::default();
        let output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let painter = ui.painter();
            for icon in &icons {
                icon.paint(painter, egui::pos2(20.0, 20.0), ICON_SIZE, Color32::WHITE);
            }
        });
        output.drop_without_applying_deltas();
    }
}
