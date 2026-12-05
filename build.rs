//! 构建脚本：把应用图标嵌入 Windows exe 的 PE 资源，放好 llama.cpp 动态库与运行时模型。
//!
//! llama.cpp 用官方预编译包（release b12977 == tag v1.1.1），不参与链接，
//! 运行时由 LoadLibrary 加载，因此 cargo build 不需要 C++ 工具链。

use std::path::{Path, PathBuf};

#[path = "src/model_layout.rs"]
mod model_layout;

use model_layout::{EMBED_SUBDIR, OCR_SUBDIR, VLM_SUBDIR};

fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");

    let Some(profile_dir) = profile_dir() else {
        return;
    };
    stage_models(&profile_dir);

    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os != "windows" {
        return;
    }

    let mut res = winres::WindowsResource::new();
    res.set_icon("assets/icon.ico");
    res.set("FileDescription", "Photo Viewer");
    res.set("ProductName", "Photo Viewer");
    res.set("FileVersion", "0.1.0");
    res.set("ProductVersion", "0.1.0");
    res.set("LegalCopyright", "");
    res.set("CompanyName", "");

    if let Err(err) = res.compile() {
        // 资源编译失败不应中断构建，程序仍可运行，只是缺少图标。
        panic!("failed to embed icon resource: {err}");
    }

    stage_vlm_dlls(&profile_dir);
}

/// exe 所在目录：OUT_DIR 形如 target/<profile>/build/<pkg>/<hash>/out，往上找到 build 的上一级。
fn profile_dir() -> Option<PathBuf> {
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").ok()?);
    out_dir
        .ancestors()
        .skip(1)
        .find(|dir| dir.file_name().map(|n| n == "build").unwrap_or(false))
        .and_then(|dir| dir.parent().map(PathBuf::from))
}

/// 把 llama.cpp 动态库复制到 exe 同目录：双击 exe 即可运行。
fn stage_vlm_dlls(profile_dir: &Path) {
    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let dist = manifest_dir.join("target").join("llama").join("prebuilt");
    println!("cargo:rerun-if-changed={}", dist.display());
    println!("cargo:rerun-if-changed=tools/vlm_build");

    if !dist.join("llama.dll").exists() {
        // 缺少动态库不阻断构建：程序启动后会在日志里给出明确错误。
        println!(
            "cargo:warning=未找到 llama.cpp 动态库 {}，请先执行 tools/vlm_build/fetch_llama.ps1",
            dist.display()
        );
        return;
    }

    // 只搬运行时需要的动态库：官方包里其余 DLL 属于各命令行工具。
    let needed = |name: &str| {
        matches!(
            name,
            "llama.dll" | "mtmd.dll" | "ggml.dll" | "ggml-base.dll" | "ggml-vulkan.dll" | "libomp.dll"
        ) || name.starts_with("ggml-cpu")
    };
    let Ok(entries) = std::fs::read_dir(&dist) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let is_dll = path
            .extension()
            .map(|ext| ext.eq_ignore_ascii_case("dll"))
            .unwrap_or(false);
        if is_dll && needed(name) {
            let _ = std::fs::copy(&path, profile_dir.join(name));
        }
    }
}

/// release 构建把运行时模型暂存到 exe 同级 models/，按模型分子目录。
fn stage_models(profile_dir: &Path) {
    if std::env::var("PROFILE").unwrap_or_default() != "release" {
        return;
    }
    let root = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("models");
    println!("cargo:rerun-if-changed={}", root.display());

    for subdir in [OCR_SUBDIR, VLM_SUBDIR, EMBED_SUBDIR] {
        let src_dir = root.join(subdir);
        let Ok(entries) = std::fs::read_dir(&src_dir) else {
            println!(
                "cargo:warning=未找到模型目录 {}，对应功能在目标机上不可用",
                src_dir.display()
            );
            continue;
        };
        let dst_dir = profile_dir.join("models").join(subdir);
        if let Err(err) = std::fs::create_dir_all(&dst_dir) {
            println!("cargo:warning=无法创建 {}：{err}", dst_dir.display());
            continue;
        }
        for entry in entries.flatten() {
            let src = entry.path();
            let Some(name) = src.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if is_runtime_file(subdir, name) {
                stage_file(&src, &dst_dir.join(name));
            }
        }
    }
}

/// 该子目录里的文件是否属于运行时模型（转换源模型与缓存不随 exe 分发）。
fn is_runtime_file(subdir: &str, name: &str) -> bool {
    let ext = Path::new(name)
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default();
    match subdir {
        OCR_SUBDIR => matches!(name, "det.onnx" | "rec.onnx" | "dict.txt"),
        VLM_SUBDIR => ext.eq_ignore_ascii_case("gguf") || name == "vlm_manifest.json",
        EMBED_SUBDIR => {
            ext.eq_ignore_ascii_case("onnx") || matches!(name, "manifest.json" | "tokenizer.json")
        }
        _ => false,
    }
}

/// 目标已与源一致则跳过，否则优先硬链接（同卷零拷贝），失败再整份复制。
fn stage_file(src: &Path, dst: &Path) {
    if is_up_to_date(src, dst) {
        return;
    }
    let _ = std::fs::remove_file(dst);
    if std::fs::hard_link(src, dst).is_ok() {
        return;
    }
    if let Err(err) = std::fs::copy(src, dst) {
        println!("cargo:warning=模型 {} 暂存失败：{err}", src.display());
    }
}

/// 目标与源同大小且不早于源，视为已是最新。
fn is_up_to_date(src: &Path, dst: &Path) -> bool {
    let (Ok(src_meta), Ok(dst_meta)) = (std::fs::metadata(src), std::fs::metadata(dst)) else {
        return false;
    };
    src_meta.len() == dst_meta.len() && dst_meta.modified().ok() >= src_meta.modified().ok()
}
