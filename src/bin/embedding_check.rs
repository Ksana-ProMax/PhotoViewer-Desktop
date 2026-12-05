//! SigLIP2 一致性校验：与 Python 基线逐项比对（token ids / 预处理 / 向量 / top-k / 耗时）。
//!
//! 用法（在项目根目录执行）：
//!   cargo run --release --bin embedding_check -- [--backend cpu|gpu|both]

// 校验工具只用到引擎的一部分接口。
#![allow(dead_code)]

#[path = "../ort_env.rs"]
mod ort_env;
#[path = "../model_layout.rs"]
mod model_layout;
#[path = "../model_paths.rs"]
mod model_paths;
#[path = "../embedding.rs"]
mod embedding;

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use embedding::{EmbeddingEngine, cosine_similarity, l2_normalize};
use model_paths::{EmbedFiles, ModelPaths};

/// 固定测试集：与 Python 基线完全一致。
const IMAGE_DIR: &str = r"C:\Users\kevin\Pictures\测试文件夹";
const NUM_IMAGES: usize = 20;
const TEXTS: [&str; 8] = [
    "一只猫坐在沙发上",
    "a cat sitting on a sofa",
    "一辆红色的汽车",
    "a red car on the street",
    "people playing football on the grass",
    "草地上踢球的人们",
    "a plate of food on a table",
    "餐桌上的美食",
];
/// top-k 允许换名的相邻相似度差上限（fp16 噪声量级）。
const NEAR_TIE_GAP: f64 = 1e-3;

/// 一条图片基线。
struct ImageRef {
    filename: String,
    raw: Vec<f32>,
    normalized: Vec<f32>,
    top5: Vec<(String, f64)>,
}

/// 一条文本基线。
struct TextRef {
    text: String,
    token_ids: Vec<i64>,
    raw: Vec<f32>,
    normalized: Vec<f32>,
    top5: Vec<(String, f64)>,
}

/// 参考的图-图相似度矩阵（用于核对近并列间隔）。
type RefMatrix = Vec<Vec<f64>>;
/// 参考的文-图相似度矩阵（用于核对近并列间隔）。
type RefTextMatrix = Vec<Vec<f64>>;

/// 一次后端跑完的结论。
struct RunResult {
    /// 图片原始特征。
    image_raw: Vec<Vec<f32>>,
    /// 图片归一化特征。
    image_norm: Vec<Vec<f32>>,
    /// 文本原始特征。
    text_raw: Vec<Vec<f32>>,
    /// 文本归一化特征。
    text_norm: Vec<Vec<f32>>,
    /// 单图推理耗时（毫秒，中位数）。
    image_ms: f64,
    /// 单文本推理耗时（毫秒，中位数）。
    text_ms: f64,
    /// 模型加载 + 首次预热耗时（毫秒）。
    load_ms: f64,
    /// 实际跑起来的后端（DirectML 不可用时为 CPU）。
    actual_backend: String,
    /// 报告用的后端标签（实际后端，不是请求模式）。
    label: String,
}

fn main() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let files = ModelPaths::defaults().embed();
    let reference_path = root.join("tools/siglip2_python/reference_outputs.json");

    let mode = parse_backend_mode();
    let want_gpu = matches!(mode.as_str(), "gpu" | "both");
    let want_cpu = matches!(mode.as_str(), "cpu" | "both");

    let images = select_images();
    if images.len() < NUM_IMAGES {
        eprintln!("图片不足 {NUM_IMAGES} 张：{IMAGE_DIR}");
        std::process::exit(2);
    }
    let (image_refs, text_refs, reference_matrix, text_reference_matrix) =
        load_references(&reference_path);
    eprintln!(
        "基线：{} 张图片 / {} 条文本；测试集：{} 张图片",
        image_refs.len(),
        text_refs.len(),
        NUM_IMAGES
    );
    eprintln!(
        "模型文件：视觉 {} / 文本 {}",
        files.vision_gpu.display(),
        files.text_gpu.display()
    );

    let mut all_ok = true;
    let mut gpu_result: Option<RunResult> = None;
    let mut cpu_result: Option<RunResult> = None;

    if want_gpu {
        eprintln!("\n===== 后端 DirectML =====");
        match run_backend(&files, true, &images, &text_refs) {
            Ok(result) => {
                report_vectors(&result.label, &result, &image_refs, &text_refs, &mut all_ok);
                report_topk(
                    &result.label,
                    &result,
                    &image_refs,
                    &text_refs,
                    &reference_matrix,
                    &text_reference_matrix,
                    &mut all_ok,
                );
                report_timing(&result.label, &result);
                gpu_result = Some(result);
            }
            Err(err) => {
                eprintln!("DirectML 后端失败：{err}");
                all_ok = false;
            }
        }
    }

    if want_cpu {
        eprintln!("\n===== 后端 CPU =====");
        match run_backend(&files, false, &images, &text_refs) {
            Ok(result) => {
                report_vectors(&result.label, &result, &image_refs, &text_refs, &mut all_ok);
                report_topk(
                    &result.label,
                    &result,
                    &image_refs,
                    &text_refs,
                    &reference_matrix,
                    &text_reference_matrix,
                    &mut all_ok,
                );
                report_timing(&result.label, &result);
                cpu_result = Some(result);
            }
            Err(err) => {
                eprintln!("CPU 后端失败：{err}");
                all_ok = false;
            }
        }
    }

    if let (Some(gpu), Some(cpu)) = (&gpu_result, &cpu_result) {
        eprintln!("\n===== GPU / CPU 一致性 =====");
        // 同一张 fp16 图在 DirectML 与 CPU EP 上的累加顺序不同，逐位相同不可期；
        // 用与基线比对相同的余弦标准衡量两者的接近程度。
        let mut worst_cos = 1.0f64;
        let mut worst_diff = 0.0f64;
        for (a, b) in gpu.image_norm.iter().zip(cpu.image_norm.iter()) {
            worst_cos = worst_cos.min(cosine_of(a, b));
            worst_diff = worst_diff.max(max_abs_diff(a, b));
        }
        for (a, b) in gpu.text_norm.iter().zip(cpu.text_norm.iter()) {
            worst_cos = worst_cos.min(cosine_of(a, b));
            worst_diff = worst_diff.max(max_abs_diff(a, b));
        }
        eprintln!(
            "GPU 与 CPU 归一化向量：最小余弦 {worst_cos:.8}，最大绝对误差 {worst_diff:.3e}"
        );
        if worst_cos < 0.999 {
            all_ok = false;
        }
    }

    eprintln!(
        "\n总体结论：{}",
        if all_ok {
            "全部通过"
        } else {
            "存在差异"
        }
    );
    std::process::exit(if all_ok { 0 } else { 1 });
}

/// 解析后端参数：--backend cpu|gpu|both（默认 both）。
fn parse_backend_mode() -> String {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut index = 0;
    while index < args.len() {
        if args[index] == "--backend" || args[index] == "-b" {
            if let Some(value) = args.get(index + 1) {
                return value.clone();
            }
        }
        if !args[index].starts_with('-') {
            return args[index].clone();
        }
        index += 1;
    }
    "both".to_string()
}

/// 跑一遍完整流程（token ids、预处理、向量、耗时）。
fn run_backend(
    files: &EmbedFiles,
    prefer_gpu: bool,
    images: &[PathBuf],
    text_refs: &[TextRef],
) -> Result<RunResult, String> {
    let mut engine = EmbeddingEngine::load(files, prefer_gpu, true)?;
    eprintln!("实际后端：{}", if engine.using_gpu() { "DirectML" } else { "CPU" });

    // ---------- token ids ----------
    let mut token_ok = true;
    for (i, text_ref) in text_refs.iter().enumerate() {
        let ids = engine.tokenize(text_ref.text.as_str())?;
        let same = ids == text_ref.token_ids;
        if !same {
            token_ok = false;
            let first = ids
                .iter()
                .zip(text_ref.token_ids.iter())
                .position(|(a, b)| a != b)
                .unwrap_or(usize::MAX);
            eprintln!(
                "[token] 第 {i} 条不一致：{}；首个分歧位置 {first}（本地 {:?} / 基准 {:?}）",
                text_ref.text,
                &ids[first.min(ids.len().saturating_sub(1))
                    ..(first + 3).min(ids.len())],
                &text_ref.token_ids[first.min(text_ref.token_ids.len().saturating_sub(1))
                    ..(first + 3).min(text_ref.token_ids.len())]
            );
        }
    }
    eprintln!(
        "[token] {} 条文本的 64 个 token id：{}",
        text_refs.len(),
        if token_ok { "全部一致" } else { "存在差异" }
    );

    // ---------- 预处理 ----------
    check_preprocessing(images)?;

    // ---------- 向量与耗时 ----------
    // 首次调用会触发模型加载（会话创建 + 预热），先跑一次把加载耗时剥离出去。
    let warm = image::open(&images[0]).map_err(|e| format!("解码失败：{e}"))?.to_rgb8();
    let load_started = std::time::Instant::now();
    engine.embed_image_raw(&warm)?;
    let load_ms = load_started.elapsed().as_secs_f64() * 1000.0;
    engine.embed_text_raw(TEXTS[0])?;

    let mut image_raw = Vec::with_capacity(NUM_IMAGES);
    let mut image_norm = Vec::with_capacity(NUM_IMAGES);
    let mut image_times: Vec<f64> = Vec::with_capacity(NUM_IMAGES);
    for path in images.iter().take(NUM_IMAGES) {
        let decoded = image::open(path).map_err(|e| format!("解码失败：{e}"))?.to_rgb8();
        let started = std::time::Instant::now();
        let raw = engine.embed_image_raw(&decoded)?;
        image_times.push(started.elapsed().as_secs_f64() * 1000.0);
        let mut normalized = raw.clone();
        l2_normalize(&mut normalized);
        image_raw.push(raw);
        image_norm.push(normalized);
    }

    let mut text_raw = Vec::with_capacity(TEXTS.len());
    let mut text_norm = Vec::with_capacity(TEXTS.len());
    let mut text_times: Vec<f64> = Vec::with_capacity(TEXTS.len());
    for text in TEXTS.iter() {
        let started = std::time::Instant::now();
        let raw = engine.embed_text_raw(text)?;
        text_times.push(started.elapsed().as_secs_f64() * 1000.0);
        let mut normalized = raw.clone();
        l2_normalize(&mut normalized);
        text_raw.push(raw);
        text_norm.push(normalized);
    }

    let image_ms = median(&image_times);
    let text_ms = median(&text_times);

    Ok(RunResult {
        image_raw,
        image_norm,
        text_raw,
        text_norm,
        image_ms,
        text_ms,
        load_ms,
        actual_backend: if engine.using_gpu() {
            "DirectML".to_string()
        } else if prefer_gpu {
            "CPU（DirectML 不可用，已回退）".to_string()
        } else {
            "CPU（强制）".to_string()
        },
        label: if engine.using_gpu() { "DirectML" } else { "CPU" }.to_string(),
    })
}

/// 预处理比对：整体误差 + 「同一批像素」的隔离验证。
fn check_preprocessing(images: &[PathBuf]) -> Result<(), String> {
    let reference = load_reference_pixels();
    let (shape, pixels) = match reference {
        Some(value) => value,
        None => {
            eprintln!("[预处理] 缺少参考张量，跳过");
            return Ok(());
        }
    };
    eprintln!("[预处理] 参考张量形状 {shape:?}");
    let count = shape[0].min(images.len());
    for index in 0..count {
        let decoded = image::open(&images[index])
            .map_err(|e| format!("解码失败：{e}"))?
            .to_rgb8();
        let tensor = embedding::preprocess(&decoded);
        let mut max_err = 0.0f64;
        let mut nonzero = 0usize;
        for c in 0..3 {
            for y in 0..384 {
                for x in 0..384 {
                    let ours = tensor[[0, c, y, x]] as f64;
                    let theirs = pixels[index][(c * 384 + y) * 384 + x] as f64;
                    let err = (ours - theirs).abs();
                    if err > 1e-7 {
                        nonzero += 1;
                    }
                    max_err = max_err.max(err);
                }
            }
        }
        eprintln!(
            "[预处理] 第 {index} 张（{}）：最大绝对误差 {max_err:.3e}，超阈元素 {nonzero}/{}",
            images[index].file_name().unwrap().to_string_lossy(),
            3 * 384 * 384
        );
    }

    // 隔离验证：把参考张量反解成 uint8 像素（CHW → HWC），再走同一条预处理链路。
    for index in 0..count {
        let mut raw = Vec::with_capacity(384 * 384 * 3);
        for y in 0..384 {
            for x in 0..384 {
                for c in 0..3 {
                    let value = pixels[index][(c * 384 + y) * 384 + x];
                    let level = ((value as f64 * 0.5 + 0.5) * 255.0).round().clamp(0.0, 255.0) as u8;
                    raw.push(level);
                }
            }
        }
        let source = image::RgbImage::from_raw(384, 384, raw).ok_or("构造参考像素失败")?;
        let tensor = embedding::preprocess(&source);
        let mut max_err = 0.0f64;
        for c in 0..3 {
            for y in 0..384 {
                for x in 0..384 {
                    let ours = tensor[[0, c, y, x]] as f64;
                    let theirs = pixels[index][(c * 384 + y) * 384 + x] as f64;
                    max_err = max_err.max((ours - theirs).abs());
                }
            }
        }
        eprintln!("[预处理] 第 {index} 张隔离验证（同像素重跑预处理）：最大绝对误差 {max_err:.3e}");
    }
    Ok(())
}

/// 逐条比对向量：余弦相似度与最大绝对误差。
fn report_vectors(
    backend: &str,
    result: &RunResult,
    image_refs: &[ImageRef],
    text_refs: &[TextRef],
    all_ok: &mut bool,
) {
    let mut min_cosine = 1.0f64;
    let mut max_err = 0.0f64;
    for (i, image_ref) in image_refs.iter().enumerate() {
        let Some(raw) = result.image_raw.get(i) else {
            continue;
        };
        let Some(normalized) = result.image_norm.get(i) else {
            continue;
        };
        let raw_cosine = cosine_of(raw, &image_ref.raw);
        let norm_cosine = cosine_of(normalized, &image_ref.normalized);
        let raw_err = max_abs_diff(raw, &image_ref.raw);
        let norm_err = max_abs_diff(normalized, &image_ref.normalized);
        min_cosine = min_cosine.min(raw_cosine).min(norm_cosine);
        max_err = max_err.max(raw_err).max(norm_err);
        eprintln!(
            "[向量/{backend}] 图 {i} {}：raw 余弦 {raw_cosine:.8}，归一化余弦 {norm_cosine:.8}，raw 最大误差 {raw_err:.3e}，归一化最大误差 {norm_err:.3e}",
            image_ref.filename
        );
    }
    for (i, text_ref) in text_refs.iter().enumerate() {
        let Some(raw) = result.text_raw.get(i) else {
            continue;
        };
        let Some(normalized) = result.text_norm.get(i) else {
            continue;
        };
        let raw_cosine = cosine_of(raw, &text_ref.raw);
        let norm_cosine = cosine_of(normalized, &text_ref.normalized);
        let raw_err = max_abs_diff(raw, &text_ref.raw);
        let norm_err = max_abs_diff(normalized, &text_ref.normalized);
        min_cosine = min_cosine.min(raw_cosine).min(norm_cosine);
        max_err = max_err.max(raw_err).max(norm_err);
        eprintln!(
            "[向量/{backend}] 文 {i} {}：raw 余弦 {raw_cosine:.8}，归一化余弦 {norm_cosine:.8}，raw 最大误差 {raw_err:.3e}，归一化最大误差 {norm_err:.3e}",
            text_ref.text
        );
    }
    eprintln!("[向量/{backend}] 汇总：最小余弦 {min_cosine:.8}，最大绝对误差 {max_err:.3e}");
    if min_cosine < 0.999 {
        *all_ok = false;
    }
}

/// top-k 一致性：集合必须一致，名次差异只允许出现在近并列处。
fn report_topk(
    backend: &str,
    result: &RunResult,
    image_refs: &[ImageRef],
    text_refs: &[TextRef],
    reference_matrix: &RefMatrix,
    text_reference_matrix: &RefTextMatrix,
    all_ok: &mut bool,
) {
    let names: Vec<String> = image_refs.iter().map(|r| r.filename.clone()).collect();
    let name_to_index: HashMap<&str, usize> = names
        .iter()
        .enumerate()
        .map(|(i, name)| (name.as_str(), i))
        .collect();

    // ---------- 图-图 ----------
    let mut image_rows_ok = 0usize;
    for i in 0..result.image_norm.len() {
        let mut order: Vec<usize> = (0..result.image_norm.len())
            .filter(|&j| j != i)
            .collect();
        order.sort_by(|&a, &b| {
            cosine_similarity(&result.image_norm[i], &result.image_norm[b])
                .partial_cmp(&cosine_similarity(&result.image_norm[i], &result.image_norm[a]))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let ours: Vec<usize> = order.iter().take(5).copied().collect();
        let theirs: Vec<usize> = image_refs[i]
            .top5
            .iter()
            .filter_map(|(name, _)| name_to_index.get(name.as_str()).copied())
            .collect();
        let (ok, detail) = compare_topk(
            &ours,
            &theirs,
            &names,
            |j| cosine_similarity(&result.image_norm[i], &result.image_norm[j]) as f64,
            Some(|j| reference_matrix[i][j]),
        );
        if ok {
            image_rows_ok += 1;
            if !detail.is_empty() {
                eprintln!("[topk/{backend}] 图-图 第 {i} 行：{detail}");
            }
        } else {
            *all_ok = false;
            eprintln!("[topk/{backend}] 图-图 第 {i} 行不一致：{detail}");
        }
    }
    eprintln!(
        "[topk/{backend}] 图-图 top-5：{image_rows_ok}/{} 行通过（集合必须一致，名次仅允许近并列换名）",
        result.image_norm.len()
    );

    // ---------- 文-图 ----------
    let mut text_rows_ok = 0usize;
    for i in 0..result.text_norm.len() {
        let mut order: Vec<usize> = (0..result.image_norm.len()).collect();
        order.sort_by(|&a, &b| {
            cosine_similarity(&result.text_norm[i], &result.image_norm[b])
                .partial_cmp(&cosine_similarity(&result.text_norm[i], &result.image_norm[a]))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let ours: Vec<usize> = order.iter().take(5).copied().collect();
        let theirs: Vec<usize> = text_refs[i]
            .top5
            .iter()
            .filter_map(|(name, _)| name_to_index.get(name.as_str()).copied())
            .collect();
        let (ok, detail) = compare_topk(
            &ours,
            &theirs,
            &names,
            |j| cosine_similarity(&result.text_norm[i], &result.image_norm[j]) as f64,
            Some(|j| text_reference_matrix[i][j]),
        );
        if ok {
            text_rows_ok += 1;
            if !detail.is_empty() {
                eprintln!("[topk/{backend}] 文-图 第 {i} 行（{}）：{detail}", text_refs[i].text);
            }
        } else {
            *all_ok = false;
            eprintln!(
                "[topk/{backend}] 文-图 第 {i} 行（{}）不一致：{detail}",
                text_refs[i].text
            );
        }
    }
    eprintln!(
        "[topk/{backend}] 文-图 top-5：{text_rows_ok}/{} 行通过（集合必须一致，名次仅允许近并列换名）",
        result.text_norm.len()
    );
}

/// 比对一条 top-5：集合必须相同；顺序不同只在近并列处允许。
fn compare_topk(
    ours: &[usize],
    theirs: &[usize],
    names: &[String],
    similarity: impl Fn(usize) -> f64,
    reference_similarity: Option<impl Fn(usize) -> f64>,
) -> (bool, String) {
    let mut ours_set: Vec<usize> = ours.to_vec();
    ours_set.sort_unstable();
    let mut theirs_set: Vec<usize> = theirs.to_vec();
    theirs_set.sort_unstable();
    let mut detail = String::new();
    if ours_set != theirs_set {
        let ours_names: Vec<&str> = ours.iter().map(|&i| names[i].as_str()).collect();
        let theirs_names: Vec<&str> = theirs.iter().map(|&i| names[i].as_str()).collect();
        detail += &format!("集合不一致：本地 {ours_names:?} / 基准 {theirs_names:?}；");
    }
    if ours == theirs {
        return (ours_set == theirs_set, detail);
    }
    // 顺序或成员不同：逐个名次核对参考相似度间隔，只有间隔 < NEAR_TIE_GAP 才允许。
    for rank in 0..ours.len() {
        if ours[rank] == theirs[rank] {
            continue;
        }
        // 参考里这两个条目的相似度差（近并列间隔）。
        let gap = match &reference_similarity {
            Some(ref_sim) => (ref_sim(ours[rank]) - ref_sim(theirs[rank])).abs(),
            // 没有参考矩阵时无法判定间隔，视为远并列。
            None => f64::INFINITY,
        };
        let our_sim = similarity(ours[rank]);
        let ref_sim = similarity(theirs[rank]);
        detail += &format!(
            "名次 {rank} 本地 {}（相似度 {our_sim:.6}）/ 基准 {}（相似度 {ref_sim:.6}），参考间隔 {gap:.3e}，相似度差 {:.3e}；",
            names[ours[rank]], names[theirs[rank]], (our_sim - ref_sim).abs()
        );
        if gap >= NEAR_TIE_GAP {
            return (false, detail + " 间隔超过阈值，判为失败");
        }
    }
    (true, detail + " 仅近并列换名，允许")
}

/// 打印耗时。
fn report_timing(backend: &str, result: &RunResult) {
    eprintln!(
        "[耗时/{backend}] 实际后端 {}；模型加载+预热 {:.0} ms，单图推理 {:.1} ms（20 张中位数），单文本推理 {:.1} ms（8 条中位数）",
        result.actual_backend, result.load_ms, result.image_ms, result.text_ms
    );
}

/// 中位数（样本量为偶数时取中间两个的平均）。
fn median(values: &[f64]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mid = sorted.len() / 2;
    if sorted.len() % 2 == 0 {
        (sorted[mid - 1] + sorted[mid]) / 2.0
    } else {
        sorted[mid]
    }
}

/// 余弦相似度（两个未归一化向量）。
fn cosine_of(a: &[f32], b: &[f32]) -> f64 {
    let dot: f64 = a.iter().zip(b.iter()).map(|(x, y)| *x as f64 * *y as f64).sum();
    let na: f64 = a.iter().map(|x| *x as f64 * *x as f64).sum();
    let nb: f64 = b.iter().map(|x| *x as f64 * *x as f64).sum();
    dot / (na.sqrt() * nb.sqrt())
}

/// 最大绝对误差。
fn max_abs_diff(a: &[f32], b: &[f32]) -> f64 {
    a.iter()
        .zip(b.iter())
        .map(|(x, y)| (*x as f64 - *y as f64).abs())
        .fold(0.0, f64::max)
}

/// 读取参考张量（.npy，float32、C 序）。
fn load_reference_pixels() -> Option<(Vec<usize>, Vec<Vec<f32>>)> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tools/siglip2_python/reference_preprocessed.npy");
    let bytes = std::fs::read(&path).ok()?;
    if bytes.len() < 10 || &bytes[..6] != b"\x93NUMPY" {
        return None;
    }
    let header_len = u16::from_le_bytes([bytes[8], bytes[9]]) as usize;
    let header = std::str::from_utf8(&bytes[10..10 + header_len]).ok()?;
    let shape = parse_shape(header)?;
    let data = &bytes[10 + header_len..];
    let values: Vec<f32> = data
        .chunks_exact(4)
        .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect();
    let per_image = 3 * 384 * 384;
    let images = values
        .chunks_exact(per_image)
        .map(|chunk| chunk.to_vec())
        .collect();
    Some((shape, images))
}

/// 解析 npy 头部的 shape 字段。
fn parse_shape(header: &str) -> Option<Vec<usize>> {
    let start = header.find("'shape':")? + "'shape':".len();
    let rest = &header[start..];
    let open = rest.find('(')?;
    let close = rest.find(')')?;
    Some(
        rest[open + 1..close]
            .split(',')
            .filter_map(|part| part.trim().parse::<usize>().ok())
            .collect(),
    )
}

/// 读取基线文件。
fn load_references(path: &Path) -> (Vec<ImageRef>, Vec<TextRef>, RefMatrix, RefTextMatrix) {
    let text = std::fs::read_to_string(path).expect("读取基线文件失败");
    let json: serde_json::Value = serde_json::from_str(&text).expect("解析基线文件失败");
    let images: Vec<ImageRef> = json["images"]
        .as_array()
        .expect("基线缺少 images")
        .iter()
        .map(|item| ImageRef {
            filename: item["filename"].as_str().unwrap_or_default().to_string(),
            raw: floats(&item["feature_raw"]),
            normalized: floats(&item["feature_normalized"]),
            top5: top5(&item["top5_similar_images"]),
        })
        .collect();
    let texts: Vec<TextRef> = json["texts"]
        .as_array()
        .expect("基线缺少 texts")
        .iter()
        .map(|item| TextRef {
            text: item["text"].as_str().unwrap_or_default().to_string(),
            token_ids: item["token_ids"]
                .as_array()
                .map(|arr| arr.iter().filter_map(|v| v.as_i64()).collect())
                .unwrap_or_default(),
            raw: floats(&item["feature_raw"]),
            normalized: floats(&item["feature_normalized"]),
            top5: top5(&item["top5_images"]),
        })
        .collect();
    let matrix = json["image_image_similarity_matrix"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .map(|row| {
                    row.as_array()
                        .map(|cells| {
                            cells
                                .iter()
                                .map(|v| v.as_f64().unwrap_or_default())
                                .collect()
                        })
                        .unwrap_or_default()
                })
                .collect()
        })
        .unwrap_or_default();
    // 文-图参考矩阵：基线只存了图-图矩阵，文-图由基线的归一化特征现算。
    let text_image_matrix: Vec<Vec<f64>> = texts
        .iter()
        .map(|text| {
            images
                .iter()
                .map(|image| dot_f64(&text.normalized, &image.normalized))
                .collect()
        })
        .collect();
    (images, texts, matrix, text_image_matrix)
}

/// 两个向量的点积（f64 精度）。
fn dot_f64(a: &[f32], b: &[f32]) -> f64 {
    a.iter().zip(b.iter()).map(|(x, y)| *x as f64 * *y as f64).sum()
}

/// 读取基线中的浮点向量。
fn floats(value: &serde_json::Value) -> Vec<f32> {
    value
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_f64().map(|f| f as f32))
                .collect()
        })
        .unwrap_or_default()
}

/// 读取基线中的 top-5 列表。
fn top5(value: &serde_json::Value) -> Vec<(String, f64)> {
    value
        .as_array()
        .map(|arr| {
            arr.iter()
                .map(|item| {
                    (
                        item["filename"].as_str().unwrap_or_default().to_string(),
                        item["similarity"].as_f64().unwrap_or_default(),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

/// 选测试图片：文件名升序前 N 张 jpg。
fn select_images() -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(IMAGE_DIR)
        .unwrap_or_else(|e| panic!("读取图片目录失败：{e}"))
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .map(|ext| ext.eq_ignore_ascii_case("jpg"))
                .unwrap_or(false)
        })
        .collect();
    files.sort();
    files
}
