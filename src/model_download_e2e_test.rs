//! 模型文件下载的端到端测试：默认跳过联网，显式开关才真的下载。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::model_download::{self, ModelDownloadWorker, Msg};
use crate::model_paths::{ModelFile, ModelGroup, ModelPaths};

/// 临时目录守卫：离开作用域时删掉目录，断言 panic 时也不会残留。
struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// 造一个空的临时目录作为 models 根：所有模型文件都指向其中不存在的路径。
fn temp_paths(name: &str) -> (PathBuf, ModelPaths) {
    let root = std::env::temp_dir().join(format!(
        "photo-viewer-model-dl-e2e-{name}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("创建临时目录");
    let mut overrides = BTreeMap::new();
    for model in ModelFile::ALL {
        let path = root.join(format!("{}.missing", model.key()));
        overrides.insert(model.key().to_string(), path.to_string_lossy().into_owned());
    }
    let paths = ModelPaths::defaults().with_overrides(&overrides);
    (root, paths)
}

/// 联网端到端：OCR 组三个文件缺失时下载到临时目录，并检查配置键。
///
/// 默认跳过，不发任何网络请求；只有 PV_MODEL_DOWNLOAD_TEST=1 时才真的下载。
#[test]
fn download_ocr_group_from_modelscope_when_enabled() {
    if std::env::var("PV_MODEL_DOWNLOAD_TEST").as_deref() != Ok("1") {
        eprintln!("[model-dl] 跳过联网测试（需要 PV_MODEL_DOWNLOAD_TEST=1）");
        return;
    }
    let (root, paths) = temp_paths("ocr");
    // 断言失败时也要清掉临时目录，靠守卫保证不残留。
    let _guard = TempDirGuard(root.clone());

    // 空目录下 OCR 组三个文件全缺，且该组没有清单文件。
    let missing = model_download::missing_files(ModelGroup::Ocr, &paths);
    assert_eq!(missing.len(), 3, "OCR 组应缺 3 个文件");
    let files = model_download::download_set(ModelGroup::Ocr, &paths);
    assert_eq!(files.len(), 3, "OCR 组没有清单文件，下载集合应只有 3 个");
    assert!(
        files.iter().all(|file| !file.is_manifest()),
        "OCR 组不应包含清单文件"
    );

    // 真正下载到临时目录。
    let worker = ModelDownloadWorker::spawn();
    worker.start(files.clone(), root.clone());
    let mut done = 0usize;
    let result = loop {
        match worker.msgs.recv() {
            Ok(Msg::Progress { .. }) => {}
            Ok(Msg::FileDone { rel, path }) => {
                done += 1;
                assert!(path.exists(), "{rel} 下载后应存在");
            }
            Ok(Msg::Finished { result }) => break result,
            Err(err) => panic!("下载线程异常退出：{err}"),
        }
    };
    result.expect("OCR 组下载应成功");
    assert_eq!(done, 3, "三个文件都应下载完成");

    // 文件齐全、大小非空，且没有残留的 .part。
    for file in &files {
        let path = file.local_path(&root);
        assert!(path.exists(), "{} 应存在", file.rel);
        let size = std::fs::metadata(&path).expect("读取文件信息").len();
        assert!(size > 0, "{} 不应为空文件", file.rel);
        let mut part = path.as_os_str().to_os_string();
        part.push(".part");
        assert!(
            !PathBuf::from(part).exists(),
            "{} 不应残留 .part 文件",
            file.rel
        );
    }

    // 配置键指向刚下载的文件。
    let entries = model_download::config_entries(&files, &root);
    for key in ["ocr.det", "ocr.rec", "ocr.dict"] {
        assert!(
            entries.iter().any(|(entry, _)| entry == key),
            "配置应包含 {key}"
        );
    }
    for (key, path) in &entries {
        assert!(Path::new(path).exists(), "{key} 指向的文件应存在");
    }
}
