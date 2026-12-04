//! 构建脚本：把应用图标嵌入 Windows exe 的 PE 资源，并把 llama.cpp 动态库放到 exe 同目录。
//!
//! llama.cpp 用官方预编译包（release b12977 == tag v1.1.1），不参与链接，
//! 运行时由 LoadLibrary 加载，因此 cargo build 不需要 C++ 工具链。

use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");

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

    stage_vlm_dlls();
}

/// 把 llama.cpp 动态库复制到 exe 同目录：双击 exe 即可运行。
fn stage_vlm_dlls() {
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

    // OUT_DIR 形如 target/<profile>/build/<pkg>/<hash>/out，往上找到 build 的上一级即 exe 目录
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let Some(profile_dir) = out_dir
        .ancestors()
        .skip(1)
        .find(|dir| dir.file_name().map(|n| n == "build").unwrap_or(false))
        .and_then(|dir| dir.parent().map(PathBuf::from))
    else {
        return;
    };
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
