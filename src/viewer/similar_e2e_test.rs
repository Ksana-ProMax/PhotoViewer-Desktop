//! 集成测试：用真实模型与真实数据集比对 Python 参考的 top-5 结果。
//!
//! 需要模型目录与数据集目录都存在，缺一个就跳过。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use crate::embedding_store::{self, EmbeddingRecord};
use crate::embedding_worker::{self, EmbeddingWorker};

use super::similar_panel::{SearchJob, run_search};

/// 近并列的判定阈值：相邻相似度差小于它就算并列。
const NEAR_TIE: f32 = 1e-3;

/// Python 参考结果文件。
fn reference_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tools")
        .join("siglip2_python")
        .join("reference_outputs.json")
}

/// 参考结果里的关键数据。
struct Reference {
    /// 数据集目录。
    dir: PathBuf,
    /// 图片文件名（按参考里的顺序）。
    images: Vec<String>,
    /// 每张图片的 top5 文件名（已排除自身）。
    image_top5: Vec<Vec<String>>,
    /// 图片两两之间的余弦相似度矩阵。
    matrix: Vec<Vec<f32>>,
    /// 文本列表。
    texts: Vec<String>,
    /// 每条文本的 top5（文件名与相似度）。
    text_top5: Vec<Vec<(String, f32)>>,
}

/// 读取 Python 参考结果。
fn load_reference() -> Option<Reference> {
    let raw = std::fs::read_to_string(reference_path()).ok()?;
    let json: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let dir = PathBuf::from(json["dataset"]["image_dir"].as_str()?);
    let images: Vec<String> = json["images"]
        .as_array()?
        .iter()
        .map(|item| item["filename"].as_str().unwrap_or_default().to_string())
        .collect();
    let image_top5: Vec<Vec<String>> = json["images"]
        .as_array()?
        .iter()
        .map(|item| {
            item["top5_similar_images"]
                .as_array()
                .map(|list| {
                    list.iter()
                        .map(|entry| entry["filename"].as_str().unwrap_or_default().to_string())
                        .collect()
                })
                .unwrap_or_default()
        })
        .collect();
    let matrix: Vec<Vec<f32>> = json["image_image_similarity_matrix"]
        .as_array()?
        .iter()
        .map(|row| {
            row.as_array()
                .map(|list| {
                    list.iter()
                        .map(|value| value.as_f64().unwrap_or_default() as f32)
                        .collect()
                })
                .unwrap_or_default()
        })
        .collect();
    let texts: Vec<String> = json["texts"]
        .as_array()?
        .iter()
        .map(|item| item["text"].as_str().unwrap_or_default().to_string())
        .collect();
    let text_top5: Vec<Vec<(String, f32)>> = json["texts"]
        .as_array()?
        .iter()
        .map(|item| {
            item["top5_images"]
                .as_array()
                .map(|list| {
                    list.iter()
                        .map(|entry| {
                            (
                                entry["filename"].as_str().unwrap_or_default().to_string(),
                                entry["similarity"].as_f64().unwrap_or_default() as f32,
                            )
                        })
                        .collect()
                })
                .unwrap_or_default()
        })
        .collect();
    Some(Reference {
        dir,
        images,
        image_top5,
        matrix,
        texts,
        text_top5,
    })
}

/// 等后台线程回传指定令牌的图片结果。
fn wait_for_image(
    worker: &EmbeddingWorker,
    token: u64,
) -> Option<Result<EmbeddingRecord, String>> {
    let deadline = Instant::now() + Duration::from_secs(300);
    while Instant::now() < deadline {
        match worker.msgs.recv_timeout(Duration::from_millis(200)) {
            Ok(embedding_worker::Msg::ImageDone { token: got, result }) if got == token => {
                return Some(result);
            }
            Ok(embedding_worker::Msg::LoadFailed { error, .. }) => panic!("模型应可加载：{error}"),
            Ok(_) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return None,
        }
    }
    None
}

/// 等后台线程回传指定令牌的文本向量。
fn wait_for_text(worker: &EmbeddingWorker, token: u64) -> Option<Vec<f32>> {
    let deadline = Instant::now() + Duration::from_secs(300);
    while Instant::now() < deadline {
        match worker.msgs.recv_timeout(Duration::from_millis(200)) {
            Ok(embedding_worker::Msg::TextDone { token: got, result }) if got == token => {
                return Some(result.expect("文本向量应算完"));
            }
            Ok(embedding_worker::Msg::LoadFailed { error, .. }) => panic!("模型应可加载：{error}"),
            Ok(_) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return None,
        }
    }
    None
}

/// 把一组图片算成向量并入库，返回每张图片的向量。
fn embed_images(
    worker: &EmbeddingWorker,
    paths: &[PathBuf],
    store: &mut embedding_store::EmbeddingStore,
    token: u64,
    prefer_gpu: bool,
    files: &crate::model_paths::EmbedFiles,
) -> Vec<Vec<f32>> {
    let mut vectors = Vec::new();
    for path in paths {
        worker.embed_image(token, path.clone(), prefer_gpu, true, files.clone());
        let record = wait_for_image(worker, token)
            .expect("图片向量应有结果")
            .expect("图片向量应算完");
        vectors.push(record.vector.clone());
        store.insert(record).unwrap();
    }
    vectors
}

/// 检索一次，返回结果的文件名与相似度。
fn search_hits(
    store_dir: &Path,
    query: &[f32],
    top_k: usize,
    exclude: Option<PathBuf>,
) -> (Vec<(String, f32)>, Vec<PathBuf>, usize, u64) {
    let outcome = run_search(SearchJob {
        dir: store_dir.to_path_buf(),
        query: query.to_vec(),
        top_k,
        exclude,
        cancel: Arc::new(AtomicBool::new(false)),
    });
    let names = outcome
        .hits
        .iter()
        .map(|hit| (hit.name.clone(), hit.similarity))
        .collect();
    (names, outcome.invalidated, outcome.scanned, outcome.elapsed_ms)
}

/// 逐条比对 top-5：集合必须一致，名次差异只允许出现在近并列处。
fn compare_top5(got: &[(String, f32)], expected: &[(String, f32)], label: &str) {
    let got_names: Vec<&str> = got.iter().map(|(name, _)| name.as_str()).collect();
    let expected_names: Vec<&str> = expected.iter().map(|(name, _)| name.as_str()).collect();
    let mut got_set = got_names.clone();
    let mut expected_set = expected_names.clone();
    got_set.sort_unstable();
    expected_set.sort_unstable();
    assert_eq!(
        got_set, expected_set,
        "{label} 的 top5 集合应与参考一致，得到 {got_names:?}"
    );
    let mut index = 0;
    while index < got_names.len() {
        if got_names[index] == expected_names[index] {
            index += 1;
            continue;
        }
        // 名次不同：只允许相邻两位互换，且相似度差要小于近并列阈值。
        assert!(
            index + 1 < got_names.len(),
            "{label} 的名次差异不是相邻互换：{got_names:?}"
        );
        assert_eq!(
            got_names[index + 1], expected_names[index],
            "{label} 的名次差异不是相邻互换：{got_names:?}"
        );
        let gap = (got[index].1 - got[index + 1].1).abs();
        let reference_gap = (expected[index].1 - expected[index + 1].1).abs();
        eprintln!(
            "[e2e] {label} 第 {index}/{index_plus} 位互换：{} ↔ {}，本机相似度差 {gap:.6}，参考差 {reference_gap:.6}",
            got_names[index],
            got_names[index + 1],
            index_plus = index + 1
        );
        assert!(
            gap < NEAR_TIE,
            "{label} 的名次差异不在近并列处：相似度差 {gap}"
        );
        index += 2;
    }
}

/// 真实数据比对：文本检索与图片检索的 top-5 要与 Python 参考一致。
#[test]
fn similar_search_matches_python_reference() {
    let files = crate::model_paths::ModelPaths::defaults().embed();
    if !files.vision_gpu.exists() {
        eprintln!("跳过：未找到视觉塔模型 {}", files.vision_gpu.display());
        return;
    }
    let Some(reference) = load_reference() else {
        eprintln!("跳过：未找到 Python 参考结果");
        return;
    };
    if !reference.dir.is_dir() {
        eprintln!("跳过：数据集目录不存在 {}", reference.dir.display());
        return;
    }
    let paths: Vec<PathBuf> = reference
        .images
        .iter()
        .map(|name| reference.dir.join(name))
        .collect();
    let dir = std::env::temp_dir().join("photo-viewer-similar-e2e");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let store_dir = dir.join("store");

    let mut store = embedding_store::EmbeddingStore::open(store_dir.clone(), 100_000).unwrap();
    let worker = EmbeddingWorker::spawn();
    let vectors = embed_images(&worker, &paths, &mut store, 11, true, &files);
    assert_eq!(vectors.len(), 20, "20 张图都应算完");

    // 文本检索：结果条数按参考取 5 条。
    for (index, text) in reference.texts.iter().enumerate() {
        worker.embed_text(20 + index as u64, text.clone(), true, true, files.clone());
        let vector = wait_for_text(&worker, 20 + index as u64).expect("文本向量应算完");
        let (hits, invalidated, scanned, elapsed) =
            search_hits(&store_dir, &vector, 5, None);
        eprintln!(
            "[e2e] 文本「{text}」扫描 {scanned} 条，用时 {elapsed} ms，命中 {:?}",
            hits.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>()
        );
        assert!(invalidated.is_empty(), "参考数据不应有失效记录");
        compare_top5(&hits, &reference.text_top5[index], &format!("文本「{text}」"));
    }

    // 图片检索：排除自身，结果与参考的 top5_similar_images 比对。
    for (index, path) in paths.iter().enumerate() {
        let (hits, _, scanned, elapsed) = search_hits(&store_dir, &vectors[index], 5, Some(path.clone()));
        eprintln!(
            "[e2e] 图片 {} 扫描 {scanned} 条，用时 {elapsed} ms，命中 {:?}",
            path.display(),
            hits.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>()
        );
        // 参考里的相似度取自两两相似度矩阵。
        let row = &reference.matrix[index];
        let expected: Vec<(String, f32)> = reference.image_top5[index]
            .iter()
            .map(|name| {
                let column = reference
                    .images
                    .iter()
                    .position(|item| item == name)
                    .unwrap_or_default();
                (name.clone(), row.get(column).copied().unwrap_or_default())
            })
            .collect();
        compare_top5(&hits, &expected, &format!("图片 {}", path.display()));
    }

    std::fs::remove_dir_all(&dir).unwrap();
}

/// 大库扫描耗时：入库 500 张后测一次检索用时。
#[test]
fn similar_search_scan_time_on_large_library() {
    let model_files = crate::model_paths::ModelPaths::defaults().embed();
    if !model_files.vision_gpu.exists() {
        eprintln!("跳过：未找到视觉塔模型 {}", model_files.vision_gpu.display());
        return;
    }
    let Some(reference) = load_reference() else {
        eprintln!("跳过：未找到 Python 参考结果");
        return;
    };
    if !reference.dir.is_dir() {
        eprintln!("跳过：数据集目录不存在 {}", reference.dir.display());
        return;
    }
    // 取数据集里文件名升序的前 500 张。
    let mut files: Vec<PathBuf> = std::fs::read_dir(&reference.dir)
        .unwrap()
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.extension().is_some_and(|ext| ext == "jpg"))
        .collect();
    files.sort();
    files.truncate(500);
    assert_eq!(files.len(), 500, "应取到 500 张图片");

    let dir = std::env::temp_dir().join("photo-viewer-similar-large");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let store_dir = dir.join("store");
    let mut store = embedding_store::EmbeddingStore::open(store_dir.clone(), 100_000).unwrap();
    let worker = EmbeddingWorker::spawn();
    let started = Instant::now();
    let vectors = embed_images(&worker, &files, &mut store, 41, true, &model_files);
    eprintln!("[e2e] 500 张入库耗时 {} ms", started.elapsed().as_millis());

    let (hits, _, scanned, elapsed) = search_hits(&store_dir, &vectors[0], 5, Some(files[0].clone()));
    eprintln!("[e2e] 500 条记录扫描用时 {elapsed} ms，扫过 {scanned} 条，命中 {hits:?}");
    assert_eq!(hits.len(), 5, "大库里也应拿到 5 条结果");
    assert_eq!(scanned, 500, "应扫过全部 500 条记录");
    assert!(elapsed < 60_000, "大库扫描不应超过 60 秒：{elapsed} ms");

    std::fs::remove_dir_all(&dir).unwrap();
}

/// 检索耗时对照：GPU 与 CPU 两种后端各测一次。
///
/// 默认不跑：CPU 推理很慢，会拖慢整个测试集，需要时用 `--ignored` 单独跑。
#[test]
#[ignore]
fn similar_search_timing_gpu_vs_cpu() {
    let files = crate::model_paths::ModelPaths::defaults().embed();
    if !files.text_gpu.exists() {
        eprintln!("跳过：未找到文本塔模型 {}", files.text_gpu.display());
        return;
    }
    let Some(reference) = load_reference() else {
        eprintln!("跳过：未找到 Python 参考结果");
        return;
    };
    if !reference.dir.is_dir() {
        eprintln!("跳过：数据集目录不存在 {}", reference.dir.display());
        return;
    }
    let dir = std::env::temp_dir().join("photo-viewer-similar-timing");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let store_dir = dir.join("store");
    let worker = EmbeddingWorker::spawn();
    let paths: Vec<PathBuf> = reference
        .images
        .iter()
        .map(|name| reference.dir.join(name))
        .collect();

    for (label, prefer_gpu) in [("GPU", true), ("CPU", false)] {
        // 预热：先把引擎加载好，后面的计时只算推理本身。
        worker.embed_image(50, paths[0].clone(), prefer_gpu, true, files.clone());
        wait_for_image(&worker, 50);
        worker.embed_text(51, "预热".to_string(), prefer_gpu, true, files.clone());
        wait_for_text(&worker, 51);
        // 每轮都用干净的库：图片向量也要重算。
        let _ = std::fs::remove_dir_all(&store_dir);
        let mut store = embedding_store::EmbeddingStore::open(store_dir.clone(), 100_000).unwrap();
        let started = Instant::now();
        let vectors = embed_images(&worker, &paths, &mut store, 52, prefer_gpu, &files);
        let embed_ms = started.elapsed().as_millis();
        assert_eq!(vectors.len(), 20, "每轮都应算完 20 张");
        // 文本向量单独计时。
        let text_started = Instant::now();
        worker.embed_text(77, reference.texts[0].clone(), prefer_gpu, true, files.clone());
        let vector = wait_for_text(&worker, 77).expect("文本向量应算完");
        let text_ms = text_started.elapsed().as_millis();
        let (hits, _, scanned, elapsed) =
            search_hits(&store_dir, &vector, 5, Some(paths[0].clone()));
        eprintln!(
            "[timing] {label}：20 张入库 {embed_ms} ms，文本向量 {text_ms} ms，扫描 {scanned} 条用时 {elapsed} ms，命中 {} 条",
            hits.len()
        );
    }

    std::fs::remove_dir_all(&dir).unwrap();
}

/// 作废顺延实测：改掉排名靠前的两张图，检索要跳过它们并顺延补齐。
#[test]
fn similar_search_skips_modified_files() {
    let files = crate::model_paths::ModelPaths::defaults().embed();
    if !files.vision_gpu.exists() {
        eprintln!("跳过：未找到视觉塔模型 {}", files.vision_gpu.display());
        return;
    }
    let Some(reference) = load_reference() else {
        eprintln!("跳过：未找到 Python 参考结果");
        return;
    };
    if !reference.dir.is_dir() {
        eprintln!("跳过：数据集目录不存在 {}", reference.dir.display());
        return;
    }
    // 用临时副本做这组测试：不动原始数据集。
    let dir = std::env::temp_dir().join("photo-viewer-similar-modified");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let copies: Vec<PathBuf> = reference
        .images
        .iter()
        .map(|name| {
            let target = dir.join(name);
            std::fs::copy(reference.dir.join(name), &target).unwrap();
            target
        })
        .collect();

    let store_dir = dir.join("store");
    let mut store = embedding_store::EmbeddingStore::open(store_dir.clone(), 100_000).unwrap();
    let worker = EmbeddingWorker::spawn();
    let vectors = embed_images(&worker, &copies, &mut store, 31, true, &files);
    assert_eq!(vectors.len(), 20);

    // 先按第一张图的向量检索一次，确认基准结果。
    let (before, _, _, _) = search_hits(&store_dir, &vectors[0], 4, Some(copies[0].clone()));
    assert_eq!(before.len(), 4, "基准检索应拿到 4 条结果");
    eprintln!("[e2e] 修改前结果：{before:?}");

    // 改掉排名第二、第三的两张图：内容变了，MD5 与大小都对不上。
    let mut changed = Vec::new();
    for (name, _) in before.iter().skip(1).take(2) {
        let path = copies
            .iter()
            .find(|path| {
                path.file_name()
                    .map(|file| file.to_string_lossy() == name.as_str())
                    .unwrap_or(false)
            })
            .expect("结果里的图片应在副本目录里")
            .clone();
        let mut data = std::fs::read(&path).unwrap();
        data.extend_from_slice(b"modified-by-test");
        std::fs::write(&path, data).unwrap();
        changed.push(name.clone());
    }
    assert_eq!(changed.len(), 2, "应改掉两张排名靠前的图片");

    // 再检索一次：这两张要被跳过并顺延补齐。
    let (after, invalidated, _, _) = search_hits(&store_dir, &vectors[0], 4, Some(copies[0].clone()));
    eprintln!("[e2e] 修改后结果：{after:?}，作废：{invalidated:?}");
    assert_eq!(after.len(), 4, "顺延后仍应凑满 4 条");
    for name in &changed {
        assert!(
            !after.iter().any(|(got, _)| got == name),
            "被改过的图片不应出现在结果里：{name}"
        );
    }
    assert_eq!(invalidated.len(), 2, "两条失效记录应被识别出来");

    // 作废处理：把失效记录从库里删掉。
    for path in &invalidated {
        assert!(store.remove(path).unwrap(), "失效记录应能删掉");
    }
    assert_eq!(store.len(), 18, "库里应剩 18 条有效记录");

    std::fs::remove_dir_all(&dir).unwrap();
}
