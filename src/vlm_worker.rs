//! VLM 后台工作线程：模型加载与推理都在后台线程，避免阻塞界面。

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};

use crate::vlm::{VlmEngine, default_models_dir};

/// 发送给工作线程的任务。
pub enum Job {
    /// 对指定图片执行一次推理。
    Infer {
        token: u64,
        path: PathBuf,
        prompt: String,
    },
}

/// 工作线程回传的消息。
pub enum Msg {
    /// 后台正在加载模型（首次推理时耗时较长）。
    Loading { token: u64 },
    /// 推理过程中的增量文本。
    Delta { token: u64, text: String },
    /// 推理完成，失败时携带可展示的错误信息。
    Done {
        token: u64,
        result: Result<String, String>,
    },
}

/// VLM 后台加载器：串行处理推理任务。
pub struct VlmWorker {
    jobs: Sender<Job>,
    /// 后台线程回传的消息。
    pub msgs: Receiver<Msg>,
    /// 取消标志：置位后当前推理尽快停止。
    cancel: Arc<AtomicBool>,
}

impl VlmWorker {
    /// 启动工作线程。引擎延迟到首个任务时才加载，避免启动即占用内存。
    pub fn spawn(models_dir: PathBuf) -> Self {
        let (job_tx, job_rx) = channel::<Job>();
        let (msg_tx, msg_rx) = channel::<Msg>();
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel);
        std::thread::spawn(move || {
            let mut engine: Option<VlmEngine> = None;
            while let Ok(job) = job_rx.recv() {
                match job {
                    Job::Infer {
                        token,
                        path,
                        prompt,
                    } => {
                        // 新任务开始，取消标志复位
                        worker_cancel.store(false, Ordering::Relaxed);
                        if engine.is_none() {
                            let _ = msg_tx.send(Msg::Loading { token });
                            let backend = VlmEngine::probe();
                            match VlmEngine::load(&models_dir, backend) {
                                Ok(loaded) => engine = Some(loaded),
                                Err(err) => {
                                    eprintln!("[vlm] 加载模型失败: {err}");
                                    let _ = msg_tx.send(Msg::Done {
                                        token,
                                        result: Err(err),
                                    });
                                    continue;
                                }
                            }
                        }
                        let (tx, token) = (&msg_tx, token);
                        let cancel = &worker_cancel;
                        let result = engine
                            .as_mut()
                            .expect("引擎已加载")
                            .infer(
                                &path,
                                &prompt,
                                &mut |piece| {
                                    let _ = tx.send(Msg::Delta {
                                        token,
                                        text: piece.to_string(),
                                    });
                                },
                                cancel,
                            )
                            .map_err(|err| {
                                eprintln!("[vlm] 推理 {:?} 失败: {err}", path);
                                err
                            });
                        let _ = msg_tx.send(Msg::Done { token, result });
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

    /// 提交推理任务。
    pub fn infer(&self, token: u64, path: PathBuf, prompt: String) {
        let _ = self.jobs.send(Job::Infer {
            token,
            path,
            prompt,
        });
    }

    /// 取消当前推理（正在运行的推理会在下一次采样前停止）。
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// 默认模型目录（exe 同级 models/，开发期回退仓库根 models/）。
pub fn default_model_dir() -> PathBuf {
    default_models_dir()
}
