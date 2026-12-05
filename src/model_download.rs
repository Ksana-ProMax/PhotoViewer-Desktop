//! 模型文件下载：从 ModelScope 仓库拉取缺失的运行时模型到 models/ 目录。

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use crate::model_paths::{ModelFile, ModelGroup, ModelPaths};

/// ModelScope 仓库文件地址前缀。
pub const REPO_BASE: &str =
    "https://www.modelscope.cn/models/KSANA0786/Photo-Viewer-Models/resolve/master/";

/// 流式下载的分块大小。
const CHUNK_SIZE: usize = 64 * 1024;

/// 仓库里的一个运行时模型文件。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RepoFile {
    /// 相对 models/ 的路径，同时也是仓库里的路径。
    pub rel: &'static str,
    /// 所属分组。
    pub group: ModelGroup,
    /// 落地后要写进设置覆盖表的模型文件；清单文件没有对应项，为空切片。
    pub files: &'static [ModelFile],
}

const OCR_DET_FILES: &[ModelFile] = &[ModelFile::OcrDet];
const OCR_REC_FILES: &[ModelFile] = &[ModelFile::OcrRec];
const OCR_DICT_FILES: &[ModelFile] = &[ModelFile::OcrDict];
const EMBED_MANIFEST_FILES: &[ModelFile] = &[];
const EMBED_VISION_FILES: &[ModelFile] = &[ModelFile::EmbedVisionGpu, ModelFile::EmbedVisionCpu];
const EMBED_TEXT_FILES: &[ModelFile] = &[ModelFile::EmbedTextGpu, ModelFile::EmbedTextCpu];
const EMBED_TOKENIZER_FILES: &[ModelFile] = &[ModelFile::EmbedTokenizer];
const VLM_MANIFEST_FILES: &[ModelFile] = &[];
const VLM_MODEL_FILES: &[ModelFile] = &[ModelFile::VlmModel];
const VLM_MMPROJ_FILES: &[ModelFile] = &[ModelFile::VlmMmproj];

/// 仓库里的全部运行时文件。
pub const REPO_FILES: &[RepoFile] = &[
    RepoFile {
        rel: "paddleocr/det.onnx",
        group: ModelGroup::Ocr,
        files: OCR_DET_FILES,
    },
    RepoFile {
        rel: "paddleocr/rec.onnx",
        group: ModelGroup::Ocr,
        files: OCR_REC_FILES,
    },
    RepoFile {
        rel: "paddleocr/dict.txt",
        group: ModelGroup::Ocr,
        files: OCR_DICT_FILES,
    },
    RepoFile {
        rel: "siglip2-large-patch16-384/manifest.json",
        group: ModelGroup::Embed,
        files: EMBED_MANIFEST_FILES,
    },
    RepoFile {
        rel: "siglip2-large-patch16-384/vision_fp16.onnx",
        group: ModelGroup::Embed,
        files: EMBED_VISION_FILES,
    },
    RepoFile {
        rel: "siglip2-large-patch16-384/text_fp16.onnx",
        group: ModelGroup::Embed,
        files: EMBED_TEXT_FILES,
    },
    RepoFile {
        rel: "siglip2-large-patch16-384/tokenizer.json",
        group: ModelGroup::Embed,
        files: EMBED_TOKENIZER_FILES,
    },
    RepoFile {
        rel: "LFM2.5-VL/vlm_manifest.json",
        group: ModelGroup::Vlm,
        files: VLM_MANIFEST_FILES,
    },
    RepoFile {
        rel: "LFM2.5-VL/LFM2.5-VL-450M-Q4_K_M.gguf",
        group: ModelGroup::Vlm,
        files: VLM_MODEL_FILES,
    },
    RepoFile {
        rel: "LFM2.5-VL/mmproj-LFM2.5-VL-450m-F16.gguf",
        group: ModelGroup::Vlm,
        files: VLM_MMPROJ_FILES,
    },
];

impl RepoFile {
    /// 下载地址。
    pub fn url(&self) -> String {
        format!("{REPO_BASE}{}", self.rel)
    }

    /// 落地路径：root 拼上 rel。
    pub fn local_path(&self, root: &Path) -> PathBuf {
        // rel 用仓库里的 '/' 分隔，逐段拼才能得到平台原生的分隔符。
        self.rel
            .split('/')
            .fold(root.to_path_buf(), |path, part| path.join(part))
    }

    /// 是否为清单文件（没有关联的模型文件）。
    pub fn is_manifest(&self) -> bool {
        self.files.is_empty()
    }
}

/// 某分组当前缺失的文件：只看带关联模型文件的条目，任一关联文件的生效路径不存在即算缺失。
pub fn missing_files(group: ModelGroup, paths: &ModelPaths) -> Vec<&'static RepoFile> {
    REPO_FILES
        .iter()
        .filter(|file| file.group == group && !file.is_manifest())
        .filter(|file| file.files.iter().any(|model| !paths.get(*model).exists()))
        .collect()
}

/// 某分组要下载的文件：缺失文件 + 同组清单文件（清单不单独触发下载，但缺了别的就一起补上），顺序与 REPO_FILES 一致、不重复。
pub fn download_set(group: ModelGroup, paths: &ModelPaths) -> Vec<&'static RepoFile> {
    let missing = missing_files(group, paths);
    // 清单本身不算缺失：只有同组确实缺东西时，才把清单一起补上。
    if missing.is_empty() {
        return Vec::new();
    }
    REPO_FILES
        .iter()
        .filter(|file| {
            file.group == group
                && (file.is_manifest() || missing.iter().any(|item| item.rel == file.rel))
        })
        .collect()
}

/// 下载落地根目录：exe 同级的 models（目录不存在时由下载线程创建）；取不到 exe 目录时用相对路径 "models"。
pub fn download_root() -> PathBuf {
    match std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
    {
        Some(dir) => dir.join("models"),
        None => PathBuf::from("models"),
    }
}

/// 下载落地后要写进设置覆盖表的 (键, 绝对路径)：键用 ModelFile::key()。
pub fn config_entries(files: &[&'static RepoFile], root: &Path) -> Vec<(String, String)> {
    let mut entries = Vec::new();
    for file in files {
        let path = file.local_path(root).to_string_lossy().into_owned();
        for model in file.files {
            entries.push((model.key().to_string(), path.clone()));
        }
    }
    entries
}

/// 工作线程回传的消息。
pub enum Msg {
    /// 某个文件的下载进度：已下载字节数与总字节数（服务端没给长度时为 None）。
    Progress {
        rel: &'static str,
        downloaded: u64,
        total: Option<u64>,
    },
    /// 一个文件下载完成，携带落地路径。
    FileDone { rel: &'static str, path: PathBuf },
    /// 整个任务结束；Err 时已下载的文件保留在磁盘上。
    Finished { result: Result<(), String> },
}

/// 发送给工作线程的任务。
enum Job {
    /// 下载一批仓库文件到指定根目录。
    Download {
        files: Vec<&'static RepoFile>,
        root: PathBuf,
    },
}

/// 后台下载线程：串行下载提交的文件列表。
pub struct ModelDownloadWorker {
    jobs: Sender<Job>,
    /// 后台线程回传的消息。
    pub msgs: Receiver<Msg>,
    /// 取消标志：置位后在途下载尽快停止。
    cancel: Arc<AtomicBool>,
}

impl ModelDownloadWorker {
    /// 启动工作线程。
    pub fn spawn() -> Self {
        let (job_tx, job_rx) = channel::<Job>();
        let (msg_tx, msg_rx) = channel::<Msg>();
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel);
        std::thread::spawn(move || {
            while let Ok(job) = job_rx.recv() {
                match job {
                    Job::Download { files, root } => {
                        worker_cancel.store(false, Ordering::Relaxed);
                        let result = run_download(&files, &root, &worker_cancel, &msg_tx);
                        let _ = msg_tx.send(Msg::Finished { result });
                    }
                }
            }
        });
        Self {
            jobs: job_tx,
            msgs: msg_rx,
            cancel,
        }
    }

    /// 提交一次下载任务（文件列表 + 落地根目录）。
    pub fn start(&self, files: Vec<&'static RepoFile>, root: PathBuf) {
        eprintln!(
            "[model-dl] 提交下载任务：{} 个文件 -> {}",
            files.len(),
            root.display()
        );
        let _ = self.jobs.send(Job::Download { files, root });
    }

    /// 取消在途任务：已下载完成的文件保留。
    pub fn cancel(&self) {
        eprintln!("[model-dl] 收到取消请求");
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// 串行下载一批文件：任一文件失败即结束本批任务。
fn run_download(
    files: &[&'static RepoFile],
    root: &Path,
    cancel: &AtomicBool,
    tx: &Sender<Msg>,
) -> Result<(), String> {
    let agent = build_agent();
    for file in files {
        if cancel.load(Ordering::Relaxed) {
            eprintln!("[model-dl] 任务已取消，停止下载");
            return Err("下载已取消".to_string());
        }
        download_file(&agent, file, root, cancel, tx)?;
    }
    Ok(())
}

/// 构造 HTTP 客户端：显式选用 native-tls（系统证书库），并限制重定向次数。
///
/// ureq 默认的 TLS 后端是 rustls，本项目没编译它，必须显式指定 native-tls，
/// 否则请求 https 时会直接 panic。
fn build_agent() -> ureq::Agent {
    let tls = ureq::tls::TlsConfig::builder()
        .provider(ureq::tls::TlsProvider::NativeTls)
        .root_certs(ureq::tls::RootCerts::PlatformVerifier)
        .build();
    let config = ureq::config::Config::builder()
        .tls_config(tls)
        // ModelScope 的大文件是 LFS，会 302 到 CDN，多跳重定向要放行。
        .max_redirects(5)
        // 单次读取超时即可发现断流，整体不设上限：几个 GB 的模型要下很久。
        .timeout_per_read(Some(Duration::from_secs(60)))
        .build();
    ureq::Agent::new_with_config(config)
}

/// 下载单个文件：先写 .part，校验字节数后再改名成正式文件。
fn download_file(
    agent: &ureq::Agent,
    file: &RepoFile,
    root: &Path,
    cancel: &AtomicBool,
    tx: &Sender<Msg>,
) -> Result<(), String> {
    let url = file.url();
    let target = file.local_path(root);
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|err| format!("创建目录 {} 失败: {err}", parent.display()))?;
    }
    let part = part_path(&target);
    eprintln!("[model-dl] 开始下载 {} -> {}", url, target.display());
    // 任何失败都要清掉半截的 .part，避免下次当成完整文件用。
    let result = stream_to_file(agent, file, &target, &part, cancel, tx);
    if result.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    result
}

/// 把响应体流式写入 .part，校验字节数后改名成正式文件。
fn stream_to_file(
    agent: &ureq::Agent,
    file: &RepoFile,
    target: &Path,
    part: &Path,
    cancel: &AtomicBool,
    tx: &Sender<Msg>,
) -> Result<(), String> {
    let url = file.url();
    // ureq 默认跟随重定向（最多 10 跳），ModelScope 的大文件会 302 到 CDN。
    let resp = agent
        .get(url.as_str())
        .call()
        .map_err(|err| format!("请求 {url} 失败: {}", describe(&err)))?;
    let total = resp.body().content_length();
    let mut reader = resp.into_body().into_reader();
    let mut out = std::fs::File::create(part)
        .map_err(|err| format!("创建 {} 失败: {err}", part.display()))?;
    let mut buf = vec![0u8; CHUNK_SIZE];
    let mut downloaded: u64 = 0;
    loop {
        if cancel.load(Ordering::Relaxed) {
            eprintln!("[model-dl] 已取消，删除临时文件 {}", part.display());
            return Err("下载已取消".to_string());
        }
        let read = reader
            .read(&mut buf)
            .map_err(|err| format!("读取响应体失败: {err}"))?;
        if read == 0 {
            break;
        }
        out.write_all(&buf[..read])
            .map_err(|err| format!("写入 {} 失败: {err}", part.display()))?;
        downloaded += read as u64;
        let _ = tx.send(Msg::Progress {
            rel: file.rel,
            downloaded,
            total,
        });
    }
    out.flush()
        .map_err(|err| format!("刷新 {} 失败: {err}", part.display()))?;
    drop(out);
    if let Some(total) = total
        && downloaded != total
    {
        return Err(format!(
            "下载字节数不符：期望 {total}，实际 {downloaded}（{}）",
            file.rel
        ));
    }
    if target.exists() {
        let _ = std::fs::remove_file(target);
    }
    std::fs::rename(part, target)
        .map_err(|err| format!("改名为 {} 失败: {err}", target.display()))?;
    eprintln!("[model-dl] 下载完成 {}（{} 字节）", file.rel, downloaded);
    let _ = tx.send(Msg::FileDone {
        rel: file.rel,
        path: target.to_path_buf(),
    });
    Ok(())
}

/// 临时文件路径：正式路径加 ".part" 后缀。
fn part_path(target: &Path) -> PathBuf {
    let mut name = target.as_os_str().to_os_string();
    name.push(".part");
    PathBuf::from(name)
}

/// 把请求错误转成可读信息。
fn describe(err: &ureq::Error) -> String {
    match err {
        ureq::Error::StatusCode(code) => format!("HTTP 状态码 {code}"),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model_layout::{EMBED_SUBDIR, OCR_SUBDIR, VLM_SUBDIR};
    use std::collections::BTreeMap;

    /// 造一个临时根目录：所有模型文件都指向其中不存在的路径。
    fn temp_paths(name: &str) -> (PathBuf, ModelPaths) {
        let root = std::env::temp_dir().join(format!(
            "photo-viewer-model-dl-{name}-{}",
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

    /// 清单本身要自洽：rel 不重复、首段与 model_layout 常量一致、每个分组都有非清单文件。
    #[test]
    fn repo_table_is_consistent() {
        let mut rels: Vec<&str> = REPO_FILES.iter().map(|file| file.rel).collect();
        rels.sort_unstable();
        let unique = rels.len();
        rels.dedup();
        assert_eq!(rels.len(), unique, "rel 不应重复");

        for group in ModelGroup::ALL {
            assert!(
                REPO_FILES
                    .iter()
                    .any(|file| file.group == group && !file.is_manifest()),
                "分组 {group:?} 应至少有一个非清单文件"
            );
        }

        for file in REPO_FILES {
            let head = file.rel.split('/').next().unwrap_or_default();
            let expect = match file.group {
                ModelGroup::Ocr => OCR_SUBDIR,
                ModelGroup::Embed => EMBED_SUBDIR,
                ModelGroup::Vlm => VLM_SUBDIR,
            };
            assert_eq!(
                head, expect,
                "{} 的首段应与 model_layout 常量一致",
                file.rel
            );
            if !file.is_manifest() {
                assert!(!file.files.is_empty(), "{} 应关联模型文件", file.rel);
            }
        }

        for model in ModelFile::ALL {
            assert!(
                REPO_FILES.iter().any(|file| file.files.contains(&model)),
                "{} 应在仓库清单里有对应文件",
                model.key()
            );
        }
    }

    /// 地址、落地路径与清单判定。
    #[test]
    fn repo_file_paths_are_correct() {
        let dict = REPO_FILES
            .iter()
            .find(|file| file.rel == "paddleocr/dict.txt")
            .expect("应有 dict.txt");
        assert_eq!(dict.url(), format!("{REPO_BASE}paddleocr/dict.txt"));
        assert!(dict.url().starts_with(REPO_BASE));
        assert!(!dict.is_manifest());

        let root = Path::new("C:/models");
        let path = dict.local_path(root);
        assert!(path.ends_with("paddleocr/dict.txt"), "{path:?}");
        assert!(path.starts_with(root));

        let manifest = REPO_FILES
            .iter()
            .find(|file| file.rel == "LFM2.5-VL/vlm_manifest.json")
            .expect("应有 vlm_manifest.json");
        assert!(manifest.is_manifest());
    }

    /// 缺失检测：空目录下整组都缺，落地一个文件后它不再算缺失。
    #[test]
    fn missing_files_detects_absent_models() {
        let (root, paths) = temp_paths("missing");
        let _guard = TempDirGuard(root.clone());
        let missing = missing_files(ModelGroup::Embed, &paths);
        let expect: Vec<&str> = REPO_FILES
            .iter()
            .filter(|file| file.group == ModelGroup::Embed && !file.is_manifest())
            .map(|file| file.rel)
            .collect();
        assert_eq!(
            missing.iter().map(|file| file.rel).collect::<Vec<_>>(),
            expect
        );

        let set = download_set(ModelGroup::Embed, &paths);
        let expect_set: Vec<&str> = REPO_FILES
            .iter()
            .filter(|file| file.group == ModelGroup::Embed)
            .map(|file| file.rel)
            .collect();
        assert_eq!(
            set.iter().map(|file| file.rel).collect::<Vec<_>>(),
            expect_set
        );

        let tokenizer = paths.get(ModelFile::EmbedTokenizer);
        std::fs::write(tokenizer, b"{}").expect("写入分词器占位文件");
        let missing = missing_files(ModelGroup::Embed, &paths);
        assert!(
            !missing
                .iter()
                .any(|file| file.rel == "siglip2-large-patch16-384/tokenizer.json"),
            "已存在的分词器不应再算缺失"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    /// 清单不单独触发下载：同组文件都在时，下载集合为空。
    #[test]
    fn download_set_is_empty_when_nothing_is_missing() {
        let (root, _paths) = temp_paths("complete");
        let _guard = TempDirGuard(root.clone());
        let mut overrides = BTreeMap::new();
        for model in ModelFile::ALL {
            let path = root.join(format!("{}.present", model.key()));
            std::fs::write(&path, b"x").expect("写入占位文件");
            overrides.insert(model.key().to_string(), path.to_string_lossy().into_owned());
        }
        let paths = ModelPaths::defaults().with_overrides(&overrides);
        assert!(missing_files(ModelGroup::Embed, &paths).is_empty());
        assert!(
            download_set(ModelGroup::Embed, &paths).is_empty(),
            "什么都不缺时不应触发下载"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 覆盖表键值：键取 ModelFile::key()，路径为 root 拼 rel。
    #[test]
    fn config_entries_use_model_file_keys() {
        let root = Path::new("C:/models");
        let files: Vec<&'static RepoFile> = REPO_FILES
            .iter()
            .filter(|file| file.group == ModelGroup::Embed)
            .collect();
        let entries = config_entries(&files, root);
        assert_eq!(entries.len(), 5, "向量组有 5 个可配置模型文件");

        for (key, path) in &entries {
            assert!(
                ModelFile::ALL.iter().any(|model| model.key() == key),
                "键 {key} 应来自 ModelFile::key()"
            );
            assert!(Path::new(path).is_absolute(), "路径 {path} 应为绝对路径");
        }
        for file in &files {
            for model in file.files {
                let expect = file.local_path(root).to_string_lossy().into_owned();
                assert!(
                    entries
                        .iter()
                        .any(|(key, path)| key == model.key() && path == &expect),
                    "{} 的路径应等于 root 拼 rel",
                    model.key()
                );
            }
        }
    }

    /// 联网端到端：默认跳过，只有 PV_MODEL_DOWNLOAD_TEST=1 时才真的下载。
    #[test]
    fn download_dict_from_modelscope_when_enabled() {
        if std::env::var("PV_MODEL_DOWNLOAD_TEST").as_deref() != Ok("1") {
            eprintln!("[model-dl] 跳过联网测试（需要 PV_MODEL_DOWNLOAD_TEST=1）");
            return;
        }
        let (root, _paths) = temp_paths("net");
        // 断言失败时也要清掉临时目录，靠守卫保证不残留。
        let _guard = TempDirGuard(root.clone());
        let dict = REPO_FILES
            .iter()
            .find(|file| file.rel == "paddleocr/dict.txt")
            .expect("应有 dict.txt");
        let (tx, _rx) = channel::<Msg>();
        let cancel = AtomicBool::new(false);
        let agent = build_agent();
        download_file(&agent, dict, &root, &cancel, &tx).expect("下载 dict.txt 应成功");
        let out = root.join("paddleocr").join("dict.txt");
        assert!(out.exists(), "下载后文件应存在");
        assert!(std::fs::metadata(&out).expect("读取文件信息").len() > 0);
    }

    /// 临时目录守卫：离开作用域时删掉目录，断言 panic 时也不会残留。
    struct TempDirGuard(PathBuf);

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}
