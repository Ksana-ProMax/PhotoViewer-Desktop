//! 信息窗口：左下角显示当前图片的文件大小、分辨率与颜色曲线。
//!
//! 颜色曲线按 lightcraft 的直方图做法绘制：三条 RGB 曲线叠在深色绘图区上，
//! 横轴是亮度级，纵轴是该亮度级的像素数占比。

use super::*;
use super::widgets::*;

use crate::histogram::Histogram;
use crate::histogram_worker;

/// 绘图区的宽高（点）。
const PLOT_SIZE: egui::Vec2 = egui::vec2(268.0, 112.0);
/// 绘图区底色：深底才能看清彩色曲线。
const PLOT_BG: egui::Color32 = egui::Color32::from_rgb(26, 26, 28);
/// 网格线的颜色。
const GRID_COLOR: egui::Color32 = egui::Color32::from_rgb(60, 60, 64);

/// 曲线的显示通道。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Channel {
    /// 三个通道都画。
    All,
    /// 只画红通道。
    Red,
    /// 只画绿通道。
    Green,
    /// 只画蓝通道。
    Blue,
}

impl Channel {
    /// 全部可选通道，顺序即下拉框中的顺序。
    pub(super) const ALL: [Channel; 4] = [Channel::All, Channel::Red, Channel::Green, Channel::Blue];

    /// 下拉框里的显示名。
    pub(super) fn label(self) -> &'static str {
        match self {
            Channel::All => "全部通道",
            Channel::Red => "红通道",
            Channel::Green => "绿通道",
            Channel::Blue => "蓝通道",
        }
    }
}

/// 文件大小的显示文本。
fn format_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let value = bytes as f64;
    if value >= GB {
        format!("{:.2} GB", value / GB)
    } else if value >= MB {
        format!("{:.2} MB", value / MB)
    } else if value >= KB {
        format!("{:.1} KB", value / KB)
    } else {
        format!("{bytes} B")
    }
}

impl PhotoViewer {
    /// 切换信息窗口的开关状态。
    pub(super) fn toggle_info_window(&mut self) {
        self.info_open = !self.info_open;
        eprintln!(
            "[ui] 信息窗口已{}",
            if self.info_open { "打开" } else { "关闭" }
        );
        if self.info_open {
            self.refresh_file_size();
        }
    }

    /// 读取当前文件的大小，供信息窗口显示。
    pub(super) fn refresh_file_size(&mut self) {
        self.info_file_size = self
            .current_content_path()
            .and_then(|path| std::fs::metadata(path).ok())
            .map(|meta| meta.len());
    }

    /// 信息窗口：左下角固定位置，显示文件大小、分辨率与颜色曲线。
    pub(super) fn info_window(&mut self, ctx: &egui::Context) -> Option<egui::Rect> {
        if !self.info_open {
            return None;
        }
        // 窗口打开期间才统计曲线：关着时不做无用功。
        self.request_histogram();
        let bg = self.settings.background;
        let fg = bg.foreground();
        let mut open = self.info_open;
        let mut close_clicked = false;
        let mut channel = self.info_channel;
        // 分辨率取当前显示内容的尺寸：编辑缩放后画面尺寸会变。
        let resolution = self.display_image().map(|image| (image.width(), image.height()));
        let file_size = self.info_file_size;
        let histogram = self.histogram.clone();

        let shown = egui::Window::new("图片信息")
            .open(&mut open)
            .resizable(false)
            .movable(false)
            .title_bar(false)
            .frame(window_frame(ctx, bg))
            // 固定在左下角，并避开底部控制栏。
            .anchor(
                egui::Align2::LEFT_BOTTOM,
                egui::vec2(WINDOW_MARGIN, -(WINDOW_MARGIN + self.controls_height)),
            )
            .show(ctx, |ui| {
                close_clicked = compact_title(ui, "图片信息", None, fg);
                egui::Grid::new("info_grid")
                    .num_columns(2)
                    .spacing([10.0, 4.0])
                    .show(ui, |ui| {
                        ui.label("文件大小");
                        ui.label(match file_size {
                            Some(bytes) => format_size(bytes),
                            None => "未知".to_string(),
                        });
                        ui.end_row();

                        ui.label("分辨率");
                        ui.label(match resolution {
                            Some((width, height)) => format!("{width} × {height}"),
                            None => "未知".to_string(),
                        });
                        ui.end_row();
                    });
                ui.separator();
                ui.horizontal(|ui| {
                    ui.label("颜色曲线");
                    egui::ComboBox::from_id_salt("info_channel")
                        .selected_text(channel.label())
                        .show_ui(ui, |ui| {
                            for option in Channel::ALL {
                                let selected = option == channel;
                                if ui.selectable_label(selected, option.label()).clicked() {
                                    channel = option;
                                }
                            }
                        });
                });
                ui.add_space(4.0);
                draw_curves(ui, histogram.as_ref(), channel);
            });

        if close_clicked {
            open = false;
        }
        self.info_open = open;
        self.info_channel = channel;
        shown.map(|inner| inner.response.rect)
    }

    /// 收取后台统计出的直方图。
    pub(super) fn poll_histogram(&mut self) {
        while let Ok(msg) = self.histogram_worker.msgs.try_recv() {
            match msg {
                histogram_worker::Msg::Done {
                    token,
                    key,
                    histogram,
                } => {
                    // 过期结果直接丢弃：换图后旧图的数据不该出现在新图上。
                    if token != self.histogram_token {
                        continue;
                    }
                    eprintln!("[hist] 收到直方图，内容标识 {key:?}");
                    self.histogram = Some(histogram);
                    self.histogram_key = Some(key);
                    self.histogram_pending_key = None;
                }
            }
        }
    }

    /// 需要时提交一次直方图统计。
    ///
    /// 直方图按当前显示内容计算：编辑预览会改变颜色，内容版本变了就要重算。
    /// 同一份内容不重复统计。
    pub(super) fn request_histogram(&mut self) {
        let Some(image) = self.display_image() else {
            return;
        };
        let key = (self.source_id, self.content_version);
        if self.histogram_key == Some(key) {
            return;
        }
        // 同一份内容已有任务在途：不重复提交。
        if self.histogram_pending_key == Some(key) {
            return;
        }
        self.histogram_token += 1;
        self.histogram_pending_key = Some(key);
        self.histogram_worker
            .compute(self.histogram_token, key, image);
    }
}

/// 画颜色曲线：三条 RGB 曲线叠在深色绘图区上。
fn draw_curves(ui: &mut egui::Ui, histogram: Option<&Histogram>, channel: Channel) {
    let (rect, _) = ui.allocate_exact_size(PLOT_SIZE, egui::Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, 2.0, PLOT_BG);
    if rect.width() <= 0.0 || rect.height() <= 0.0 {
        return;
    }
    // 网格：竖线分四份，横线一条底线。
    for index in 1..4 {
        let x = rect.left() + rect.width() * index as f32 / 4.0;
        painter.line_segment(
            [egui::pos2(x, rect.top()), egui::pos2(x, rect.bottom())],
            egui::Stroke::new(1.0, GRID_COLOR),
        );
    }
    painter.line_segment(
        [
            egui::pos2(rect.left(), rect.bottom()),
            egui::pos2(rect.right(), rect.bottom()),
        ],
        egui::Stroke::new(1.0, GRID_COLOR),
    );

    let Some(histogram) = histogram else {
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            "正在统计颜色曲线…",
            egui::FontId::proportional(12.0),
            GRID_COLOR,
        );
        return;
    };
    // 三个通道共用一个峰值：曲线之间的相对高低才有意义。
    let peak = histogram.peak().max(1) as f32;
    let channels: [(Channel, &[u32; crate::histogram::BINS], egui::Color32); 3] = [
        (
            Channel::Red,
            &histogram.r,
            egui::Color32::from_rgb(232, 74, 64),
        ),
        (
            Channel::Green,
            &histogram.g,
            egui::Color32::from_rgb(80, 200, 96),
        ),
        (
            Channel::Blue,
            &histogram.b,
            egui::Color32::from_rgb(74, 132, 232),
        ),
    ];
    for (kind, bins, color) in channels {
        if channel != Channel::All && channel != kind {
            continue;
        }
        // 纵轴用平方根压缩：单个高峰不会把其余曲线压成一条直线。
        let points: Vec<egui::Pos2> = bins
            .iter()
            .enumerate()
            .map(|(index, &count)| {
                let x = rect.left() + rect.width() * index as f32 / (bins.len() - 1) as f32;
                let ratio = (count as f32 / peak).sqrt();
                let y = rect.bottom() - ratio * rect.height();
                egui::pos2(x, y)
            })
            .collect();
        // 只画曲线本身。
        // egui 的路径填充只支持凸多边形：曲线下方的区域是凹的，
        // 填出来会被三角化成扇形，从起点拉出辐射状的线段，看着像多出来的曲线。
        // 所以这里不填面积，只留一条干净的曲线。
        painter.add(egui::Shape::line(
            points,
            egui::Stroke::new(1.4, color),
        ));
    }
}
