//! 界面流程测试：模型缺失 → 弹出确认 → 确认下载 → 轮询进度 → 关联配置。
//!
//! 需要联网，默认跳过：设置 `PV_MODEL_DOWNLOAD_TEST=1` 后才真正从 ModelScope 下载。
//! 下载落在测试进程 exe 同级的 models/，测试结束（含 panic）时清理。

use super::*;

use std::collections::BTreeMap;

use crate::model_download;
use crate::model_paths::{ModelFile, ModelGroup};

/// 下载落地目录的清理守卫：测试结束或 panic 时删掉整个目录。
struct DownloadRootGuard(PathBuf);

impl Drop for DownloadRootGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// 把全部模型文件覆盖到不存在的路径，模拟「模型文件缺失」。
fn missing_overrides(root: &Path) -> BTreeMap<String, String> {
    ModelFile::ALL
        .iter()
        .map(|file| {
            let path = root.join(format!("{}.missing", file.key()));
            (file.key().to_string(), path.to_string_lossy().into_owned())
        })
        .collect()
}

#[test]
fn missing_models_prompt_download_and_associate_config() {
    if std::env::var("PV_MODEL_DOWNLOAD_TEST").as_deref() != Ok("1") {
        eprintln!("跳过：未设置 PV_MODEL_DOWNLOAD_TEST=1，不联网");
        return;
    }
    let root = model_download::download_root();
    let _guard = DownloadRootGuard(root.clone());
    let _ = std::fs::remove_dir_all(&root);

    let mut app = PhotoViewer::new();
    app.settings.model_paths = missing_overrides(&root);

    // 预检应拦下推理，并记下待确认的缺失文件。
    assert!(
        !app.ensure_models(ModelGroup::Ocr, "OCR 识别"),
        "缺模型文件时应中止推理"
    );
    let confirm = app.model_dl_confirm.clone().expect("应弹出缺失确认框");
    let missing: Vec<&str> = confirm.missing.iter().map(|file| file.rel).collect();
    assert_eq!(
        missing,
        vec!["paddleocr/det.onnx", "paddleocr/rec.onnx", "paddleocr/dict.txt"],
        "确认框应一次列出全部缺失文件"
    );

    // 模拟用户点「下载」：提交任务并轮询到结束。
    app.model_dl_start(confirm.files.clone());
    let ctx = egui::Context::default();
    let deadline = Instant::now() + Duration::from_secs(600);
    while app.model_dl_worker.is_some() && Instant::now() < deadline {
        app.model_dl_poll(&ctx);
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(app.model_dl_worker.is_none(), "下载应在限时内结束");
    assert_eq!(app.model_dl_failed, None, "下载不应失败");

    // 文件落到 exe 同级 models/，且没有残留的半截文件。
    for rel in ["paddleocr/det.onnx", "paddleocr/rec.onnx", "paddleocr/dict.txt"] {
        let path = root.join(rel);
        assert!(path.exists(), "{} 应已下载", path.display());
        assert!(
            std::fs::metadata(&path).map(|meta| meta.len() > 0).unwrap_or(false),
            "{} 不应为空",
            path.display()
        );
        assert!(
            !PathBuf::from(format!("{}.part", path.display())).exists(),
            "不应残留 .part 文件"
        );
    }

    // 下载完成的文件已关联进配置，状态栏给出提示。
    for (key, rel) in [
        ("ocr.det", "paddleocr/det.onnx"),
        ("ocr.rec", "paddleocr/rec.onnx"),
        ("ocr.dict", "paddleocr/dict.txt"),
    ] {
        let file = model_download::REPO_FILES
            .iter()
            .find(|file| file.rel == rel)
            .expect("仓库清单里应有该文件");
        let expect = file.local_path(&root).to_string_lossy().into_owned();
        assert_eq!(
            app.settings.model_paths.get(key),
            Some(&expect),
            "配置里 {key} 应指向下载的文件"
        );
    }
    assert_eq!(
        app.status.as_deref(),
        Some("模型文件已下载并关联到配置"),
        "状态栏应提示已关联配置"
    );
    assert!(app.settings_dirty, "配置改动应标记为待落盘");
}
