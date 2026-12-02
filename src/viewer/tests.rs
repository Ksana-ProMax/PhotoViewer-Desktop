//! 界面逻辑的自动化测试。

use super::*;
use super::widgets::*;

use crate::colormix::Adjust;

#[test]
fn annotation_is_drawn_at_the_click_position() {
    // 图片不在屏幕原点时，点击位置与绘制位置必须一致。
    let rect = egui::Rect::from_min_max(egui::pos2(580.0, 25.0), egui::pos2(1325.0, 930.0));
    let click = egui::pos2(900.0, 400.0);
    let norm = normalized_point(click, rect);
    let drawn = annotation::screen_point(norm, rect);
    assert!(
        (drawn - click).length() < 1e-3,
        "点击位置 {:?} 应与绘制位置 {:?} 一致",
        click,
        drawn
    );
    let geo = annotation::screen_geometry(
        annotation::Shape::Rect,
        norm,
        norm,
        rect,
        2.0,
    );
    assert!(
        (geo.strokes[0][0] - click.to_vec2()).length() < 1e-3,
        "矩形首点应落在点击位置: {:?}",
        geo.strokes[0][0]
    );
}

/// 等待后台目录扫描完成。
fn wait_for_open(app: &mut PhotoViewer) {
    app.pump_open();
    let deadline = Instant::now() + Duration::from_secs(5);
    while app.open_rx.is_some() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
        app.pump_open();
    }
    assert!(app.open_rx.is_none(), "目录扫描应在超时前完成");
}

/// 打开图片并等待目录扫描完成。
fn open_and_wait(app: &mut PhotoViewer, path: &Path) {
    app.open(path);
    wait_for_open(app);
}

/// 图片列表不循环：首尾停住，不绕回另一端。
#[test]
fn step_stops_at_list_ends() {
    let dir = std::env::temp_dir().join("photo-viewer-viewer-test");
    std::fs::create_dir_all(&dir).unwrap();
    for name in ["a.png", "b.png", "c.png"] {
        image::RgbaImage::new(4, 4).save(dir.join(name)).unwrap();
    }

    let mut app = PhotoViewer::new();
    open_and_wait(&mut app, &dir.join("b.png"));
    assert_eq!(app.gallery.len(), 3);
    assert_eq!(app.current_name(), "b.png");

    app.step(1);
    assert_eq!(app.current_name(), "c.png");
    // 末图没有下一张：停在原地。
    app.step(1);
    assert_eq!(app.current_name(), "c.png");
    app.step(-1);
    assert_eq!(app.current_name(), "b.png");
    app.step(-1);
    assert_eq!(app.current_name(), "a.png");
    // 首图没有上一张：停在原地。
    app.step(-1);
    assert_eq!(app.current_name(), "a.png");

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn zoom_step_uses_anchor_ladder_with_hundred_percent_gear() {
    let mut app = PhotoViewer::new();
    app.zoom = 85.0;
    app.zoom_target = 85.0;
    app.zoom_base = 85.0;
    app.zoom_manual = true;

    app.zoom_step(1, None);
    assert_eq!(app.zoom_target, 95.0);
    app.zoom_step(1, None);
    assert_eq!(app.zoom_target, 100.0);
    app.zoom_step(1, None);
    assert_eq!(app.zoom_target, 110.0);
    app.zoom_step(1, None);
    assert_eq!(app.zoom_target, 120.0);
    app.zoom_step(-1, None);
    assert_eq!(app.zoom_target, 110.0);
}

/// 缩放后光标下的图像点保持不动。
#[test]
fn zoom_keeps_point_under_cursor() {
    let mut app = PhotoViewer::new();
    app.zoom = 100.0;
    app.zoom_target = 100.0;
    app.zoom_manual = true;
    app.view_center = egui::vec2(500.0, 300.0);
    app.view_size = egui::vec2(400.0, 300.0);
    app.view_image_size = egui::vec2(600.0, 400.0);

    let mouse = egui::pos2(700.0, 300.0);
    let before = (mouse - app.view_center) * (100.0 / app.zoom);
    app.zoom_step(1, Some(mouse));
    assert_eq!(app.zoom_target, 110.0);

    // 动画收敛到目标比例后，锚点处的图像点应保持不变。
    app.zoom = app.zoom_target;
    let after = (mouse - app.view_center - app.anchor_pan()) * (100.0 / app.zoom);
    assert!((after.x - before.x).abs() < 0.01 && (after.y - before.y).abs() < 0.01);
}

/// 光标在图片之外时，锚点被夹到图片范围内。
#[test]
fn zoom_anchor_is_clamped_into_image() {
    let mut app = PhotoViewer::new();
    app.zoom = 100.0;
    app.zoom_target = 100.0;
    app.zoom_manual = true;
    app.view_center = egui::vec2(500.0, 300.0);
    app.view_size = egui::vec2(400.0, 300.0);
    app.view_image_size = egui::vec2(600.0, 400.0);

    // 光标远在图片右侧之外。
    app.zoom_step(1, Some(egui::pos2(900.0, 300.0)));
    let (cursor, _) = app.zoom_anchor.unwrap();
    assert!(cursor.x <= 300.0 + 0.01 && cursor.x >= 300.0 - 0.01);
}

/// 图片未超出视口的轴固定居中，超出的轴才跟随光标。
#[test]
fn zoom_centers_axis_that_fits_viewport() {
    let mut app = PhotoViewer::new();
    app.zoom = 100.0;
    app.zoom_target = 100.0;
    app.zoom_manual = true;
    app.view_center = egui::vec2(300.0, 300.0);
    app.view_size = egui::vec2(600.0, 600.0);
    // 图片比视口窄但比视口高：横向应居中，纵向跟随光标。
    app.view_image_size = egui::vec2(400.0, 900.0);

    app.zoom_step(1, Some(egui::pos2(450.0, 500.0)));
    // 动画收敛到目标比例后再看偏移。
    app.zoom = app.zoom_target;
    let pan = app.anchor_pan();
    assert_eq!(pan.x, 0.0, "横向未超出视口时应居中");
    assert!(pan.y.abs() > 0.0, "纵向超出视口时应跟随光标");
}

/// 缩小到小于视口后，图片回到视口中心，不会超出视口边界。
#[test]
fn zoom_out_below_fit_centers_image() {
    let mut app = PhotoViewer::new();
    app.zoom = 100.0;
    app.zoom_target = 100.0;
    app.zoom_manual = true;
    app.view_center = egui::vec2(300.0, 300.0);
    app.view_size = egui::vec2(600.0, 600.0);
    // 图片此时比视口大，按光标缩放。
    app.view_image_size = egui::vec2(900.0, 900.0);
    app.zoom_step(1, Some(egui::pos2(500.0, 400.0)));

    // 缩小到图片小于视口：两个轴都应回到中心。
    app.view_image_size = egui::vec2(400.0, 400.0);
    let pan = app.image_pan();
    assert_eq!(pan.x, 0.0);
    assert_eq!(pan.y, 0.0);

    // 图片整体落在视口内。
    let half = app.view_image_size * 0.5;
    let half_view = app.view_size * 0.5;
    assert!(half.x <= half_view.x && half.y <= half_view.y);
}

/// 缩小贴着光标时不会露出空白：缩放中心自动挪到盖住视口的位置。
#[test]
fn zoom_out_keeps_image_covering_viewport() {
    let mut app = PhotoViewer::new();
    app.ppp = 1.0;
    app.view_center = egui::vec2(500.0, 500.0);
    app.view_size = egui::vec2(1000.0, 1000.0);
    // 一张很长的图片：1000x10000 原始像素。
    app.content_size = [1000, 10000];
    app.zoom_manual = true;
    app.zoom_base = 50.0;
    app.zoom = 50.0;
    app.zoom_target = 50.0;
    app.refresh_view_size(Some(app.content_size));
    // 图片上沿与视口上沿齐平（放大后停在顶部的样子）。
    app.pan_drag = egui::vec2(0.0, 2000.0);
    app.pan = app.image_pan();

    // 鼠标移到下半部分再缩小：这一步原本会在上方留下一条空白。
    app.zoom_step(-1, Some(egui::pos2(500.0, 750.0)));
    assert_eq!(app.zoom_target, 40.0);

    // 缩放全程图片都盖住视口。
    let mut zoom = 50.0f32;
    while zoom > 39.9 {
        app.zoom = zoom;
        app.refresh_view_size(Some(app.content_size));
        app.pan = app.image_pan();
        let limit = egui::vec2(
            ((app.view_image_size.x - app.view_size.x) * 0.5).max(0.0),
            ((app.view_image_size.y - app.view_size.y) * 0.5).max(0.0),
        );
        assert!(
            app.pan.x.abs() <= limit.x + 0.01 && app.pan.y.abs() <= limit.y + 0.01,
            "缩放到 {zoom}% 时图片露出视口：偏移 {:?}，上限 {:?}",
            app.pan,
            limit
        );
        zoom -= 0.5;
    }
}

/// 居中系数在图片接近视口大小时平滑变化，偏移连续地回到 0。
#[test]
fn anchor_blends_to_center_continuously() {
    let view = 600.0;
    let cursor = 300.0;
    let offset = 120.0;

    // 图片与视口等大时完全居中。
    assert_eq!(axis_anchor(cursor, offset, view, view), 0.0);

    // 图片刚超出视口时，偏移应小于完全跟随光标时的值。
    let near = axis_anchor(cursor, offset, view + 30.0, view);
    let far = axis_anchor(cursor, offset, view + 600.0, view);
    assert!(near > 0.0 && near < far, "过渡区应介于居中与跟随光标之间");

    // 过渡区内偏移单调变化，不出现跳变。
    let mut previous = axis_anchor(cursor, offset, view, view);
    for step in 1..=60 {
        let current = axis_anchor(cursor, offset, view + step as f32 * 2.0, view);
        assert!(
            current >= previous - 1e-4,
            "偏移应随图片变大而单调变化: {previous} -> {current}"
        );
        assert!(
            (current - previous).abs() < 20.0,
            "相邻采样点不应跳变: {previous} -> {current}"
        );
        previous = current;
    }
}

/// 只有超出视口的轴才能拖动。
#[test]
fn drag_moves_only_overflowing_axis() {
    let mut app = PhotoViewer::new();
    app.zoom = 100.0;
    app.view_size = egui::vec2(600.0, 600.0);

    // 图片比视口宽但不高：只能左右拖动。
    app.view_image_size = egui::vec2(1000.0, 400.0);
    app.apply_drag(egui::vec2(50.0, 30.0));
    assert_eq!(app.pan_drag.x, 50.0);
    assert_eq!(app.pan_drag.y, 0.0);
}

/// 图片完全落在视口内时，拖动会让图片回到视口中心。
#[test]
fn drag_recenters_image_inside_viewport() {
    let mut app = PhotoViewer::new();
    app.zoom = 100.0;
    app.view_size = egui::vec2(600.0, 600.0);
    // 图片宽 400（视口 600），整体偏左。
    app.view_image_size = egui::vec2(400.0, 400.0);
    app.pan_drag = egui::vec2(-150.0, 0.0);

    app.apply_drag(egui::vec2(-50.0, 0.0));
    assert_eq!(app.pan_drag.x, 0.0, "图片小于视口时应回到中心");
    assert_eq!(app.pan_drag.y, 0.0);
}

/// 拖动不能把图片拖出视口。
#[test]
fn drag_is_limited_to_overflow_range() {
    let mut app = PhotoViewer::new();
    app.zoom = 100.0;
    app.view_size = egui::vec2(600.0, 600.0);
    app.view_image_size = egui::vec2(1000.0, 400.0);

    app.apply_drag(egui::vec2(9999.0, 0.0));
    assert_eq!(app.pan_drag.x, 200.0);
}

/// 换图后的初始设定与刚打开该图时一致：缩放不沿用上一张的手动比例。
#[test]
fn switching_resets_zoom_to_initial_setting() {
    let dir = std::env::temp_dir().join("photo-viewer-zoom-reset-test");
    std::fs::create_dir_all(&dir).unwrap();
    for name in ["a.png", "b.png"] {
        image::RgbaImage::new(4, 4).save(dir.join(name)).unwrap();
    }

    // 参照：刚打开 b.png 时的初始状态。
    let mut fresh = PhotoViewer::new();
    open_and_wait(&mut fresh, &dir.join("b.png"));

    let mut app = PhotoViewer::new();
    open_and_wait(&mut app, &dir.join("a.png"));
    // 手动缩放到 100% 后换图。
    app.zoom_manual = true;
    app.zoom = 100.0;
    app.zoom_target = 100.0;
    app.zoom_base = 100.0;
    app.step(1);

    assert_eq!(app.current_name(), "b.png");
    assert!(!app.zoom_manual, "换图后不应保留手动缩放");
    assert_eq!(app.zoom_target, fresh.zoom_target);
    assert_eq!(app.zoom_base, fresh.zoom_base);
    assert_eq!(app.pan, fresh.pan);
    assert_eq!(app.pan_drag, fresh.pan_drag);
    assert!(app.zoom_anchor.is_none(), "换图后不应保留缩放锚点");

    std::fs::remove_dir_all(&dir).unwrap();
}

/// 缩放挡位基准取当前图片的适配比例，而非上一张图片的残留值。
#[test]
fn zoom_ladder_anchors_on_current_fit_ratio() {
    let mut app = PhotoViewer::new();
    app.fit_zoom = 40.0;
    app.zoom = 40.0;
    app.zoom_target = 40.0;

    app.zoom_step(1, None);
    assert_eq!(app.zoom_base, 40.0);
    assert_eq!(app.zoom_target, 50.0);
}

/// 在指定视口尺寸下跑一帧画布，走真实的渲染路径。
fn run_canvas(app: &mut PhotoViewer, width: f32, height: f32, events: Vec<egui::Event>) {
    let ctx = egui::Context::default();
    ctx.set_fonts(egui::FontDefinitions::empty());
    run_canvas_ctx(app, &ctx, width, height, events);
}

/// 复用同一个上下文跑一帧画布：跨帧的指针状态才能延续。
fn run_canvas_ctx(
    app: &mut PhotoViewer,
    ctx: &egui::Context,
    width: f32,
    height: f32,
    events: Vec<egui::Event>,
) {
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(width, height),
        )),
        events,
        ..Default::default()
    };
    let output = ctx.run_ui(input, |ui| app.canvas(ui));
    output.drop_without_applying_deltas();
}

/// 跑一帧画布，返回画布上画出的文字。
fn canvas_texts(app: &mut PhotoViewer, width: f32, height: f32) -> Vec<String> {
    let ctx = egui::Context::default();
    ctx.set_fonts(egui::FontDefinitions::empty());
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(width, height),
        )),
        ..Default::default()
    };
    let output = ctx.run_ui(input, |ui| app.canvas(ui));
    let texts = output
        .shapes
        .iter()
        .filter_map(|clipped| match &clipped.shape {
            egui::Shape::Text(text) => Some(text.galley.job.text.clone()),
            _ => None,
        })
        .collect();
    output.drop_without_applying_deltas();
    texts
}

/// 滚轮放大一格的事件。
fn wheel_event() -> egui::Event {
    egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: egui::vec2(0.0, 20.0),
        phase: egui::TouchPhase::End,
        source: egui::MouseWheelSource::Unknown,
        modifiers: egui::Modifiers::default(),
    }
}

/// 左键按下或抬起的事件。
fn pointer_button(pos: egui::Pos2, pressed: bool) -> egui::Event {
    egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::default(),
    }
}

/// 真实画布路径：缩放到 100% 后换图，新图按自己的适配比例显示。
#[test]
fn canvas_restores_fit_zoom_after_switching() {
    let dir = std::env::temp_dir().join("photo-viewer-canvas-zoom-test");
    std::fs::create_dir_all(&dir).unwrap();
    for name in ["a.png", "b.png"] {
        image::RgbaImage::new(4, 4).save(dir.join(name)).unwrap();
    }

    let mut app = PhotoViewer::new();
    open_and_wait(&mut app, &dir.join("a.png"));
    // 模拟解码完成：a.png 是一张大图。
    app.source = Some(Arc::new(image::RgbaImage::new(2000, 1500)));
    app.content_size = [2000, 1500];

    // 首帧画布：按视口适配。
    run_canvas(&mut app, 800.0, 600.0, Vec::new());
    assert!((app.fit_zoom - 40.0).abs() < 0.01, "适配比例应为 40%");

    // 滚轮放大到 100%：每帧一格，走真实的输入路径。
    for _ in 0..6 {
        run_canvas(&mut app, 800.0, 600.0, vec![wheel_event()]);
    }
    assert!(app.zoom_manual, "滚轮缩放后应进入手动缩放");
    assert_eq!(app.zoom_target, 100.0);

    // 换图：初始设定回到适配视口，不沿用上一张的 100%。
    app.step(1);
    assert!(!app.zoom_manual, "换图后不应保留手动缩放");

    // 模拟 b.png 解码完成，再走一帧画布。
    app.source = Some(Arc::new(image::RgbaImage::new(1200, 1800)));
    app.content_size = [1200, 1800];
    run_canvas(&mut app, 800.0, 600.0, Vec::new());
    assert!(
        (app.zoom - 33.3333).abs() < 0.01,
        "新图应按自己的适配比例显示，实际 {}%",
        app.zoom
    );
    assert!((app.zoom - 100.0).abs() > 1.0, "新图不应沿用上一张的 100%");
    assert_eq!(app.zoom_target, app.zoom);

    std::fs::remove_dir_all(&dir).unwrap();
}

/// 平铺窗口：图片等比缩放到不超过窗口尺寸，小图允许放大铺满。
#[test]
fn tiling_scales_image_to_window() {
    let mut app = PhotoViewer::new();
    // 小图：100x100 放进 800x600 的窗口。
    app.source = Some(Arc::new(image::RgbaImage::new(100, 100)));
    app.content_size = [100, 100];
    app.view_size = egui::vec2(800.0, 600.0);
    app.ppp = 1.0;

    app.tile_to_window();
    assert!(app.zoom_manual, "平铺后应进入手动缩放");
    assert!(
        (app.zoom_target - 600.0).abs() < 0.01,
        "100x100 的图在 800x600 窗口里应放大到 600x600，实际 {}%",
        app.zoom_target
    );
    let shown = [
        100.0 * app.zoom_target / 100.0,
        100.0 * app.zoom_target / 100.0,
    ];
    assert!(shown[0] <= 800.0 && shown[1] <= 600.0, "缩放后不应超过窗口");

    // 大图：2000x1500 缩到 800x600 的窗口里。
    app.source = Some(Arc::new(image::RgbaImage::new(2000, 1500)));
    app.content_size = [2000, 1500];
    app.tile_to_window();
    assert!(
        (app.zoom_target - 40.0).abs() < 0.01,
        "大图应缩到刚好铺满窗口，实际 {}%",
        app.zoom_target
    );
    assert!(
        2000.0 * app.zoom_target / 100.0 <= 800.0
            && 1500.0 * app.zoom_target / 100.0 <= 600.0,
        "缩放后不应超过窗口"
    );
}

/// 造一个 100% 缩放用的画布状态：指定原始像素尺寸、视口与当前比例。
fn setup_actual_zoom(app: &mut PhotoViewer, content: [usize; 2], zoom: f32) {
    app.ppp = 1.0;
    app.view_center = egui::vec2(400.0, 300.0);
    app.view_size = egui::vec2(800.0, 600.0);
    app.source = Some(Arc::new(image::RgbaImage::new(
        content[0] as u32,
        content[1] as u32,
    )));
    app.content_size = content;
    app.zoom = zoom;
    app.zoom_target = zoom;
    app.zoom_base = zoom;
    app.zoom_manual = true;
    app.refresh_view_size(Some(app.content_size));
}

/// 让缩放动画收敛到目标比例，并按收敛后的比例刷新显示尺寸与偏移。
fn settle_zoom(app: &mut PhotoViewer) {
    app.zoom = app.zoom_target;
    app.refresh_view_size(Some(app.content_size));
    app.pan = app.image_pan();
}

/// 缩放到 100%：图片中心在缩放前后停在原位。
#[test]
fn zoom_to_actual_keeps_image_center_in_place() {
    let mut app = PhotoViewer::new();
    setup_actual_zoom(&mut app, [1600, 1200], 75.0);
    // 图片中心偏下 100 点。
    app.pan_drag = egui::vec2(0.0, 100.0);
    app.pan = app.image_pan();

    app.zoom_to_actual();
    assert_eq!(app.zoom_target, 100.0, "应缩放到 100%");
    assert!(app.zoom_manual, "100% 缩放后应保持手动缩放");

    settle_zoom(&mut app);
    assert!((app.pan.x).abs() < 0.01, "横向偏移应保持 0，实际 {}", app.pan.x);
    assert!(
        (app.pan.y - 100.0).abs() < 0.01,
        "纵向偏移应保持 100，实际 {}",
        app.pan.y
    );
}

/// 缩放到 100% 后图片比窗口小：整图居中。
#[test]
fn zoom_to_actual_centers_image_that_fits_viewport() {
    let mut app = PhotoViewer::new();
    setup_actual_zoom(&mut app, [400, 300], 150.0);
    // 先给一个偏移，缩放后图片装进视口，应回到中心。
    app.pan_drag = egui::vec2(40.0, 30.0);
    app.pan = app.image_pan();

    app.zoom_to_actual();
    settle_zoom(&mut app);
    assert_eq!(app.pan.x, 0.0, "图片小于视口时应横向居中");
    assert_eq!(app.pan.y, 0.0, "图片小于视口时应纵向居中");
}

/// 缩放到 100% 后只有一边小于窗口：那一边居中，另一边保持原位。
#[test]
fn zoom_to_actual_centers_only_the_axis_that_fits() {
    let mut app = PhotoViewer::new();
    // 宽图：横向超出视口，纵向装得下。
    setup_actual_zoom(&mut app, [1600, 300], 75.0);
    app.pan_drag = egui::vec2(30.0, 40.0);
    app.pan = app.image_pan();

    app.zoom_to_actual();
    settle_zoom(&mut app);
    assert!(
        (app.pan.x - 30.0).abs() < 0.01,
        "横向超出视口，应保持偏移，实际 {}",
        app.pan.x
    );
    assert_eq!(app.pan.y, 0.0, "纵向小于视口，应居中");
}

/// 没有图片时 100% 缩放不改动任何状态。
#[test]
fn zoom_to_actual_without_image_does_nothing() {
    let mut app = PhotoViewer::new();
    app.zoom = 42.0;
    app.zoom_target = 42.0;
    app.zoom_to_actual();
    assert_eq!(app.zoom_target, 42.0, "没有图片时不应改动缩放");
    assert!(!app.zoom_manual, "没有图片时不应进入手动缩放");
}

/// 边缘点击换图：本帧不能再按旧尺寸请求纹理，否则会多生成一张全分辨率纹理。
#[test]
fn edge_click_switch_skips_stale_texture_request() {
    let dir = std::env::temp_dir().join("photo-viewer-edge-click-test");
    std::fs::create_dir_all(&dir).unwrap();
    for name in ["a.png", "b.png"] {
        image::RgbaImage::new(4, 4).save(dir.join(name)).unwrap();
    }

    let mut app = PhotoViewer::new();
    open_and_wait(&mut app, &dir.join("a.png"));
    // 模拟解码完成：a.png 是一张大图。
    app.source = Some(Arc::new(image::RgbaImage::new(2000, 1500)));
    app.content_size = [2000, 1500];

    let ctx = egui::Context::default();
    ctx.set_fonts(egui::FontDefinitions::empty());
    // 先跑一帧让画布登记交互区：egui 的点击命中用的是上一帧的部件矩形。
    run_canvas_ctx(&mut app, &ctx, 800.0, 600.0, Vec::new());
    // 右边缘感应区内的按下与抬起。
    let pos = egui::pos2(797.0, 300.0);
    run_canvas_ctx(
        &mut app,
        &ctx,
        800.0,
        600.0,
        vec![pointer_button(pos, true)],
    );
    run_canvas_ctx(
        &mut app,
        &ctx,
        800.0,
        600.0,
        vec![pointer_button(pos, false)],
    );

    assert_eq!(app.current_name(), "b.png", "边缘点击应换到下一张");
    assert!(
        app.want_px.is_none(),
        "换图当帧不应按旧尺寸请求纹理，实际请求 {:?}",
        app.want_px
    );

    std::fs::remove_dir_all(&dir).unwrap();
}

/// 换图结果只报告真正换图的情况：边界与识别中都不算。
#[test]
fn step_reports_whether_image_changed() {
    let dir = std::env::temp_dir().join("photo-viewer-step-report-test");
    std::fs::create_dir_all(&dir).unwrap();
    for name in ["a.png", "b.png"] {
        image::RgbaImage::new(4, 4).save(dir.join(name)).unwrap();
    }

    let mut app = PhotoViewer::new();
    open_and_wait(&mut app, &dir.join("a.png"));
    assert!(app.step(1), "正常换图应报告成功");
    assert!(!app.step(1), "末图停留应报告未换图");

    std::fs::remove_dir_all(&dir).unwrap();
}

/// 真实画布路径：缩小到小于视口后，图片回到视口中心且不超出视口。
#[test]
fn canvas_centers_image_after_zoom_out_below_fit() {
    let dir = std::env::temp_dir().join("photo-viewer-canvas-fit-test");
    std::fs::create_dir_all(&dir).unwrap();
    image::RgbaImage::new(4, 4).save(dir.join("a.png")).unwrap();

    let mut app = PhotoViewer::new();
    open_and_wait(&mut app, &dir.join("a.png"));
    app.source = Some(Arc::new(image::RgbaImage::new(2000, 1500)));
    app.content_size = [2000, 1500];

    // 首帧画布：按视口适配（800x600 → 40%），图片刚好占满视口。
    run_canvas(&mut app, 800.0, 600.0, Vec::new());
    assert!((app.fit_zoom - 40.0).abs() < 0.01, "适配比例应为 40%");

    // 缩小一格到 30%：图片 600x450 已小于视口，应居中显示。
    app.zoom_step(-1, None);
    app.zoom = app.zoom_target;
    run_canvas(&mut app, 800.0, 600.0, Vec::new());

    assert!(app.view_image_size.x <= app.view_size.x);
    assert!(app.view_image_size.y <= app.view_size.y);
    assert_eq!(app.pan.x, 0.0, "横向应与视口中心对齐");
    assert_eq!(app.pan.y, 0.0, "纵向应与视口中心对齐");

    // 图片矩形完全落在视口内。
    let rect = app.image_rect;
    let view = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 600.0));
    assert!(view.contains_rect(rect), "图片不应超出视口边界");

    std::fs::remove_dir_all(&dir).unwrap();
}

/// 内边距生效：适配视口时图片与窗口上下边缘留出设定间距。
#[test]
fn padding_shrinks_fit_area() {
    let dir = std::env::temp_dir().join("photo-viewer-padding-fit-test");
    std::fs::create_dir_all(&dir).unwrap();
    image::RgbaImage::new(4, 4).save(dir.join("a.png")).unwrap();

    let mut app = PhotoViewer::new();
    app.settings.padding = 10;
    open_and_wait(&mut app, &dir.join("a.png"));
    app.source = Some(Arc::new(image::RgbaImage::new(2000, 1500)));
    app.content_size = [2000, 1500];

    run_canvas(&mut app, 800.0, 600.0, Vec::new());

    // 内容区为 780x580，图片按它适配，上下各留 10px。
    assert!(
        (app.image_rect.top() - 10.0).abs() < 0.01,
        "图片顶部应留出 10px，实际 {}",
        app.image_rect.top()
    );
    assert!(
        (600.0 - 10.0 - app.image_rect.bottom()).abs() < 0.01,
        "图片底部应留出 10px，实际 {}",
        app.image_rect.bottom()
    );

    std::fs::remove_dir_all(&dir).unwrap();
}

/// 内边距生效：图片拖到最边缘时与窗口仍保留设定间距。
#[test]
fn padding_keeps_gap_at_viewport_edge() {
    let dir = std::env::temp_dir().join("photo-viewer-padding-drag-test");
    std::fs::create_dir_all(&dir).unwrap();
    image::RgbaImage::new(4, 4).save(dir.join("a.png")).unwrap();

    let mut app = PhotoViewer::new();
    app.settings.padding = 10;
    open_and_wait(&mut app, &dir.join("a.png"));
    app.source = Some(Arc::new(image::RgbaImage::new(3000, 2000)));
    app.content_size = [3000, 2000];
    // 手动放大到超出内容区，图片才能被拖动。
    app.zoom_manual = true;
    app.zoom = 60.0;
    app.zoom_target = 60.0;
    run_canvas(&mut app, 800.0, 600.0, Vec::new());

    // 拖到最右：图片左边缘留出 10px。
    app.apply_drag(egui::vec2(9999.0, 0.0));
    run_canvas(&mut app, 800.0, 600.0, Vec::new());
    assert!(
        (app.image_rect.left() - 10.0).abs() < 0.01,
        "图片左边缘应留出 10px，实际 {}",
        app.image_rect.left()
    );

    // 拖到最左：图片右边缘留出 10px。
    app.apply_drag(egui::vec2(-9999.0, 0.0));
    run_canvas(&mut app, 800.0, 600.0, Vec::new());
    assert!(
        (800.0 - 10.0 - app.image_rect.right()).abs() < 0.01,
        "图片右边缘应留出 10px，实际 {}",
        app.image_rect.right()
    );

    std::fs::remove_dir_all(&dir).unwrap();
}

/// 换图时设置与编辑窗口自动关闭。
#[test]
fn switching_closes_floating_windows() {
    let dir = std::env::temp_dir().join("photo-viewer-close-panels-test");
    std::fs::create_dir_all(&dir).unwrap();
    for name in ["a.png", "b.png"] {
        image::RgbaImage::new(4, 4).save(dir.join(name)).unwrap();
    }

    let mut app = PhotoViewer::new();
    open_and_wait(&mut app, &dir.join("a.png"));
    app.settings_open = true;
    app.edit_open = true;

    app.step(1);
    assert_eq!(app.current_name(), "b.png");
    assert!(!app.settings_open, "换图后设置窗口应关闭");
    assert!(!app.edit_open, "换图后编辑窗口应关闭");

    std::fs::remove_dir_all(&dir).unwrap();
}

/// 自绘的紧凑标题栏比 egui 默认标题栏更矮。
#[test]
fn compact_title_bar_is_shorter_than_default() {
    let ctx = egui::Context::default();
    let mut default_h = 0.0;
    let mut compact_h = 0.0;
    // 窗口首帧只测量尺寸，多跑几帧让它稳定。
    for _ in 0..3 {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(800.0, 600.0),
            )),
            ..Default::default()
        };
        let output = ctx.run_pass(input, |ctx| {
            let default = egui::Window::new("默认").resizable(false).show(ctx, |ui| {
                ui.label("内容");
            });
            let compact = egui::Window::new("紧凑")
                .resizable(false)
                .title_bar(false)
                .show(ctx, |ui| {
                    compact_title(ui, "紧凑", egui::Color32::WHITE);
                    ui.label("内容");
                });
            if let Some(window) = default {
                default_h = window.response.rect.height();
            }
            if let Some(window) = compact {
                compact_h = window.response.rect.height();
            }
        });
        output.drop_without_applying_deltas();
    }

    eprintln!("[test] 默认标题栏 {default_h}，紧凑标题栏 {compact_h}");
    assert!(
        compact_h < default_h,
        "紧凑标题栏应比默认矮：{compact_h} vs {default_h}"
    );
}

/// 控制栏高度被正确测量，浮动窗口据此避让。
#[test]
fn control_bar_height_is_measured() {
    let ctx = egui::Context::default();
    let mut app = PhotoViewer::new();
    let mut height = 0.0;
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(800.0, 600.0),
        )),
        ..Default::default()
    };
    let output = ctx.run_pass(input, |ctx| {
        let response = ctx.root_ui(|ui| {
            egui::Panel::bottom("controls")
                .frame(
                    egui::Frame::new()
                        .fill(egui::Color32::WHITE)
                        .inner_margin(egui::Margin::symmetric(8, 6)),
                )
                .show(ui, |ui| app.controls(ui))
        });
        height = response.response.rect.height();
    });
    output.drop_without_applying_deltas();

    // 图标按钮加上内边距，控制栏高度应在 20~80 点之间。
    assert!(
        (20.0..80.0).contains(&height),
        "控制栏高度测量异常：{height}"
    );
}

/// 跑一帧控制栏，返回控制栏矩形、文字位置与首个矢量图标的中心。
fn control_bar_ctx(
    app: &mut PhotoViewer,
    ctx: &egui::Context,
    events: Vec<egui::Event>,
) -> (egui::Rect, Vec<(String, egui::Pos2)>, Option<egui::Pos2>) {
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(800.0, 600.0),
        )),
        events,
        ..Default::default()
    };
    let mut rect = egui::Rect::ZERO;
    let output = ctx.run_pass(input, |ctx| {
        rect = ctx
            .root_ui(|ui| {
                egui::Panel::bottom("controls")
                    .frame(
                        egui::Frame::new()
                            .fill(egui::Color32::WHITE)
                            .inner_margin(egui::Margin::symmetric(8, 6)),
                    )
                    .show(ui, |ui| app.controls(ui))
            })
            .response
            .rect;
    });
    let mut texts = Vec::new();
    // 展开按钮的图标是控制栏里第一个画出来的折线（矢量路径）。
    let mut icon = None;
    for clipped in &output.shapes {
        match &clipped.shape {
            egui::Shape::Text(text) => {
                texts.push((text.galley.job.text.clone(), text.pos));
            }
            egui::Shape::Path(path) if icon.is_none() => {
                let mut bounds = egui::Rect::ZERO;
                for (index, point) in path.points.iter().enumerate() {
                    if index == 0 {
                        bounds = egui::Rect::from_min_max(*point, *point);
                    } else {
                        bounds.extend_with(*point);
                    }
                }
                icon = Some(bounds.center());
            }
            _ => {}
        }
    }
    output.drop_without_applying_deltas();
    (rect, texts, icon)
}

/// 跑几帧控制栏让布局稳定，再返回矩形、文字位置与首个矢量图标的中心。
///
/// 底部面板的位置依赖上一帧的面板高度，展开或收起后要几帧才稳定，
/// 否则按下时按钮还在上一帧的位置，点击会落空。
fn control_bar_stable(
    app: &mut PhotoViewer,
    ctx: &egui::Context,
) -> (egui::Rect, Vec<(String, egui::Pos2)>, Option<egui::Pos2>) {
    for _ in 0..3 {
        control_bar_ctx(app, ctx, Vec::new());
    }
    control_bar_ctx(app, ctx, Vec::new())
}

/// 控制栏可展开成两行：点击最左侧的图标按钮切换，主排始终在下半部分。
#[test]
fn control_bar_toggles_between_one_and_two_rows() {
    let ctx = egui::Context::default();
    ctx.set_fonts(egui::FontDefinitions::empty());
    let mut app = PhotoViewer::new();

    let (collapsed_rect, collapsed_texts, collapsed_icon) = control_bar_stable(&mut app, &ctx);
    assert!(!app.controls_expanded, "初始应为一行");
    let icon = collapsed_icon.expect("控制栏应画出图标按钮");
    // 按钮用图标表示，不再显示文字。
    assert!(
        !collapsed_texts.iter().any(|(text, _)| text == "弹出" || text == "收回"),
        "展开按钮不应显示文字"
    );
    // 缩放比例文字在单排里位于控制栏中部。
    let zoom = collapsed_texts
        .iter()
        .find(|(text, _)| text == "100%")
        .map(|(_, pos)| pos.y)
        .expect("控制栏应显示缩放比例");
    assert!(
        (zoom - collapsed_rect.center().y).abs() < 12.0,
        "一行时缩放比例应在控制栏中部，实际 {zoom} vs {:?}",
        collapsed_rect.center().y
    );

    // 点击最左侧的展开按钮。
    control_bar_ctx(&mut app, &ctx, vec![pointer_button(icon, true)]);
    control_bar_ctx(&mut app, &ctx, vec![pointer_button(icon, false)]);
    assert!(app.controls_expanded, "点击展开按钮后应变成两行");

    // 展开后主排在下半部分，冷门功能排在它上方。
    let (expanded_rect, expanded_texts, expanded_icon) = control_bar_stable(&mut app, &ctx);
    assert!(
        expanded_rect.height() > collapsed_rect.height(),
        "展开后控制栏应更高：{:?} vs {:?}",
        expanded_rect.height(),
        collapsed_rect.height()
    );
    let zoom = expanded_texts
        .iter()
        .find(|(text, _)| text == "100%")
        .map(|(_, pos)| pos.y)
        .expect("控制栏应显示缩放比例");
    assert!(
        zoom > expanded_rect.center().y,
        "展开后主排应在控制栏下半部分，实际 {zoom} vs {:?}",
        expanded_rect.center().y
    );

    // 再点一次收回，控制栏恢复一行。
    let icon = expanded_icon.expect("控制栏应画出图标按钮");
    control_bar_ctx(&mut app, &ctx, vec![pointer_button(icon, true)]);
    control_bar_ctx(&mut app, &ctx, vec![pointer_button(icon, false)]);
    assert!(!app.controls_expanded, "再次点击应收回第二排");
}

/// 浮动窗口固定在右下角，并避开底部控制栏。
#[test]
fn floating_window_avoids_control_bar() {
    let ctx = egui::Context::default();
    ctx.set_fonts(egui::FontDefinitions::empty());
    let mut app = PhotoViewer::new();
    app.settings_open = true;
    app.controls_height = 40.0;

    // 窗口首帧只测量尺寸，多跑几帧让它稳定。
    let mut rect = egui::Rect::ZERO;
    for _ in 0..4 {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1000.0, 800.0),
            )),
            ..Default::default()
        };
        let output = ctx.run_pass(input, |ctx| {
            rect = app.settings_window(ctx).unwrap_or(rect);
        });
        output.drop_without_applying_deltas();
    }

    assert!(
        (rect.right() - (1000.0 - WINDOW_MARGIN)).abs() < 1.0,
        "窗口应贴住右边缘，实际 {rect:?}"
    );
    assert!(
        (rect.bottom() - (800.0 - WINDOW_MARGIN - 40.0)).abs() < 1.0,
        "窗口底边应在控制栏之上，实际 {rect:?}"
    );
}

/// 编辑窗口：抬头与选项排在同一行，各组抬头互相对齐。
#[test]
fn edit_window_puts_label_and_options_on_one_row() {
    let ctx = egui::Context::default();
    ctx.set_fonts(egui::FontDefinitions::empty());
    let mut app = PhotoViewer::new();
    app.edit_open = true;
    app.source = Some(Arc::new(image::RgbaImage::new(4, 4)));

    // 窗口首帧只测量尺寸，多跑几帧让内容稳定。
    let mut texts: Vec<(String, egui::Pos2)> = Vec::new();
    for _ in 0..3 {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1000.0, 800.0),
            )),
            ..Default::default()
        };
        let output = ctx.run_pass(input, |ctx| app.edit_window(ctx));
        texts.clear();
        for clipped in &output.shapes {
            if let egui::Shape::Text(text) = &clipped.shape {
                texts.push((text.galley.job.text.clone(), text.pos));
            }
        }
        output.drop_without_applying_deltas();
    }

    let row = |label: &str| -> f32 {
        texts
            .iter()
            .find(|(text, _)| text == label)
            .map(|(_, pos)| pos.y)
            .unwrap_or_else(|| panic!("编辑窗口应显示 {label}"))
    };
    // 抬头与选项同行：基线相差不到半行。
    assert!(
        (row("缩放") - row("25%")).abs() < 8.0,
        "缩放抬头应与选项同行：{} vs {}",
        row("缩放"),
        row("25%")
    );
    assert!(
        (row("翻转") - row("水平")).abs() < 8.0,
        "翻转抬头应与选项同行：{} vs {}",
        row("翻转"),
        row("水平")
    );
    assert!(
        (row("旋转") - row("90°")).abs() < 8.0,
        "旋转抬头应与选项同行：{} vs {}",
        row("旋转"),
        row("90°")
    );
    // 饱和度与自然饱和度是两组，各占一行。
    assert!(
        (row("饱和度") - row("自然饱和度")).abs() > 10.0,
        "饱和度与自然饱和度应分成两行"
    );
}

/// 真实画布路径：缩小到与视口等大时，偏移是渐进的，不会突然跳回中心。
#[test]
fn canvas_zoom_out_to_fit_moves_center_smoothly() {
    let dir = std::env::temp_dir().join("photo-viewer-canvas-smooth-test");
    std::fs::create_dir_all(&dir).unwrap();
    image::RgbaImage::new(4, 4).save(dir.join("a.png")).unwrap();

    let mut app = PhotoViewer::new();
    open_and_wait(&mut app, &dir.join("a.png"));
    app.source = Some(Arc::new(image::RgbaImage::new(2000, 1500)));
    app.content_size = [2000, 1500];

    // 先按 100% 显示图片，锚点取靠右的鼠标位置。
    app.zoom_manual = true;
    app.zoom = 100.0;
    app.zoom_target = 100.0;
    run_canvas(&mut app, 800.0, 600.0, Vec::new());
    app.set_zoom_anchor(Some(egui::pos2(700.0, 300.0)));

    // 从 50% 逐步缩到 40%（图片刚好等于视口）。
    app.zoom = 50.0;
    app.zoom_target = 50.0;
    run_canvas(&mut app, 800.0, 600.0, Vec::new());
    let start = app.pan.x;

    let mut previous = start;
    let mut max_step = 0.0f32;
    let mut zoom = 50.0f32;
    while zoom > 40.0 {
        zoom -= 0.5;
        app.zoom = zoom;
        app.zoom_target = zoom;
        run_canvas(&mut app, 800.0, 600.0, Vec::new());
        let step = (app.pan.x - previous).abs();
        max_step = max_step.max(step);
        previous = app.pan.x;
    }

    let travel = (app.pan.x - start).abs();
    assert!(travel > 1.0, "本用例需要明显的偏移变化，实际 {travel}");
    assert!(
        max_step < travel * 0.3,
        "偏移跳变过大：最大步进 {max_step}，总位移 {travel}"
    );
    assert!(app.pan.x.abs() < 0.01, "缩到视口大小时应居中");

    std::fs::remove_dir_all(&dir).unwrap();
}

/// 识别进行中禁止切换图片。
#[test]
fn step_is_blocked_while_ocr_running() {
    let dir = std::env::temp_dir().join("photo-viewer-ocr-step-test");
    std::fs::create_dir_all(&dir).unwrap();
    for name in ["a.png", "b.png", "c.png"] {
        image::RgbaImage::new(4, 4).save(dir.join(name)).unwrap();
    }

    let mut app = PhotoViewer::new();
    open_and_wait(&mut app, &dir.join("b.png"));
    app.ocr_running = true;
    app.step(1);
    assert_eq!(app.current_name(), "b.png", "识别进行中不应换图");

    app.ocr_running = false;
    app.step(1);
    assert_eq!(app.current_name(), "c.png");

    std::fs::remove_dir_all(&dir).unwrap();
}

/// 识别进行中禁止打开其它图片，避免结果与当前图片错位。
#[test]
fn open_is_blocked_while_ocr_running() {
    let dir = std::env::temp_dir().join("photo-viewer-ocr-open-test");
    std::fs::create_dir_all(&dir).unwrap();
    for name in ["a.png", "b.png"] {
        image::RgbaImage::new(4, 4).save(dir.join(name)).unwrap();
    }

    let mut app = PhotoViewer::new();
    open_and_wait(&mut app, &dir.join("a.png"));
    app.ocr_running = true;
    open_and_wait(&mut app, &dir.join("b.png"));
    assert_eq!(app.current_name(), "a.png", "识别进行中不应切换图片");

    app.ocr_running = false;
    open_and_wait(&mut app, &dir.join("b.png"));
    assert_eq!(app.current_name(), "b.png");

    std::fs::remove_dir_all(&dir).unwrap();
}

/// 换图后应从缓存恢复该图的识别结果，缓存未命中则清空。
#[test]
fn restore_ocr_boxes_reads_from_cache() {
    let dir = std::env::temp_dir().join("photo-viewer-ocr-restore-test");
    std::fs::create_dir_all(&dir).unwrap();
    for name in ["a.png", "b.png"] {
        image::RgbaImage::new(4, 4).save(dir.join(name)).unwrap();
    }

    let mut app = PhotoViewer::new();
    open_and_wait(&mut app, &dir.join("a.png"));
    assert!(app.ocr_boxes.is_empty());

    // 写入缓存后换到 b，再换回 a 应能恢复。
    let boxes = vec![TextBox {
        quad: [(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)],
        text: "缓存文字".to_string(),
        score: 0.95,
    }];
    app.ocr_cache.put(dir.join("a.png"), boxes);
    app.step(1);
    assert_eq!(app.current_name(), "b.png");
    assert!(app.ocr_boxes.is_empty(), "b 没有缓存应清空");

    app.step(-1);
    assert_eq!(app.current_name(), "a.png");
    assert_eq!(app.ocr_boxes.len(), 1);
    assert_eq!(app.ocr_boxes[0].text, "缓存文字");

    std::fs::remove_dir_all(&dir).unwrap();
}

/// 图片识别按当前显示的路径走：缓存命中直接上屏，不发起推理。
#[test]
fn ocr_uses_current_path_and_hits_cache() {
    let dir = std::env::temp_dir().join("photo-viewer-ocr-current-path-test");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("a.png");
    image::RgbaImage::new(4, 4).save(&path).unwrap();

    let mut app = PhotoViewer::new();
    open_and_wait(&mut app, &path);
    app.ocr_cache.put(
        path.clone(),
        vec![TextBox {
            quad: [(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)],
            text: "当前图".to_string(),
            score: 0.9,
        }],
    );

    app.run_ocr();
    assert!(!app.ocr_running, "命中缓存不应发起推理");
    assert_eq!(app.ocr_boxes.len(), 1);
    assert_eq!(app.ocr_boxes[0].text, "当前图");

    std::fs::remove_dir_all(&dir).unwrap();
}

/// 文本框命中检测：框内点命中，框外点不命中。
#[test]
fn ocr_box_at_detects_hit_inside_box() {
    let mut app = PhotoViewer::new();
    app.ocr_boxes = vec![TextBox {
        quad: [(10.0, 10.0), (110.0, 10.0), (110.0, 60.0), (10.0, 60.0)],
        text: "文字".to_string(),
        score: 0.9,
    }];
    // 原图 200x100 显示在 rect(0,0)-(400,200)，即 2 倍缩放。
    let rect = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(400.0, 200.0));
    let original = [200usize, 100usize];

    // 原图 (50, 30) → 显示坐标 (100, 60)，在框内。
    assert_eq!(app.ocr_box_at(egui::pos2(100.0, 60.0), rect, original), Some(0));
    // 显示坐标 (300, 150) 对应原图 (150, 75)，在框外。
    assert_eq!(app.ocr_box_at(egui::pos2(300.0, 150.0), rect, original), None);
}

/// 多边形命中检测。
#[test]
fn point_in_polygon_identifies_region() {
    let square = [
        egui::pos2(0.0, 0.0),
        egui::pos2(10.0, 0.0),
        egui::pos2(10.0, 10.0),
        egui::pos2(0.0, 10.0),
    ];
    assert!(point_in_polygon(egui::pos2(5.0, 5.0), &square));
    assert!(!point_in_polygon(egui::pos2(15.0, 5.0), &square));
    assert!(!point_in_polygon(egui::pos2(5.0, 15.0), &square));
}

/// 造两张测试图片，并返回所在目录。
fn edit_fixture(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(name);
    std::fs::create_dir_all(&dir).unwrap();
    for file in ["a.png", "b.png"] {
        image::RgbaImage::new(8, 4).save(dir.join(file)).unwrap();
    }
    dir
}

/// 打开图片并塞入已解码的原图，模拟解码完成后的状态。
fn opened_app(dir: &Path) -> PhotoViewer {
    let mut app = PhotoViewer::new();
    open_and_wait(&mut app, &dir.join("a.png"));
    app.source = Some(Arc::new(image::RgbaImage::new(8, 4)));
    app.content_size = [8, 4];
    app
}

/// 保存编辑会覆盖原图，并复位编辑状态。
#[test]
fn save_edits_overwrites_original_file() {
    let dir = edit_fixture("photo-viewer-edit-save-test");
    let mut app = opened_app(&dir);
    app.edit.scale = Some(50);
    app.save_edits();

    let saved = image::open(dir.join("a.png")).unwrap().to_rgba8();
    assert_eq!((saved.width(), saved.height()), (4, 2));
    assert!(!app.edit.is_modified(), "保存后不应再有未保存的修改");
    assert!(app.preview.is_none());

    std::fs::remove_dir_all(&dir).unwrap();
}

/// 自动保存关闭时，换图会放弃编辑，原图保持不变。
#[test]
fn switching_discards_edits_when_auto_save_is_off() {
    let dir = edit_fixture("photo-viewer-edit-discard-test");
    let mut app = opened_app(&dir);
    app.settings.auto_save_edit = false;
    app.edit.scale = Some(50);
    app.step(1);

    assert_eq!(app.current_name(), "b.png");
    let saved = image::open(dir.join("a.png")).unwrap().to_rgba8();
    assert_eq!((saved.width(), saved.height()), (8, 4), "自动保存关闭时不应改写原图");
    assert!(!app.edit.is_modified());
    assert!(app.preview.is_none());

    std::fs::remove_dir_all(&dir).unwrap();
}

/// 自动保存开启时，换图会先把编辑写回原图。
#[test]
fn switching_saves_edits_when_auto_save_is_on() {
    let dir = edit_fixture("photo-viewer-edit-autosave-test");
    let mut app = opened_app(&dir);
    app.settings.auto_save_edit = true;
    app.edit.scale = Some(50);
    app.step(1);

    assert_eq!(app.current_name(), "b.png");
    let saved = image::open(dir.join("a.png")).unwrap().to_rgba8();
    assert_eq!((saved.width(), saved.height()), (4, 2), "自动保存开启时应改写原图");
    assert!(!app.edit.is_modified());

    std::fs::remove_dir_all(&dir).unwrap();
}

/// 建一个两张 8x4 白图的目录，用于注释相关用例。
fn anno_fixture(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(name);
    std::fs::create_dir_all(&dir).unwrap();
    for file in ["a.png", "b.png"] {
        image::RgbaImage::from_pixel(8, 4, image::Rgba([255, 255, 255, 255]))
            .save(dir.join(file))
            .unwrap();
    }
    dir
}

/// 打开图片并塞入已解码的白底原图，模拟解码完成后的状态。
fn opened_anno_app(dir: &Path) -> PhotoViewer {
    let mut app = PhotoViewer::new();
    open_and_wait(&mut app, &dir.join("a.png"));
    app.source = Some(Arc::new(
        image::RgbaImage::from_pixel(8, 4, image::Rgba([255, 255, 255, 255])),
    ));
    app.content_size = [8, 4];
    app
}

/// 一条盖住左上角的红色矩形注释。
fn sample_annotation() -> annotation::Annotation {
    annotation::Annotation {
        shape: annotation::Shape::Rect,
        color: annotation::Color::Red,
        width_pct: 50.0,
        start: egui::Vec2::new(0.0, 0.0),
        end: egui::Vec2::new(0.5, 0.5),
    }
}

/// 手动保存注释会把注释写进原图并清空注释列表。
#[test]
fn saving_annotations_writes_them_into_the_original_file() {
    let dir = anno_fixture("photo-viewer-anno-save-test");
    let mut app = opened_anno_app(&dir);
    app.annotations.push(sample_annotation());

    app.save_annotations();
    assert!(app.annotations.is_empty(), "保存后注释列表应清空");
    let saved = image::open(dir.join("a.png")).unwrap().to_rgba8();
    assert_eq!(
        saved.get_pixel(0, 0).0,
        [220, 40, 40, 255],
        "原图应被写入注释"
    );
    assert_eq!(
        saved.get_pixel(7, 3).0,
        [255, 255, 255, 255],
        "未覆盖处应保持原样"
    );

    std::fs::remove_dir_all(&dir).unwrap();
}

/// 没有注释时保存给出提示，不改动原图。
#[test]
fn saving_without_annotations_reports_nothing_to_save() {
    let dir = anno_fixture("photo-viewer-anno-empty-test");
    let mut app = opened_anno_app(&dir);
    app.save_annotations();
    assert_eq!(app.status.as_deref(), Some("没有需要保存的注释"));

    std::fs::remove_dir_all(&dir).unwrap();
}

/// 有未保存的注释时换图被推迟，注释保留等待确认。
#[test]
fn switching_with_unsaved_annotations_is_deferred() {
    let dir = anno_fixture("photo-viewer-anno-defer-test");
    let mut app = opened_anno_app(&dir);
    app.settings.auto_save_annotation = false;
    app.annotations.push(sample_annotation());

    app.step(1);
    assert_eq!(app.current_name(), "a.png", "有未保存注释时不应直接换图");
    assert!(app.pending_switch.is_some(), "换图请求应被推迟");
    assert_eq!(app.annotations.len(), 1, "推迟期间注释应保留");

    std::fs::remove_dir_all(&dir).unwrap();
}

/// 自动保存开启时，换图前把注释写回原图再切换。
#[test]
fn switching_auto_saves_annotations_when_enabled() {
    let dir = anno_fixture("photo-viewer-anno-autosave-test");
    let mut app = opened_anno_app(&dir);
    app.settings.auto_save_annotation = true;
    app.annotations.push(sample_annotation());

    app.step(1);
    assert_eq!(app.current_name(), "b.png", "自动保存后应正常换图");
    assert!(app.annotations.is_empty(), "保存后注释列表应清空");
    let saved = image::open(dir.join("a.png")).unwrap().to_rgba8();
    assert_eq!(
        saved.get_pixel(0, 0).0,
        [220, 40, 40, 255],
        "自动保存应把注释写进原图"
    );

    std::fs::remove_dir_all(&dir).unwrap();
}

/// 编辑更新显示内容时保留旧纹理，避免画面闪烁。
#[test]
fn editing_keeps_old_texture_until_new_one_arrives() {
    let dir = edit_fixture("photo-viewer-edit-texture-test");
    let mut app = opened_app(&dir);
    let ctx = egui::Context::default();
    let pixels = vec![egui::Color32::WHITE; 4];
    app.tex = Some(ctx.load_texture(
        "t",
        egui::ColorImage::new([2, 2], pixels),
        egui::TextureOptions::LINEAR,
    ));
    app.tex_px = [2, 2];

    app.edit.saturation = 50.0;
    app.refresh_preview();

    // 等后台预览渲染完成，内容换上来的瞬间旧纹理仍要留着。
    for _ in 0..200 {
        app.poll_editor();
        if app.preview.is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(app.preview.is_some(), "编辑后应生成预览");
    assert!(app.tex.is_some(), "编辑时应保留旧纹理，避免画面空白");
    assert!(app.texture_stale, "内容换上后纹理应标记为待更新");

    std::fs::remove_dir_all(&dir).unwrap();
}

/// 编辑会清空当前图片的识别结果。
#[test]
fn editing_clears_ocr_results() {
    let dir = edit_fixture("photo-viewer-edit-ocr-test");
    let mut app = opened_app(&dir);
    app.ocr_boxes = vec![TextBox {
        quad: [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)],
        text: "旧文字".to_string(),
        score: 0.9,
    }];
    app.ocr_cache.put(
        dir.join("a.png"),
        vec![TextBox {
            quad: [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)],
            text: "旧文字".to_string(),
            score: 0.9,
        }],
    );

    app.edit.saturation = 50.0;
    app.refresh_preview();
    app.clear_ocr();

    assert!(app.ocr_boxes.is_empty(), "编辑后应清空识别结果");
    assert!(app.ocr_cache.get(&dir.join("a.png")).is_none(), "编辑后应清空识别缓存");

    // 预览在后台线程渲染，等结果回来。
    for _ in 0..200 {
        app.poll_editor();
        if app.preview.is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(app.preview.is_some(), "编辑后应生成预览");

    std::fs::remove_dir_all(&dir).unwrap();
}

/// 轮询后台解码结果，直到条件成立或超时。
fn wait_until(app: &mut PhotoViewer, timeout: Duration, cond: impl Fn(&PhotoViewer) -> bool) -> bool {
    let ctx = egui::Context::default();
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        app.poll(&ctx);
        if cond(app) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    false
}

/// 加载途中继续切换：最终显示的是最后请求的那张图片。
#[test]
fn switching_during_load_shows_last_requested_image() {
    let dir = std::env::temp_dir().join("photo-viewer-switch-during-load-test");
    std::fs::create_dir_all(&dir).unwrap();
    // 尺寸各不相同，解码结果能直接看出是哪一张。
    image::RgbaImage::new(10, 10).save(dir.join("a.png")).unwrap();
    image::RgbaImage::new(20, 20).save(dir.join("b.png")).unwrap();
    image::RgbaImage::new(30, 30).save(dir.join("c.png")).unwrap();

    let mut app = PhotoViewer::new();
    open_and_wait(&mut app, &dir.join("a.png"));
    // 第一张还没解码完就继续点下一张。
    app.step(1);
    app.step(1);
    assert_eq!(app.current_name(), "c.png", "连续切换应走到第三张");

    assert!(
        wait_until(&mut app, Duration::from_secs(10), |app| app.source.is_some()),
        "解码结果应在超时前送达"
    );
    assert_eq!(app.content_size, [30, 30], "应显示最后请求的 c.png");
    assert!(!app.load_failed, "正常图片不应标记为加载失败");

    std::fs::remove_dir_all(&dir).unwrap();
}

/// 图片解码失败时提示「图片加载失败」。
#[test]
fn failed_load_reports_failure() {
    let dir = std::env::temp_dir().join("photo-viewer-load-failed-test");
    std::fs::create_dir_all(&dir).unwrap();
    // 扩展名合法但内容不是图片，解码必然失败。
    std::fs::write(dir.join("bad.png"), b"not an image").unwrap();

    let mut app = PhotoViewer::new();
    open_and_wait(&mut app, &dir.join("bad.png"));

    assert!(
        wait_until(&mut app, Duration::from_secs(10), |app| app.load_failed),
        "解码失败应在超时前被感知"
    );
    assert_eq!(app.status.as_deref(), Some("图片加载失败"));
    assert_eq!(app.empty_hint(), "图片加载失败");
    assert_eq!(app.loading_hint(), "图片加载失败");

    std::fs::remove_dir_all(&dir).unwrap();
}

/// 加载提示只说明加载状态，不再出现「正在准备显示」的文案。
#[test]
fn loading_hints_avoid_preparing_text() {        let mut app = PhotoViewer::new();
    app.loading = true;
    assert_eq!(app.loading_hint(), "正在加载…");
    assert_eq!(app.empty_hint(), "正在加载…");

    app.loading = false;
    app.load_failed = true;
    assert_eq!(app.loading_hint(), "图片加载失败");
    assert_eq!(app.empty_hint(), "图片加载失败");

    // 源码里也不该再留有这句文案，防止以后又被画回画布。
    let source = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/viewer.rs"),
    )
    .unwrap();
    // 只查生产代码，测试模块里的断言文本不算。
    let code = source.split("#[cfg(test)]").next().unwrap_or(&source);
    assert!(
        !code.contains("正在准备显示"),
        "画布不应再显示「正在准备显示」"
    );
}

/// 画布实际画出的文字：加载中提示加载，失败时提示「图片加载失败」。
#[test]
fn canvas_paints_load_state_hints() {
    let mut app = PhotoViewer::new();
    // 没有图片：给出引导。
    let texts = canvas_texts(&mut app, 800.0, 600.0);
    assert!(
        texts.iter().any(|text| text.contains("拖放图片到窗口")),
        "未打开图片时应提示拖放引导，实际 {texts:?}"
    );

    // 加载中：提示加载状态。
    app.loading = true;
    let texts = canvas_texts(&mut app, 800.0, 600.0);
    assert!(
        texts.iter().any(|text| text == "正在加载…"),
        "加载中应提示正在加载，实际 {texts:?}"
    );

    // 加载失败：提示失败。
    app.loading = false;
    app.load_failed = true;
    let texts = canvas_texts(&mut app, 800.0, 600.0);
    assert!(
        texts.iter().any(|text| text == "图片加载失败"),
        "加载失败应提示图片加载失败，实际 {texts:?}"
    );
    assert!(
        !texts.iter().any(|text| text.contains("准备显示")),
        "不应出现准备显示文案，实际 {texts:?}"
    );
}

/// 图片已解码、纹理还没生成时：只提示加载状态，不显示准备就绪文案。
#[test]
fn canvas_paints_loading_hint_while_texture_pending() {
    let dir = std::env::temp_dir().join("photo-viewer-canvas-hint-test");
    std::fs::create_dir_all(&dir).unwrap();
    image::RgbaImage::new(4, 4).save(dir.join("a.png")).unwrap();

    let mut app = PhotoViewer::new();
    open_and_wait(&mut app, &dir.join("a.png"));
    // 模拟解码完成：纹理还在后台生成。
    app.source = Some(Arc::new(image::RgbaImage::new(2000, 1500)));
    app.content_size = [2000, 1500];

    let texts = canvas_texts(&mut app, 800.0, 600.0);
    assert!(
        texts.iter().any(|text| text == "正在加载…"),
        "纹理未就绪时应提示正在加载，实际 {texts:?}"
    );
    assert!(
        !texts.iter().any(|text| text.contains("准备显示")),
        "不应出现准备显示文案，实际 {texts:?}"
    );

    std::fs::remove_dir_all(&dir).unwrap();
}

/// 启动即打开图片：打开调用立刻返回，不等目录扫描。
#[test]
fn open_returns_without_waiting_for_directory_scan() {
    let dir = std::env::temp_dir().join("photo-viewer-open-async-test");
    std::fs::create_dir_all(&dir).unwrap();
    image::RgbaImage::new(4, 4).save(dir.join("a.png")).unwrap();

    let mut app = PhotoViewer::new();
    app.open(&dir.join("a.png"));
    // 登记完就返回：列表还没建好，但界面已经有加载反馈。
    assert!(app.gallery.is_empty(), "打开不应阻塞在目录扫描上");
    assert!(app.loading, "打开后应提示正在加载");
    assert!(app.source.is_none(), "打开后不应还留着上一张图片");

    // 后台扫描完成后列表就位。
    wait_for_open(&mut app);
    assert_eq!(app.gallery.len(), 1);
    assert_eq!(app.current_name(), "a.png");

    std::fs::remove_dir_all(&dir).unwrap();
}

/// 首图不必等目录扫描：打开后解码已经在后台进行。
#[test]
fn open_starts_decode_before_directory_scan_finishes() {
    let dir = std::env::temp_dir().join("photo-viewer-open-decode-first-test");
    std::fs::create_dir_all(&dir).unwrap();
    image::RgbaImage::new(4, 4).save(dir.join("a.png")).unwrap();

    let mut app = PhotoViewer::new();
    app.open(&dir.join("a.png"));

    // 只等解码结果，不等目录扫描。
    let deadline = Instant::now() + Duration::from_secs(5);
    while app.loader.cached_count() == 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        app.loader.cached_count(),
        1,
        "打开后应立即开始解码，不必等目录扫描"
    );

    std::fs::remove_dir_all(&dir).unwrap();
}

/// 启动加载期间画面上显示「正在加载」。
#[test]
fn canvas_shows_loading_hint_while_startup_open_pending() {
    let dir = std::env::temp_dir().join("photo-viewer-startup-hint-test");
    std::fs::create_dir_all(&dir).unwrap();
    image::RgbaImage::new(4, 4).save(dir.join("a.png")).unwrap();

    let mut app = PhotoViewer::new();
    // 模拟启动时带上图片参数：窗口先画出来，图片在后台加载。
    app.open(&dir.join("a.png"));
    let texts = canvas_texts(&mut app, 800.0, 600.0);
    assert!(
        texts.iter().any(|text| text == "正在加载…"),
        "启动加载期间画面应显示正在加载，实际 {texts:?}"
    );

    std::fs::remove_dir_all(&dir).unwrap();
}

/// 打开的文件不存在时提示加载失败。
#[test]
fn opening_missing_file_reports_failure() {
    let dir = std::env::temp_dir().join("photo-viewer-open-missing-test");
    std::fs::create_dir_all(&dir).unwrap();

    let mut app = PhotoViewer::new();
    app.open(&dir.join("missing.png"));
    wait_for_open(&mut app);

    assert!(app.load_failed, "文件不存在应标记为加载失败");
    assert_eq!(app.status.as_deref(), Some("图片加载失败"));
    assert!(!app.loading, "失败后不应还在加载中");

    std::fs::remove_dir_all(&dir).unwrap();
}

/// 造一个占位的视频文件：只用于走通模式切换，不参与解码。
fn dummy_video(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, b"not a real video").unwrap();
    path
}

/// 打开视频后进入视频模式：编辑与注释不可用，视频也不进图片列表。
#[test]
fn opening_video_switches_to_video_mode() {
    let dir = std::env::temp_dir().join("photo-viewer-video-mode-test");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dummy_video(&dir, "clip.mp4");

    let mut app = PhotoViewer::new();
    app.open(&path);

    assert!(app.video.has_video(), "打开视频后应进入视频模式");
    assert!(app.gallery.is_empty(), "视频不应进入图片目录列表");
    assert!(!app.edit_available(), "视频模式下编辑与注释应不可用");
    assert!(
        app.status_text().contains("clip.mp4"),
        "状态栏应显示视频名，实际 {}",
        app.status_text()
    );

    std::fs::remove_dir_all(&dir).unwrap();
}

/// 视频播放中不能识别，暂停后才能识别当前画面。
#[test]
fn video_ocr_is_refused_while_playing() {
    let dir = std::env::temp_dir().join("photo-viewer-video-ocr-test");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dummy_video(&dir, "clip.mp4");

    let mut app = PhotoViewer::new();
    app.open(&path);
    app.video.play();

    app.run_ocr();
    assert!(!app.ocr_running, "播放中不应发起识别");
    assert!(app.ocr_boxes.is_empty(), "播放中不应产生识别结果");
    assert!(
        app.status
            .as_deref()
            .is_some_and(|text| text.contains("暂停")),
        "应提示先暂停，实际 {:?}",
        app.status
    );

    std::fs::remove_dir_all(&dir).unwrap();
}

/// 恢复播放会清空本页的识别结果。
#[test]
fn resuming_playback_clears_ocr_results() {
    let dir = std::env::temp_dir().join("photo-viewer-video-resume-test");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dummy_video(&dir, "clip.mp4");

    let mut app = PhotoViewer::new();
    app.open(&path);
    app.ocr_boxes = vec![TextBox {
        quad: [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)],
        text: "文字".to_string(),
        score: 0.9,
    }];
    app.ocr_selected = Some(0);

    app.toggle_video_playback();
    assert!(app.video.is_playing(), "应切换到播放状态");
    assert!(app.ocr_boxes.is_empty(), "恢复播放应清空识别结果");
    assert!(app.ocr_selected.is_none(), "恢复播放应清空选中框");

    std::fs::remove_dir_all(&dir).unwrap();
}

/// 视频页的识别结果不进缓存。
#[test]
fn video_ocr_results_are_not_cached() {
    let dir = std::env::temp_dir().join("photo-viewer-video-cache-test");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dummy_video(&dir, "clip.mp4");

    let mut app = PhotoViewer::new();
    assert!(app.ocr_cache_allowed(), "图片的识别结果可以进缓存");

    app.open(&path);
    assert!(!app.ocr_cache_allowed(), "视频帧的识别结果不应进缓存");

    std::fs::remove_dir_all(&dir).unwrap();
}

/// 跑一帧画布，返回画出的文字及其位置，以及视频画面网格的矩形。
fn canvas_video_layout(
    app: &mut PhotoViewer,
    width: f32,
    height: f32,
) -> (Vec<(String, egui::Pos2)>, Option<egui::Rect>) {
    let ctx = egui::Context::default();
    ctx.set_fonts(egui::FontDefinitions::empty());
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_max(
            egui::Pos2::ZERO,
            egui::pos2(width, height),
        )),
        ..Default::default()
    };
    let output = ctx.run_ui(input, |ui| app.canvas(ui));
    // 视频画面用的纹理句柄，用来认出对应的网格。
    let video_texture = app.video_tex.as_ref().map(|tex| tex.id());
    let mut texts = Vec::new();
    let mut video_rect = None;
    for clipped in &output.shapes {
        match &clipped.shape {
            egui::Shape::Text(text) => {
                texts.push((text.galley.job.text.clone(), text.pos));
            }
            egui::Shape::Mesh(mesh)
                if Some(mesh.texture_id) == video_texture && video_texture.is_some() =>
            {
                let mut min = egui::Pos2::ZERO;
                let mut max = egui::Pos2::ZERO;
                for (index, vertex) in mesh.vertices.iter().enumerate() {
                    if index == 0 {
                        min = vertex.pos;
                        max = vertex.pos;
                    } else {
                        min = min.min(vertex.pos);
                        max = max.max(vertex.pos);
                    }
                }
                video_rect = Some(egui::Rect::from_min_max(min, max));
            }
            _ => {}
        }
    }
    output.drop_without_applying_deltas();
    (texts, video_rect)
}

/// 真实视频：点击识别框弹出识别文字。
#[test]
fn video_ocr_box_is_clickable() {
    let Ok(video) = std::env::var("PHOTO_VIEWER_TEST_VIDEO") else {
        eprintln!("[test] 未设置 PHOTO_VIEWER_TEST_VIDEO，跳过视频识别框点击测试");
        return;
    };
    let path = PathBuf::from(video);

    let mut app = PhotoViewer::new();
    app.open(&path);
    let ctx = egui::Context::default();
    // 等解码线程吐出第一帧。
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        app.poll_video(&ctx);
        if app.video.frame().is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(app.video.frame().is_some(), "视频应解出首帧");

    // 造一个盖住画面中心的识别框：坐标是帧图像的像素。
    let frame_size = [
        app.video.frame().expect("首帧").width() as usize,
        app.video.frame().expect("首帧").height() as usize,
    ];
    let (cx, cy) = (frame_size[0] as f32 * 0.5, frame_size[1] as f32 * 0.5);
    app.ocr_boxes = vec![TextBox {
        quad: [
            (cx - 200.0, cy - 100.0),
            (cx + 200.0, cy - 100.0),
            (cx + 200.0, cy + 100.0),
            (cx - 200.0, cy + 100.0),
        ],
        text: "视频文字".to_string(),
        score: 0.9,
    }];

    // 先跑一帧登记交互区，再在框中心按下与抬起。
    run_canvas_ctx(&mut app, &ctx, 800.0, 600.0, Vec::new());
    let rect = app.image_rect;
    let pos = egui::pos2(rect.center().x, rect.center().y);
    run_canvas_ctx(
        &mut app,
        &ctx,
        800.0,
        600.0,
        vec![pointer_button(pos, true)],
    );
    run_canvas_ctx(
        &mut app,
        &ctx,
        800.0,
        600.0,
        vec![pointer_button(pos, false)],
    );

    assert_eq!(app.ocr_selected, Some(0), "点击识别框应选中它");
    assert!(app.ocr_popup_open, "点击识别框应弹出识别文字窗口");
}

/// 真实视频：暂停画面可以识别，识别框画在画面上，且结果不进缓存。
#[test]
fn video_ocr_runs_on_paused_frame() {
    let Ok(video) = std::env::var("PHOTO_VIEWER_TEST_VIDEO") else {
        eprintln!("[test] 未设置 PHOTO_VIEWER_TEST_VIDEO，跳过视频识别测试");
        return;
    };
    let path = PathBuf::from(video);

    let mut app = PhotoViewer::new();
    app.open(&path);
    let ctx = egui::Context::default();
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        app.poll_video(&ctx);
        if app.video.frame().is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(app.video.frame().is_some(), "视频应解出首帧");

    // 视频默认暂停，可以识别当前画面。
    app.run_ocr();
    assert!(app.ocr_running, "暂停时应发起识别");
    let deadline = Instant::now() + Duration::from_secs(120);
    while Instant::now() < deadline && app.ocr_running {
        app.poll_ocr(&ctx);
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!app.ocr_running, "识别应结束");
    eprintln!("[video] 视频画面识别出 {} 个文本区域", app.ocr_boxes.len());
    // 视频帧的识别结果不进缓存。
    assert!(
        app.ocr_cache.get(&path).is_none(),
        "视频的识别结果不应进缓存"
    );

    // 恢复播放后本页结果永久清空。
    app.toggle_video_playback();
    assert!(app.ocr_boxes.is_empty(), "恢复播放应清空识别结果");
}

/// 真实视频：画面绘制在画布上，播放进度条位于画面下方。
#[test]
fn video_canvas_draws_playback_bar() {
    let Ok(video) = std::env::var("PHOTO_VIEWER_TEST_VIDEO") else {
        eprintln!("[test] 未设置 PHOTO_VIEWER_TEST_VIDEO，跳过视频画面测试");
        return;
    };
    let path = PathBuf::from(video);

    let mut app = PhotoViewer::new();
    app.open(&path);
    let ctx = egui::Context::default();
    // 等解码线程吐出第一帧。
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        app.poll_video(&ctx);
        if app.video.frame().is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(app.video.frame().is_some(), "视频应解出首帧");

    let (texts, video_rect) = canvas_video_layout(&mut app, 800.0, 600.0);
    let video_rect = video_rect.expect("画面上应画出视频内容");
    // 画面比例必须与视频帧一致，否则内容会被拉伸或压扁。
    let frame = app.video.frame().expect("首帧");
    let frame_ratio = frame.width() as f32 / frame.height() as f32;
    let drawn_ratio = video_rect.width() / video_rect.height();
    assert!(
        (frame_ratio - drawn_ratio).abs() < 0.02,
        "画面比例应与视频一致：帧 {frame_ratio:.3}，绘制 {drawn_ratio:.3}"
    );
    // 播放时间显示在进度条上。
    let (_, time_pos) = texts
        .iter()
        .find(|(text, _)| text.contains('/'))
        .expect("画面下方应画出播放进度与时间");
    assert!(
        time_pos.y > video_rect.max.y,
        "播放条应位于视频画面之下：画面底部 {:.1}，时间文字 {:.1}",
        video_rect.max.y,
        time_pos.y
    );
}

/// 颜色调整窗口列出八个颜色分区与三条调整滑块。
#[test]
fn color_window_lists_bands_and_sliders() {
    let ctx = egui::Context::default();
    ctx.set_fonts(egui::FontDefinitions::empty());
    let mut app = PhotoViewer::new();
    app.color_open = true;
    app.source = Some(Arc::new(image::RgbaImage::new(4, 4)));

    let mut texts: Vec<String> = Vec::new();
    for _ in 0..3 {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1000.0, 800.0),
            )),
            ..Default::default()
        };
        let output = ctx.run_pass(input, |ctx| app.color_window(ctx));
        for shape in &output.shapes {
            if let egui::Shape::Text(text) = &shape.shape {
                texts.push(text.galley.job.text.clone());
            }
        }
        output.drop_without_applying_deltas();
    }

    for band in ["Red", "Yellow", "Orange", "Green", "Aqua", "Blue", "Purple", "Magenta"] {
        assert!(
            texts.iter().any(|text| text == band),
            "颜色调整窗口应列出 {band}，实际有 {texts:?}"
        );
    }
    for label in ["色相", "饱和度", "明度"] {
        assert!(
            texts.iter().any(|text| text.contains(label)),
            "颜色调整窗口应提供{label}滑块，实际有 {texts:?}"
        );
    }
    assert!(
        texts.iter().any(|text| text == "重置")
            && texts.iter().any(|text| text == "保存编辑")
            && texts.iter().any(|text| text == "另存为编辑"),
        "窗口底部应有重置、保存编辑与另存为编辑，实际有 {texts:?}"
    );
}

/// 另存为编辑写出同目录副本，原文件保持不变。
#[test]
fn save_color_copy_keeps_source_untouched() {
    let dir = std::env::temp_dir().join("photo-viewer-color-copy-test");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("a.png");
    let mut img = image::RgbaImage::new(4, 4);
    img.put_pixel(0, 0, image::Rgba([255, 0, 0, 255]));
    img.save(&path).unwrap();

    let mut app = PhotoViewer::new();
    open_and_wait(&mut app, &path);
    // 模拟解码完成：塞入一张只有一个红像素的原图。
    let mut source = image::RgbaImage::new(4, 4);
    source.put_pixel(0, 0, image::Rgba([255, 0, 0, 255]));
    app.source = Some(Arc::new(source));
    app.content_size = [4, 4];
    // 提高红色的明度：绿色分量应该被提亮。
    app.edit
        .color
        .set(Band::Red, Adjust { luminance: 60.0, ..Default::default() });
    app.save_color_copy();

    let copy = dir.join("a_edited.png");
    assert!(copy.exists(), "应在同目录生成副本 {}", copy.display());
    let source = image::open(&path).unwrap().to_rgba8();
    assert_eq!(
        source.get_pixel(0, 0).0,
        [255, 0, 0, 255],
        "原图不应被另存为改动"
    );
    let copied = image::open(&copy).unwrap().to_rgba8();
    assert!(
        copied.get_pixel(0, 0).0[1] > 0,
        "副本应包含颜色调整的结果"
    );

    std::fs::remove_dir_all(&dir).unwrap();
}