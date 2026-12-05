//! 集成测试：用项目内的真实 SigLIP2 模型跑通「打开图片 → 算向量 → 入库」全流程。
//!
//! 需要 `models/siglip2-large-patch16-384/` 目录下存在 vision_fp16.onnx 等模型文件。
//! 模型缺失时该测试自动跳过，避免在没有模型的机器上失败。

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::embedding::EMBED_DIM;
use crate::embedding_store::{self, EmbeddingRecord};
use crate::embedding_worker::{self, EmbeddingWorker};

use super::*;

/// 造几张测试图片：不同颜色，便于看出向量确实不同。
fn sample_images(dir: &Path, count: usize) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    for index in 0..count {
        let mut img = image::RgbaImage::new(96, 64);
        for (x, y, pixel) in img.enumerate_pixels_mut() {
            let value = ((x as u32 * 3 + y as u32 + index as u32 * 40) % 256) as u8;
            *pixel = image::Rgba([value, (value / 2) as u8, 255 - value, 255]);
        }
        let path = dir.join(format!("sample_{index}.png"));
        img.save(&path).unwrap();
        paths.push(path);
    }
    paths
}

/// 等后台线程回传指定令牌的图片结果。
fn wait_for_image(
    worker: &EmbeddingWorker,
    token: u64,
) -> Option<Result<EmbeddingRecord, String>> {
    let deadline = Instant::now() + Duration::from_secs(180);
    while Instant::now() < deadline {
        match worker.msgs.recv_timeout(Duration::from_millis(200)) {
            Ok(embedding_worker::Msg::ImageDone { token: got, result }) if got == token => {
                return Some(result);
            }
            Ok(embedding_worker::Msg::LoadFailed { error, .. }) => {
                panic!("模型应可加载：{error}")
            }
            Ok(_) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return None,
        }
    }
    None
}

/// 单张计算：向量入库后能按路径读回，字段齐全。
#[test]
fn embedding_single_stores_record_with_real_model() {
    let files = crate::model_paths::ModelPaths::defaults().embed();
    if !files.vision_gpu.exists() {
        eprintln!("跳过：未找到视觉塔模型 {}", files.vision_gpu.display());
        return;
    }
    let dir = std::env::temp_dir().join("photo-viewer-embed-e2e-single");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let paths = sample_images(&dir, 1);

    let mut store = embedding_store::EmbeddingStore::open(dir.join("store"), 100).unwrap();
    let worker = EmbeddingWorker::spawn();
    worker.embed_image(1, paths[0].clone(), true, true, files);
    let record = wait_for_image(&worker, 1)
        .expect("单张计算应有结果")
        .expect("单张计算应成功");
    assert_eq!(record.vector.len(), EMBED_DIM, "向量维度应为 {EMBED_DIM}");
    assert_eq!((record.width, record.height), (96, 64), "图片尺寸应正确");
    assert_eq!(
        record.file_size,
        std::fs::metadata(&paths[0]).unwrap().len(),
        "文件大小应正确"
    );
    assert!(
        embedding_store::record_matches_file(&record),
        "刚落库的记录应与磁盘文件一致"
    );
    store.insert(record).unwrap();
    assert_eq!(store.len(), 1);
    let loaded = store.find_by_path(&paths[0]).unwrap();
    assert_eq!(loaded.vector.len(), EMBED_DIM);
    let norm: f32 = loaded.vector.iter().map(|v| v * v).sum::<f32>().sqrt();
    assert!((norm - 1.0).abs() < 1e-3, "向量应已归一化：{norm}");

    std::fs::remove_dir_all(&dir).unwrap();
}

/// 批量计算：多张图片逐张入库，容量不够时按最早优先淘汰。
#[test]
fn embedding_batch_stores_records_with_real_model() {
    let files = crate::model_paths::ModelPaths::defaults().embed();
    if !files.vision_gpu.exists() {
        eprintln!("跳过：未找到视觉塔模型 {}", files.vision_gpu.display());
        return;
    }
    let dir = std::env::temp_dir().join("photo-viewer-embed-e2e-batch");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let paths = sample_images(&dir, 3);

    let mut store = embedding_store::EmbeddingStore::open(dir.join("store"), 100).unwrap();
    let worker = EmbeddingWorker::spawn();
    worker.embed_folder(7, paths.clone(), true, true, files);

    let mut count = 0usize;
    let mut finished = false;
    let deadline = Instant::now() + Duration::from_secs(180);
    while Instant::now() < deadline && !finished {
        match worker.msgs.recv_timeout(Duration::from_millis(200)) {
            Ok(embedding_worker::Msg::ImageDone { token, result }) if token == 7 => {
                store.insert(result.expect("批量计算应成功")).unwrap();
                count += 1;
            }
            Ok(embedding_worker::Msg::FolderDone {
                token,
                count: done,
                error,
            }) if token == 7 => {
                assert!(error.is_none(), "批量计算不应报错：{error:?}");
                assert_eq!(done, 3, "三张图都应算完");
                finished = true;
            }
            Ok(embedding_worker::Msg::LoadFailed { error, .. }) => {
                panic!("模型应可加载：{error}")
            }
            Ok(_) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    assert!(finished, "批量计算应结束");
    assert_eq!(count, 3);
    assert_eq!(store.len(), 3);

    // 流式遍历能拿全三条记录。
    let mut seen = 0;
    store
        .for_each_record(|_| {
            seen += 1;
            true
        })
        .unwrap();
    assert_eq!(seen, 3, "流式遍历应看到全部记录");

    // 容量缩到 1：最早的记录被淘汰。
    store.set_cap(1).unwrap();
    assert_eq!(store.len(), 1, "缩容量后应只剩一条");
    assert!(!store.contains_path(&paths[0]), "最早的记录应被淘汰");
    assert!(store.contains_path(&paths[2]), "最新的记录应保留");

    std::fs::remove_dir_all(&dir).unwrap();
}

/// 相机 RAW 也能算向量：真实模型 + 仓库里的索尼样张；样张或模型缺失时跳过。
#[test]
fn embedding_raw_sample_produces_vector() {
    let files = crate::model_paths::ModelPaths::defaults().embed();
    if !files.vision_gpu.exists() {
        eprintln!("跳过：未找到视觉塔模型 {}", files.vision_gpu.display());
        return;
    }
    let sample = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tools")
        .join("Sony - ILCE-7CM2 - 14bit (4_3).ARW");
    if !sample.exists() {
        eprintln!("跳过：样张不存在 {}", sample.display());
        return;
    }

    let worker = EmbeddingWorker::spawn();
    worker.embed_image(9, sample.clone(), true, true, files);
    let record = wait_for_image(&worker, 9)
        .expect("RAW 计算应有结果")
        .expect("RAW 计算应成功");
    assert_eq!(record.vector.len(), EMBED_DIM, "向量维度应为 {EMBED_DIM}");
    assert!(
        record.width >= 6000 && record.height >= 4000,
        "尺寸应取自显影结果：{}x{}",
        record.width,
        record.height
    );
    let norm: f32 = record.vector.iter().map(|v| v * v).sum::<f32>().sqrt();
    assert!((norm - 1.0).abs() < 1e-3, "向量应已归一化：{norm}");
    assert!(
        embedding_store::record_matches_file(&record),
        "RAW 记录应与磁盘文件一致"
    );
}

/// 文本向量：维度正确且已归一化。
#[test]
fn embedding_text_produces_normalized_vector() {
    let files = crate::model_paths::ModelPaths::defaults().embed();
    if !files.text_gpu.exists() {
        eprintln!("跳过：未找到文本塔模型 {}", files.text_gpu.display());
        return;
    }
    let worker = EmbeddingWorker::spawn();
    worker.embed_text(3, "一只猫坐在沙发上".to_string(), true, true, files);
    let deadline = Instant::now() + Duration::from_secs(180);
    let mut vector = None;
    while Instant::now() < deadline && vector.is_none() {
        match worker.msgs.recv_timeout(Duration::from_millis(200)) {
            Ok(embedding_worker::Msg::TextDone { token, result }) if token == 3 => {
                vector = Some(result.expect("文本计算应成功"));
            }
            Ok(embedding_worker::Msg::LoadFailed { error, .. }) => {
                panic!("模型应可加载：{error}")
            }
            Ok(_) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    let vector = vector.expect("文本计算应有结果");
    assert_eq!(vector.len(), EMBED_DIM);
    let norm: f32 = vector.iter().map(|v| v * v).sum::<f32>().sqrt();
    assert!((norm - 1.0).abs() < 1e-3, "文本向量应已归一化：{norm}");
}

/// 应用里跑一遍：单张计算与自动计算都会把记录写进库里。
#[test]
fn viewer_embedding_flow_stores_records() {
    let files = crate::model_paths::ModelPaths::defaults().embed();
    if !files.vision_gpu.exists() {
        eprintln!("跳过：未找到视觉塔模型 {}", files.vision_gpu.display());
        return;
    }
    let dir = std::env::temp_dir().join("photo-viewer-embed-e2e-viewer");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let paths = sample_images(&dir, 2);

    let mut app = PhotoViewer::new();
    app.embed_store_dir = dir.join("store");
    app.embed_gpu = Some(true);
    app.current_path = Some(paths[0].clone());

    // 单张计算：走一遍权限预检与后台计算。
    app.request_embed_single();
    assert!(app.embed_running, "单张计算应已启动");
    wait_embed_idle(&mut app);
    let store = app.embed_store.as_ref().expect("记录库应已打开");
    assert_eq!(store.len(), 1, "单张计算后库里应有一条记录");
    assert!(store.contains_path(&paths[0]), "记录应对应当前图片");
    let record = store.find_by_path(&paths[0]).unwrap();
    assert_eq!(record.vector.len(), EMBED_DIM);

    // 自动计算：库里没有记录就排队算，算完入库。
    app.settings.auto_embed = true;
    app.embed_auto_request(&paths[1]);
    wait_embed_idle(&mut app);
    let store = app.embed_store.as_ref().expect("记录库应已打开");
    assert_eq!(store.len(), 2, "自动计算后库里应有两条记录");
    assert!(store.contains_path(&paths[1]), "自动计算应覆盖新图片");

    // 再打开同一张：库里已有记录就不重复计算。
    let before = store.len();
    app.embed_auto_request(&paths[1]);
    assert_eq!(app.embed_store.as_ref().unwrap().len(), before);

    std::fs::remove_dir_all(&dir).unwrap();
}

/// 等应用里的向量计算结束。
fn wait_embed_idle(app: &mut PhotoViewer) {
    let ctx = egui::Context::default();
    let deadline = Instant::now() + Duration::from_secs(180);
    while app.embed_running && Instant::now() < deadline {
        app.poll_embed(&ctx);
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!app.embed_running, "向量计算应在超时前结束");
}

/// 文字搜索入口：提交文本后能拿到归一化向量。
#[test]
fn viewer_text_query_returns_normalized_vector() {
    let files = crate::model_paths::ModelPaths::defaults().embed();
    if !files.text_gpu.exists() {
        eprintln!("跳过：未找到文本塔模型 {}", files.text_gpu.display());
        return;
    }
    let mut app = PhotoViewer::new();
    app.embed_gpu = Some(true);
    app.embed_text_query("一辆红色的汽车".to_string());

    let ctx = egui::Context::default();
    let deadline = Instant::now() + Duration::from_secs(180);
    while app.embed_text_result().is_none() && Instant::now() < deadline {
        app.poll_embed(&ctx);
        std::thread::sleep(Duration::from_millis(20));
    }
    let vector = app.embed_text_result().expect("文本向量应算完");
    assert_eq!(vector.len(), EMBED_DIM);
    let norm: f32 = vector.iter().map(|v| v * v).sum::<f32>().sqrt();
    assert!((norm - 1.0).abs() < 1e-3, "文本向量应已归一化：{norm}");
}
