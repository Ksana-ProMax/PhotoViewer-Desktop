//! embedding 后台工作线程：引擎独占持有，任务串行处理。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};

use crate::embedding::EmbeddingEngine;
use crate::embedding_store::{EmbeddingRecord, file_md5, now_ms};
use crate::model_paths::EmbedFiles;

/// 发送给工作线程的任务。
pub enum Job {
    /// 计算单张图片的向量。
    EmbedImage {
        token: u64,
        path: PathBuf,
        prefer_gpu: bool,
        allow_cpu: bool,
        files: EmbedFiles,
    },
    /// 计算一条文本的向量。
    EmbedText {
        token: u64,
        text: String,
        prefer_gpu: bool,
        allow_cpu: bool,
        files: EmbedFiles,
    },
    /// 批量计算一组图片的向量。
    EmbedFolder {
        token: u64,
        paths: Vec<PathBuf>,
        prefer_gpu: bool,
        allow_cpu: bool,
        files: EmbedFiles,
    },
}

/// 工作线程回传的消息。
pub enum Msg {
    /// 阶段进度。
    Progress {
        token: u64,
        fraction: f32,
        label: String,
    },
    /// 模型无法使用：文件缺失、加载失败或禁用 CPU 推理。
    LoadFailed { token: u64, error: String },
    /// 单张图片完成，失败时携带可展示的错误信息。
    ImageDone {
        token: u64,
        result: Result<EmbeddingRecord, String>,
    },
    /// 文本完成，失败时携带可展示的错误信息。
    TextDone {
        token: u64,
        result: Result<Vec<f32>, String>,
    },
    /// 批量任务结束：成功入库的张数与最后的错误。
    FolderDone {
        token: u64,
        count: usize,
        error: Option<String>,
    },
}

/// 已加载引擎与它所用的文件、后端模式：任何一项变了都要重新加载。
type Loaded = (EmbedFiles, bool, bool, EmbeddingEngine);

/// embedding 后台加载器：串行处理计算任务。
pub struct EmbeddingWorker {
    jobs: Sender<Job>,
    /// 后台线程回传的消息。
    pub msgs: Receiver<Msg>,
    /// 取消标志：置位后批量任务尽快停止。
    cancel: Arc<AtomicBool>,
}

impl EmbeddingWorker {
    /// 启动工作线程。引擎延迟到首个任务时才加载，避免启动即占用内存。
    pub fn spawn() -> Self {
        let (job_tx, job_rx) = channel::<Job>();
        let (msg_tx, msg_rx) = channel::<Msg>();
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel);
        std::thread::spawn(move || {
            let mut engine: Option<Loaded> = None;
            while let Ok(job) = job_rx.recv() {
                match job {
                    Job::EmbedImage {
                        token,
                        path,
                        prefer_gpu,
                        allow_cpu,
                        files,
                    } => {
                        worker_cancel.store(false, Ordering::Relaxed);
                        let loaded = ensure_engine(
                            &mut engine, &files, prefer_gpu, allow_cpu, &msg_tx, token,
                        );
                        let engine = match loaded {
                            Ok(engine) => engine,
                            Err(error) => {
                                let _ = msg_tx.send(Msg::LoadFailed { token, error });
                                continue;
                            }
                        };
                        let result = embed_one(engine, &path);
                        if let Ok(rec) = &result {
                            eprintln!(
                                "[embed] 向量计算完成 {} ({}x{})",
                                rec.path.display(),
                                rec.width,
                                rec.height
                            );
                        }
                        let _ = msg_tx.send(Msg::ImageDone { token, result });
                    }
                    Job::EmbedText {
                        token,
                        text,
                        prefer_gpu,
                        allow_cpu,
                        files,
                    } => {
                        worker_cancel.store(false, Ordering::Relaxed);
                        let loaded = ensure_engine(
                            &mut engine, &files, prefer_gpu, allow_cpu, &msg_tx, token,
                        );
                        let engine = match loaded {
                            Ok(engine) => engine,
                            Err(error) => {
                                let _ = msg_tx.send(Msg::LoadFailed { token, error });
                                continue;
                            }
                        };
                        let result = engine
                            .embed_text(&text)
                            .map_err(|err| format!("文本向量计算失败：{err}"));
                        let _ = msg_tx.send(Msg::TextDone { token, result });
                    }
                    Job::EmbedFolder {
                        token,
                        paths,
                        prefer_gpu,
                        allow_cpu,
                        files,
                    } => {
                        worker_cancel.store(false, Ordering::Relaxed);
                        let total = paths.len().max(1);
                        let mut count = 0usize;
                        let mut error: Option<String> = None;
                        // 模型加载失败时整批放弃：界面由 LoadFailed 收尾。
                        let mut load_failed = false;
                        for (index, path) in paths.iter().enumerate() {
                            if worker_cancel.load(Ordering::Relaxed) {
                                eprintln!("[embed] 批量任务已取消");
                                break;
                            }
                            let name = path
                                .file_name()
                                .map(|name| name.to_string_lossy().into_owned())
                                .unwrap_or_default();
                            let _ = msg_tx.send(Msg::Progress {
                                token,
                                fraction: index as f32 / total as f32,
                                label: format!("{}/{} {}", index + 1, total, name),
                            });
                            let loaded = ensure_engine(
                                &mut engine, &files, prefer_gpu, allow_cpu, &msg_tx, token,
                            );
                            let engine = match loaded {
                                Ok(engine) => engine,
                                Err(load_error) => {
                                    let _ = msg_tx.send(Msg::LoadFailed {
                                        token,
                                        error: load_error,
                                    });
                                    load_failed = true;
                                    break;
                                }
                            };
                            match embed_one(engine, path) {
                                Ok(rec) => {
                                    count += 1;
                                    let _ =
                                        msg_tx.send(Msg::ImageDone { token, result: Ok(rec) });
                                }
                                Err(err) => {
                                    eprintln!("[embed] {} 计算失败: {err}", path.display());
                                    error = Some(err);
                                }
                            }
                        }
                        if !load_failed {
                            let _ = msg_tx.send(Msg::FolderDone {
                                token,
                                count,
                                error,
                            });
                        }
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

    /// 提交单张图片的计算任务。
    pub fn embed_image(
        &self,
        token: u64,
        path: PathBuf,
        prefer_gpu: bool,
        allow_cpu: bool,
        files: EmbedFiles,
    ) {
        let _ = self.jobs.send(Job::EmbedImage {
            token,
            path,
            prefer_gpu,
            allow_cpu,
            files,
        });
    }

    /// 提交文本的计算任务。
    pub fn embed_text(
        &self,
        token: u64,
        text: String,
        prefer_gpu: bool,
        allow_cpu: bool,
        files: EmbedFiles,
    ) {
        let _ = self.jobs.send(Job::EmbedText {
            token,
            text,
            prefer_gpu,
            allow_cpu,
            files,
        });
    }

    /// 提交批量计算任务：按顺序逐张计算。
    pub fn embed_folder(
        &self,
        token: u64,
        paths: Vec<PathBuf>,
        prefer_gpu: bool,
        allow_cpu: bool,
        files: EmbedFiles,
    ) {
        let _ = self.jobs.send(Job::EmbedFolder {
            token,
            paths,
            prefer_gpu,
            allow_cpu,
            files,
        });
    }

    /// 取消当前批量任务。
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// 按需加载引擎：文件、后端模式或 CPU 策略与已加载的不一致时重新加载。
fn ensure_engine<'a>(
    slot: &'a mut Option<Loaded>,
    files: &EmbedFiles,
    prefer_gpu: bool,
    allow_cpu: bool,
    msg_tx: &Sender<Msg>,
    token: u64,
) -> Result<&'a mut EmbeddingEngine, String> {
    let need_load = match slot {
        None => true,
        Some((loaded_files, loaded_gpu, loaded_cpu, _)) => {
            *loaded_files != *files || *loaded_gpu != prefer_gpu || *loaded_cpu != allow_cpu
        }
    };
    if need_load {
        let _ = msg_tx.send(Msg::Progress {
            token,
            fraction: 0.0,
            label: "加载模型".to_string(),
        });
        let loaded = EmbeddingEngine::load(files, prefer_gpu, allow_cpu)?;
        *slot = Some((files.clone(), prefer_gpu, allow_cpu, loaded));
    }
    Ok(&mut slot.as_mut().expect("引擎已加载").3)
}

/// 计算单张图片的向量与元数据。
fn embed_one(engine: &mut EmbeddingEngine, path: &Path) -> Result<EmbeddingRecord, String> {
    // 相机 RAW 也要能算向量：统一走 raw 里的解码（RAW 显影，其余交给 image crate）。
    let rgba = crate::raw::decode_rgba(path)
        .map_err(|e| format!("解码图片失败（{}）：{e}", path.display()))?;
    let rgb = image::DynamicImage::ImageRgba8(rgba).to_rgb8();
    let (width, height) = (rgb.width(), rgb.height());
    let vector = engine.embed_image(&rgb)?;
    let file_size = std::fs::metadata(path)
        .map(|meta| meta.len())
        .map_err(|e| format!("读取文件大小失败（{}）：{e}", path.display()))?;
    let md5 = file_md5(path)?;
    Ok(EmbeddingRecord {
        path: path.to_path_buf(),
        file_size,
        width,
        height,
        md5,
        created_ms: now_ms(),
        vector,
    })
}
