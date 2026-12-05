//! 相似度查找的界面逻辑测试：输入校验、作废顺延与大库提示。

use super::*;
use super::similar_panel::*;

use crate::embedding_store::EmbeddingRecord;
use std::path::PathBuf;

/// 造几张测试图片，并返回它们的路径。
fn sample_images(dir: &Path, count: usize) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    for index in 0..count {
        let mut img = image::RgbaImage::new(32, 24);
        for (x, y, pixel) in img.enumerate_pixels_mut() {
            let value = ((x as u32 * 5 + y as u32 + index as u32 * 30) % 256) as u8;
            *pixel = image::Rgba([value, (value / 3) as u8, 255 - value, 255]);
        }
        let path = dir.join(format!("similar_{index}.png"));
        img.save(&path).unwrap();
        paths.push(path);
    }
    paths
}

/// 搜索文本为空时要拦住。
#[test]
fn similar_text_search_rejects_empty_input() {
    assert!(validate_similar_text("").is_err(), "空文本应被拦下");
    assert!(validate_similar_text("   \t ").is_err(), "空白文本应被拦下");
}

/// 搜索文本最长 40 个字符，超出要拦住。
#[test]
fn similar_text_search_rejects_too_long_input() {
    let ok = "字".repeat(MAX_TEXT_LEN);
    assert!(validate_similar_text(&ok).is_ok(), "正好 40 个字符应放行");
    let too_long = "字".repeat(MAX_TEXT_LEN + 1);
    let err = validate_similar_text(&too_long).unwrap_err();
    assert!(err.contains("40"), "提示里应写明上限：{err}");
}

/// 文本搜索的入口同样要拦住空文本与超长文本。
#[test]
fn similar_text_request_sets_status_on_invalid_input() {
    let mut app = PhotoViewer::new();
    app.embed_store_dir = std::env::temp_dir().join("photo-viewer-similar-invalid");
    app.similar_text = "  ".to_string();
    app.request_similar_text();
    assert_eq!(app.similar_status.as_deref(), Some("请输入搜索内容"));

    app.similar_text = "字".repeat(MAX_TEXT_LEN + 1);
    app.request_similar_text();
    assert!(
        app.similar_status
            .as_deref()
            .is_some_and(|status| status.contains("40")),
        "超长文本应给出提示：{:?}",
        app.similar_status
    );
    assert!(!app.similar_running, "被拦下的请求不应启动检索");
}

/// 文件被改过的记录要顺延到下一张，并被作废。
#[test]
fn similar_select_valid_defers_changed_files() {
    let dir = std::env::temp_dir().join("photo-viewer-similar-defers");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let paths = sample_images(&dir, 6);

    // 记录入库时的指纹：相似度从高到低是 A、B、C、D、E、F。
    let mut candidates = Vec::new();
    for (index, path) in paths.iter().enumerate() {
        let md5 = crate::embedding_store::file_md5(path).unwrap();
        let size = std::fs::metadata(path).unwrap().len();
        candidates.push(Candidate {
            path: path.clone(),
            similarity: 0.9 - index as f32 * 0.1,
            file_size: size,
            md5,
        });
    }
    // B 与 D 的文件被改过：大小变了，指纹对不上。
    for index in [1usize, 3usize] {
        let mut data = std::fs::read(&paths[index]).unwrap();
        data.extend_from_slice(b"changed");
        std::fs::write(&paths[index], data).unwrap();
    }

    let (hits, invalidated) = select_valid(&mut candidates, 4);
    let names: Vec<String> = hits
        .iter()
        .map(|hit| {
            hit.path
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    assert_eq!(
        names,
        vec![
            "similar_0.png".to_string(),
            "similar_2.png".to_string(),
            "similar_4.png".to_string(),
            "similar_5.png".to_string()
        ],
        "失效的 B、D 应被跳过并顺延补齐"
    );
    assert_eq!(invalidated.len(), 2, "两条失效记录应被作废");
    assert!(invalidated.contains(&paths[1]) && invalidated.contains(&paths[3]));

    std::fs::remove_dir_all(&dir).unwrap();
}

/// 读不出文件的候选只跳过，不作废：临时 IO 故障不该删数据。
#[test]
fn similar_select_valid_keeps_unreadable_records() {
    let dir = std::env::temp_dir().join("photo-viewer-similar-unreadable");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let paths = sample_images(&dir, 2);
    let md5 = crate::embedding_store::file_md5(&paths[0]).unwrap();
    let size = std::fs::metadata(&paths[0]).unwrap().len();
    // 记录指向的文件不存在：读不出来。
    let missing = dir.join("missing.png");
    let candidates = vec![
        Candidate {
            path: missing.clone(),
            similarity: 0.9,
            file_size: size,
            md5,
        },
        Candidate {
            path: paths[0].clone(),
            similarity: 0.8,
            file_size: std::fs::metadata(&paths[0]).unwrap().len(),
            md5: crate::embedding_store::file_md5(&paths[0]).unwrap(),
        },
    ];
    let mut candidates = candidates;
    let (hits, invalidated) = select_valid(&mut candidates, 2);
    assert_eq!(hits.len(), 1, "读不出的文件应被跳过");
    assert!(invalidated.is_empty(), "读不出文件不应作废记录");

    std::fs::remove_dir_all(&dir).unwrap();
}

/// 记录数达到 5000 时要提示搜索会很慢。
#[test]
fn similar_big_db_hint_uses_threshold() {
    assert!(!needs_big_db_hint(BIG_DB_THRESHOLD - 1));
    assert!(needs_big_db_hint(BIG_DB_THRESHOLD));
    assert!(needs_big_db_hint(BIG_DB_THRESHOLD + 1000));
}

/// 造一个带记录的库：第 index 条与查询向量的相似度随 index 递减。
fn seeded_store(dir: &Path, paths: &[PathBuf]) -> PathBuf {
    let store_dir = dir.join("store");
    let mut store =
        crate::embedding_store::EmbeddingStore::open(store_dir.clone(), 1000).unwrap();
    for (index, path) in paths.iter().enumerate() {
        let mut vector = vec![0.0f32; crate::embedding::EMBED_DIM];
        // 与查询向量 e0 的点积 = 1/sqrt(1+index²)，index 越大越不像。
        vector[0] = 1.0;
        vector[1] = index as f32;
        crate::embedding::l2_normalize(&mut vector);
        store
            .insert(EmbeddingRecord {
                path: path.clone(),
                file_size: std::fs::metadata(path).unwrap().len(),
                width: 32,
                height: 24,
                md5: crate::embedding_store::file_md5(path).unwrap(),
                created_ms: crate::embedding_store::now_ms(),
                vector,
            })
            .unwrap();
    }
    store_dir
}

/// 查询向量：与 seeded_store 里的记录配套的单位向量。
fn seeded_query() -> Vec<f32> {
    let mut query = vec![0.0f32; crate::embedding::EMBED_DIM];
    query[0] = 1.0;
    query
}

/// 跑一次分阶段检索，返回消息序列与收尾结果。
fn staged_messages(dir: &Path, top_k: usize) -> (Vec<String>, SearchOutcome) {
    let mut log = Vec::new();
    let outcome = run_search_staged(
        SearchJob {
            dir: dir.to_path_buf(),
            query: seeded_query(),
            top_k,
            exclude: None,
            cancel: std::sync::Arc::new(AtomicBool::new(false)),
        },
        &mut |msg| match msg {
            SearchMsg::Stage(stage) => log.push(format!("stage:{stage:?}")),
            SearchMsg::Hit(hit) => log.push(format!("hit:{}", hit.name)),
            SearchMsg::Done(_) => log.push("done".to_string()),
        },
    );
    (log, outcome)
}

/// 分阶段检索：先加载、再算相似度、最后逐张校验并逐条回传。
#[test]
fn similar_staged_search_emits_stages_then_hits_one_by_one() {
    let dir = std::env::temp_dir().join("photo-viewer-similar-staged");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let paths = sample_images(&dir, 4);
    let store_dir = seeded_store(&dir, &paths);

    let (log, outcome) = staged_messages(&store_dir, 3);
    assert_eq!(
        &log[..3],
        ["stage:Loading", "stage:Ranking", "stage:Verifying"],
        "阶段顺序应是加载 → 相似度 → 校验：{log:?}"
    );
    assert_eq!(
        &log[3..],
        ["hit:similar_0.png", "hit:similar_1.png", "hit:similar_2.png"],
        "校验阶段应按相似度顺序逐条回传：{log:?}"
    );
    assert_eq!(outcome.scanned, 4, "应读过全部记录");
    assert!(outcome.error.is_none() && !outcome.cancelled);
    assert!(outcome.hits.is_empty(), "流式检索的命中走消息回传");
    assert!(outcome.invalidated.is_empty(), "文件没变时不应作废记录");

    std::fs::remove_dir_all(&dir).unwrap();
}

/// 逐张校验：被改过的文件不出现在结果里，顺延到下一张并被作废。
#[test]
fn similar_staged_search_defers_changed_files() {
    let dir = std::env::temp_dir().join("photo-viewer-similar-staged-changed");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let paths = sample_images(&dir, 4);
    let store_dir = seeded_store(&dir, &paths);
    // 改掉排名第二的那张：大小与 MD5 都对不上。
    let mut data = std::fs::read(&paths[1]).unwrap();
    data.extend_from_slice(b"changed");
    std::fs::write(&paths[1], data).unwrap();

    let (log, outcome) = staged_messages(&store_dir, 3);
    assert_eq!(
        &log[3..],
        ["hit:similar_0.png", "hit:similar_2.png", "hit:similar_3.png"],
        "失效的记录应被跳过并顺延补齐：{log:?}"
    );
    assert_eq!(outcome.invalidated, vec![paths[1].clone()]);

    std::fs::remove_dir_all(&dir).unwrap();
}

/// 界面逐条上屏：每收到一条命中就多一行，收到结束消息才收尾。
#[test]
fn similar_poll_appends_hits_incrementally() {
    let dir = std::env::temp_dir().join("photo-viewer-similar-poll-stream");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut app = PhotoViewer::new();
    app.embed_store_dir = dir.join("store");
    app.toggle_similar_window();
    let (tx, rx) = std::sync::mpsc::channel();
    app.similar_rx = Some(rx);
    app.similar_running = true;
    let ctx = egui::Context::default();
    ctx.set_fonts(egui::FontDefinitions::empty());

    tx.send((app.similar_token, SearchMsg::Stage(SearchStage::Ranking)))
        .unwrap();
    app.poll_similar(&ctx);
    assert_eq!(app.similar_stage, Some(SearchStage::Ranking));
    assert!(app.similar_results.is_empty(), "相似度阶段还没有结果");

    for index in 0..2 {
        tx.send((
            app.similar_token,
            SearchMsg::Hit(SimilarHit {
                path: dir.join(format!("hit_{index}.png")),
                name: format!("hit_{index}.png"),
                similarity: 0.9 - index as f32 * 0.1,
                thumb: None,
            }),
        ))
        .unwrap();
        app.poll_similar(&ctx);
        assert_eq!(
            app.similar_results.len(),
            index + 1,
            "每校验完一张就应立即上屏"
        );
    }
    assert!(app.similar_running, "没收到结束消息前仍在检索");

    tx.send((
        app.similar_token,
        SearchMsg::Done(SearchOutcome {
            hits: Vec::new(),
            invalidated: Vec::new(),
            scanned: 2,
            elapsed_ms: 1,
            cancelled: false,
            error: None,
        }),
    ))
    .unwrap();
    app.poll_similar(&ctx);
    assert!(!app.similar_running, "收到结束消息应结束检索");
    assert_eq!(app.similar_stage, None);
    assert_eq!(app.similar_results.len(), 2, "收尾不应清掉已上屏的结果");
    drop(tx);

    std::fs::remove_dir_all(&dir).unwrap();
}

/// 库里没有图片数据：打开窗口要提示，两个搜索入口都要拦下。
#[test]
fn similar_empty_db_hints_and_blocks_search() {
    let dir = std::env::temp_dir().join("photo-viewer-similar-empty-db");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut app = PhotoViewer::new();
    app.embed_store_dir = dir.join("store");
    app.toggle_similar_window();
    assert!(!app.similar_has_data(), "空库应判为没有数据");

    let texts = similar_texts(&mut app);
    assert!(
        texts.iter().any(|text| text.contains(NO_DATA_HINT)),
        "空库应提示没有图片数据：{texts:?}"
    );

    app.similar_text = "一只猫".to_string();
    app.request_similar_text();
    assert_eq!(app.similar_status.as_deref(), Some(NO_DATA_HINT));
    assert!(app.similar_pending.is_none(), "空库不应提交文本检索");
    assert!(!app.similar_running, "空库不应启动检索");

    app.request_similar_image();
    assert_eq!(app.similar_status.as_deref(), Some(NO_DATA_HINT));
    assert!(app.similar_pending.is_none(), "空库不应提交图片检索");
    assert!(!app.similar_running, "空库不应启动检索");

    std::fs::remove_dir_all(&dir).unwrap();
}

/// 库里有数据时不显示空库提示，检索可以提交。
#[test]
fn similar_non_empty_db_has_no_empty_hint() {
    let dir = std::env::temp_dir().join("photo-viewer-similar-nonempty-db");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let paths = sample_images(&dir, 2);
    let store_dir = seeded_store(&dir, &paths);

    let mut app = PhotoViewer::new();
    app.embed_store_dir = store_dir;
    app.toggle_similar_window();
    assert!(app.similar_has_data(), "有记录时应判为有数据");

    let texts = similar_texts(&mut app);
    assert!(
        !texts.iter().any(|text| text.contains(NO_DATA_HINT)),
        "有数据时不应显示空库提示：{texts:?}"
    );

    app.similar_text = "一只猫".to_string();
    app.request_similar_text();
    assert!(
        app.similar_status.as_deref() != Some(NO_DATA_HINT),
        "有数据时不应被空库拦截：{:?}",
        app.similar_status
    );

    std::fs::remove_dir_all(&dir).unwrap();
}

/// 相机 RAW 也要能出缩略图：样张不在时跳过。
#[test]
fn similar_load_thumb_handles_raw_sample() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tools")
        .join("Sony - ILCE-7CM2 - 14bit (4_3).ARW");
    if !path.exists() {
        eprintln!("跳过：样张不存在 {}", path.display());
        return;
    }
    let thumb = load_thumb(&path).expect("RAW 应能解出缩略图");
    assert!(
        thumb.width <= THUMB_SIZE as usize && thumb.height <= THUMB_SIZE as usize,
        "缩略图不应超过上限：{}x{}",
        thumb.width,
        thumb.height
    );
    assert_eq!(
        thumb.pixels.len(),
        thumb.width * thumb.height * 4,
        "缩略图应是 RGBA8"
    );
}

/// 搜索栏里提示加载，搜索栏下提示搜索中，校验阶段两者都不显示。
#[test]
fn similar_panel_shows_phase_hints() {
    let dir = std::env::temp_dir().join("photo-viewer-similar-phase-hint");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut app = PhotoViewer::new();
    app.embed_store_dir = dir.join("store");
    app.toggle_similar_window();

    app.similar_stage = Some(SearchStage::Loading);
    let texts = similar_texts(&mut app);
    assert!(
        texts.iter().any(|text| text.contains("加载中")),
        "加载阶段应在搜索栏里提示加载中：{texts:?}"
    );
    assert!(
        !texts.iter().any(|text| text.contains("搜索中")),
        "加载阶段不应显示搜索中：{texts:?}"
    );

    app.similar_stage = Some(SearchStage::Ranking);
    let texts = similar_texts(&mut app);
    assert!(
        texts.iter().any(|text| text.contains("搜索中")),
        "相似度阶段应在搜索栏下提示搜索中：{texts:?}"
    );

    app.similar_stage = Some(SearchStage::Verifying);
    let texts = similar_texts(&mut app);
    assert!(
        !texts.iter().any(|text| text.contains("搜索中") || text.contains("加载中")),
        "校验阶段只逐条上屏结果：{texts:?}"
    );

    std::fs::remove_dir_all(&dir).unwrap();
}

/// 视频状态下不能做图片搜索。
#[test]
fn similar_image_search_disabled_for_video() {
    assert!(
        !similar_image_allowed(true, true),
        "视频打开时图片搜索应不可用"
    );
    assert!(
        similar_image_allowed(false, true),
        "图片打开时图片搜索应可用"
    );
    assert!(
        !similar_image_allowed(false, false),
        "没有打开图片时图片搜索应不可用"
    );
}

/// 打开查找窗口后换图：窗口与结果都要留着。
#[test]
fn similar_window_survives_image_switch() {
    let dir = std::env::temp_dir().join("photo-viewer-similar-switch");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let paths = sample_images(&dir, 2);

    let mut app = PhotoViewer::new();
    app.embed_store_dir = dir.join("store");
    app.toggle_similar_window();
    assert!(app.similar_open, "查找窗口应已打开");
    // 造一条结果：换图后它还在。
    app.similar_results.push(SimilarRow {
        path: paths[0].clone(),
        name: "similar_0.png".to_string(),
        similarity: 0.5,
        texture: None,
    });

    app.open(&paths[1]);
    app.pump_open();
    assert!(app.similar_open, "换图不应关闭查找窗口");
    assert_eq!(
        app.similar_results.len(),
        1,
        "换图不应清空查找结果"
    );

    // 主动关闭才清理。
    app.similar_close();
    assert!(!app.similar_open);
    assert!(app.similar_results.is_empty(), "关闭窗口应清空结果");

    std::fs::remove_dir_all(&dir).unwrap();
}

/// 跑几帧查找窗口，返回最后画出的文字。
///
/// 窗口首帧有淡入动画（整帧透明），要多跑几帧才拿得到内容。
fn similar_texts(app: &mut PhotoViewer) -> Vec<String> {
    let ctx = egui::Context::default();
    ctx.set_fonts(egui::FontDefinitions::empty());
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1100.0, 760.0),
        )),
        ..Default::default()
    };
    let mut texts = Vec::new();
    for _ in 0..3 {
        let output = ctx.run_ui(input.clone(), |ui| app.similar_panel(ui.ctx()));
        texts = output
            .shapes
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                egui::Shape::Text(text) => Some(text.galley.job.text.clone()),
                _ => None,
            })
            .collect();
        output.drop_without_applying_deltas();
    }
    texts
}

/// 点击结果行要立刻打开对应图片。
#[test]
fn similar_result_row_click_opens_image() {
    let dir = std::env::temp_dir().join("photo-viewer-similar-click");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let paths = sample_images(&dir, 1);
    let mut app = PhotoViewer::new();
    app.embed_store_dir = dir.join("store");
    app.toggle_similar_window();
    app.similar_results.push(SimilarRow {
        path: paths[0].clone(),
        name: "similar_0.png".to_string(),
        similarity: 0.5,
        texture: None,
    });

    let ctx = egui::Context::default();
    ctx.set_fonts(egui::FontDefinitions::empty());
    let base = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1100.0, 760.0),
        )),
        ..Default::default()
    };
    // 先跑几帧让窗口淡入，并找到图片名画出来的位置。
    let mut pos = None;
    for _ in 0..3 {
        let output = ctx.run_ui(base.clone(), |ui| app.similar_panel(ui.ctx()));
        if pos.is_none() {
            pos = output.shapes.iter().find_map(|clipped| match &clipped.shape {
                egui::Shape::Text(text) if text.galley.job.text.contains("similar_0.png") => {
                    // galley 的坐标相对自身原点，要加上绘制位置才是屏幕坐标。
                    Some(text.pos + text.galley.rect.center().to_vec2())
                }
                _ => None,
            });
        }
        output.drop_without_applying_deltas();
    }
    let pos = pos.expect("结果行应画出图片名");
    // 先把指针移到图片名上，再点一下：整行可点，应该打开这张图片。
    let mut moved = base.clone();
    moved.events.push(egui::Event::PointerMoved(pos));
    let output = ctx.run_ui(moved, |ui| app.similar_panel(ui.ctx()));
    output.drop_without_applying_deltas();
    let mut input = base.clone();
    input.events.push(egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: egui::Modifiers::default(),
    });
    let output = ctx.run_ui(input, |ui| app.similar_panel(ui.ctx()));
    output.drop_without_applying_deltas();
    // 松开鼠标：egui 在抬起时才判定点击。
    let mut release = base.clone();
    release.events.push(egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: egui::Modifiers::default(),
    });
    let output = ctx.run_ui(release, |ui| app.similar_panel(ui.ctx()));
    output.drop_without_applying_deltas();
    assert_eq!(
        app.pending_open.as_deref(),
        Some(paths[0].as_path()),
        "点击结果行应打开对应图片"
    );

    std::fs::remove_dir_all(&dir).unwrap();
}

/// 查找窗口要能画出搜索栏：文本框与两个搜索按钮。
#[test]
fn similar_window_renders_search_bar() {
    let dir = std::env::temp_dir().join("photo-viewer-similar-render");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut app = PhotoViewer::new();
    app.embed_store_dir = dir.join("store");
    app.toggle_similar_window();
    let texts = similar_texts(&mut app);
    assert!(
        texts.iter().any(|text| text.contains("搜索")),
        "应画出搜索按钮：{texts:?}"
    );
    assert!(
        texts.iter().any(|text| text.contains("图片搜索")),
        "应画出图片搜索按钮：{texts:?}"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

/// 结果行要画出图片名、路径与相似度。
#[test]
fn similar_window_renders_result_rows() {
    let dir = std::env::temp_dir().join("photo-viewer-similar-render-rows");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut app = PhotoViewer::new();
    app.embed_store_dir = dir.join("store");
    app.toggle_similar_window();
    app.similar_results.push(SimilarRow {
        path: PathBuf::from("F:/图片/示例.png"),
        name: "示例.png".to_string(),
        similarity: 0.8765,
        texture: None,
    });
    let texts = similar_texts(&mut app);
    assert!(
        texts.iter().any(|text| text.contains("示例.png")),
        "应画出图片名与路径：{texts:?}"
    );
    assert!(
        texts.iter().any(|text| text.contains("0.8765")),
        "应画出相似度：{texts:?}"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}
