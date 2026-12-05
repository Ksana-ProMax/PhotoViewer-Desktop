//! 简易桌面图片查看器：打开图片、按 1:1 或缩放显示、前后切换同目录图片。

// 以 GUI 子系统编译：双击 exe 时 Windows 不再分配控制台窗口。
#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

// perf 必须最先声明：里面的宏以文本作用域方式对其后所有模块可见。
#[macro_use]
mod perf;

mod annotation;
mod colormix;
mod console;
mod editor;
// SigLIP2 embedding 引擎：接口先行，UI 接入由后续改动完成。
#[allow(dead_code)]
mod embedding;
// embedding 记录库：向量落盘与索引。
// 查找与作废接口由相似度查找功能使用，先行落地。
#[allow(dead_code)]
mod embedding_store;
// embedding 后台工作线程：引擎独占持有。
// 文本向量接口由相似度查找功能使用，先行落地。
#[allow(dead_code)]
mod embedding_worker;
mod gallery;
mod geometry;
mod histogram;
mod histogram_worker;
mod icons;
mod loader;
mod model_download;
mod model_layout;
mod model_paths;
mod ocr;
mod ocr_cache;
mod ocr_worker;
mod ort_env;
mod raw;
mod settings;
mod video;
mod viewer;
mod vlm;
mod vlm_worker;

#[cfg(test)]
mod model_download_e2e_test;
#[cfg(test)]
mod ocr_e2e_test;

use std::path::PathBuf;

use eframe::egui;

/// 渲染后端配置：默认只启用 DX12。
///
/// wgpu 默认同时初始化 DX12、Vulkan、GLES 三个后端，等于把三套显卡驱动
/// 全部拉起来（实测多加载约 85MB 的驱动代码），冷启动时要多花几百毫秒。
/// DX12 是 Windows 原生路径，驱动最稳，也最省。
///
/// 换后端不用改代码：环境变量 `WGPU_BACKEND=vulkan` 切 Vulkan，
/// `WGPU_POWER_PREF=low`（核显）或 `=high`（独显）指定用哪块显卡。
fn wgpu_options() -> eframe::WgpuConfiguration {
    let mut options = eframe::WgpuConfiguration::default();
    let backends = eframe::wgpu::Backends::from_env().unwrap_or(eframe::wgpu::Backends::DX12);
    if let eframe::egui_wgpu::WgpuSetup::CreateNew(setup) = &mut options.wgpu_setup {
        setup.instance_descriptor.backends = backends;
    }
    options
}

fn main() -> eframe::Result<()> {
    // 计时起点：必须早于其它初始化，才能量出真实的启动耗时。
    perf::init();

    // 必须在任何日志输出之前接管 stderr，否则 GUI 模式下的诊断信息会丢失。
    console::redirect_stderr_to_log();
    perf_log!("进程启动");

    // 任务栏与标题栏图标，与 build.rs 嵌入 exe 的资源保持一致。
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon_256.png"))
        .expect("icon_256.png should be a valid png");
    perf_log!("图标加载完成");

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            // app_id 决定存档目录，固定后设置与窗口状态才能跨版本恢复。
            .with_app_id("photo-viewer")
            .with_inner_size([1100.0, 760.0])
            .with_min_inner_size([360.0, 260.0])
            .with_icon(icon),
        wgpu_options: wgpu_options(),
        ..Default::default()
    };
    let initial = std::env::args().nth(1).map(PathBuf::from);
    perf_log!("窗口选项就绪");

    // 首图在窗口初始化之前就交给后台解码：读盘与驱动初始化并行，
    // 冷启动时这两段是最耗时的，并行能省下一整段等待。
    let loader = loader::Loader::spawn();
    let preloaded = initial
        .as_ref()
        .filter(|path| !video::is_video_path(path))
        .map(|path| {
            // 令牌与 PhotoViewer 首次加载一致（都是 1），结果回来才不会被当成过期丢弃。
            let started = std::time::Instant::now();
            loader.load(1, 1, path.clone());
            perf_log!("首图已提交后台解码");
            (path.clone(), started)
        });

    eframe::run_native(
        "Photo Viewer",
        options,
        Box::new(move |cc| {
            // 窗口此时已经创建，uptime 即为「进程启动 → 窗口就绪」的耗时。
            perf_log!("窗口创建完成");
            let mut app = viewer::PhotoViewer::new_with_loader(loader);
            perf_log!("应用实例创建完成");
            app.load_settings(cc.storage);
            if let Some(path) = initial {
                // 标记首图已在解码中：打开时不再重复提交。
                if let Some((preload_path, started)) = preloaded
                    && preload_path == path
                {
                    app.set_preload(path.clone(), started);
                }
                app.open(&path);
                perf_log!("初始图片已登记，后台加载中");
            }
            Ok(Box::new(app) as Box<dyn eframe::App>)
        }),
    )
}
