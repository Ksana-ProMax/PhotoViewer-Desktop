//! VLM 一致性校验：用与 Python 基准相同的图片与 prompt 跑一遍，逐条比对输出。
//!
//! 用法（在项目根目录执行）：
//!   cargo run --release --bin vlm_check -- [--backend cpu|gpu|both]

// 校验工具只用到引擎的一部分接口。
#![allow(dead_code)]

#[path = "../model_layout.rs"]
mod model_layout;
#[path = "../model_paths.rs"]
mod model_paths;
#[path = "../vlm.rs"]
mod vlm;

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use model_paths::ModelPaths;
use vlm::{Backend, VlmEngine};

/// 一条基准结果。
struct Reference {
    id: String,
    prompt: String,
    output_text: String,
    token_ids: Vec<i32>,
}

fn main() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let files = ModelPaths::defaults().vlm();
    let reference_path = root.join("tools/vlm_python/reference_outputs.json");
    let image_path = root.join("tools/benchmark image 4.png");

    if !reference_path.exists() {
        eprintln!("缺少基准文件：{}", reference_path.display());
        std::process::exit(2);
    }
    let references = load_references(&reference_path);
    eprintln!("基准条目：{} 条", references.len());

    let mode = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "both".to_string());
    let mut backends: Vec<Backend> = Vec::new();
    match mode.as_str() {
        "cpu" => backends.push(Backend::Cpu),
        "gpu" => backends.push(Backend::Gpu {
            device: VlmEngine::probe().name().to_string(),
        }),
        _ => {
            backends.push(Backend::Cpu);
            let probed = VlmEngine::probe();
            eprintln!("探测后端：{probed:?}");
            if let Backend::Gpu { device } = probed {
                backends.push(Backend::Gpu { device });
            }
        }
    }

    let mut all_match = true;
    for backend in backends {
        eprintln!("\n===== 后端 {backend:?} =====");
        let mut engine = match VlmEngine::load(&files, backend.clone()) {
            Ok(engine) => engine,
            Err(err) => {
                eprintln!("加载失败：{err}");
                all_match = false;
                continue;
            }
        };
        for reference in &references {
            let (text, tokens) = match run_once(&mut engine, &image_path, &reference.prompt) {
                Ok(v) => v,
                Err(err) => {
                    eprintln!("[{}] 推理失败：{err}", reference.id);
                    all_match = false;
                    continue;
                }
            };
            report(reference, &text, &tokens);
            if text != reference.output_text || tokens != reference.token_ids {
                all_match = false;
            }
        }
        // 同一输入重复推理是否稳定
        if let Some(reference) = references.first() {
            let (text2, tokens2) = match run_once(&mut engine, &image_path, &reference.prompt) {
                Ok(v) => v,
                Err(err) => {
                    eprintln!("重复推理失败：{err}");
                    all_match = false;
                    continue;
                }
            };
            let stable = text2 == reference.output_text && tokens2 == reference.token_ids;
            eprintln!("[重复推理] {} 结果稳定：{}", reference.id, stable);
            if !stable {
                all_match = false;
            }
        }
    }

    eprintln!(
        "\n总体结论：{}",
        if all_match {
            "全部一致"
        } else {
            "存在差异"
        }
    );
    std::process::exit(if all_match { 0 } else { 1 });
}

/// 跑一次推理（不流式回调）。
fn run_once(
    engine: &mut VlmEngine,
    image: &Path,
    prompt: &str,
) -> Result<(String, Vec<i32>), String> {
    let cancel = AtomicBool::new(false);
    let mut tokens = Vec::new();
    let text = engine.infer_with_token_ids(image, prompt, &mut |_| {}, &cancel, &mut tokens)?;
    Ok((text, tokens))
}

/// 读取基准文件。
fn load_references(path: &Path) -> Vec<Reference> {
    let text = std::fs::read_to_string(path).expect("读取基准文件失败");
    let json: serde_json::Value = serde_json::from_str(&text).expect("解析基准文件失败");
    json["results"]
        .as_array()
        .expect("基准文件缺少 results 数组")
        .iter()
        .map(|item| Reference {
            id: item["id"].as_str().unwrap_or_default().to_string(),
            prompt: item["prompt"].as_str().unwrap_or_default().to_string(),
            output_text: item["output_text"].as_str().unwrap_or_default().to_string(),
            token_ids: item["output_token_ids"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_i64())
                        .map(|v| v as i32)
                        .collect()
                })
                .unwrap_or_default(),
        })
        .collect()
}

/// 逐条比对并打印结论。
fn report(reference: &Reference, text: &str, tokens: &[i32]) {
    let same_text = text == reference.output_text;
    let same_tokens = tokens.len() == reference.token_ids.len()
        && tokens
            .iter()
            .zip(reference.token_ids.iter())
            .all(|(a, b)| *a == *b);

    if same_text && same_tokens {
        eprintln!("[{}] 完全一致（{} token）", reference.id, tokens.len());
        return;
    }

    // 首个分歧 token
    let mut first_div = None;
    for (i, (a, b)) in tokens.iter().zip(reference.token_ids.iter()).enumerate() {
        if *a != *b {
            first_div = Some((i, *a as i64, *b as i64));
            break;
        }
    }
    if first_div.is_none() && tokens.len() != reference.token_ids.len() {
        let n = tokens.len().min(reference.token_ids.len());
        first_div = Some((n, -1, -1));
    }

    match first_div {
        Some((idx, got, want)) => eprintln!(
            "[{}] 首个分歧 token 位置 {idx}：本地 id={got} 基准 id={want}（本地 {} 个 / 基准 {} 个）",
            reference.id,
            tokens.len(),
            reference.token_ids.len()
        ),
        None => eprintln!(
            "[{}] token 序列一致但文本不同（本地 {} 字节 / 基准 {} 字节）",
            reference.id,
            text.len(),
            reference.output_text.len()
        ),
    }

    // 文本差异位置
    let mut diff = 0usize;
    let a = text.as_bytes();
    let b = reference.output_text.as_bytes();
    while diff < a.len() && diff < b.len() && a[diff] == b[diff] {
        diff += 1;
    }
    let local_tail: String = text.chars().skip(diff).take(40).collect();
    let ref_tail: String = reference.output_text.chars().skip(diff).take(40).collect();
    eprintln!("[{}] 文本首个差异字节位置 {diff}", reference.id);
    eprintln!("  本地全文: {text}");
    eprintln!("  基准全文: {}", reference.output_text);
    eprintln!("  本地: ...{local_tail}");
    eprintln!("  基准: ...{ref_tail}");
}
