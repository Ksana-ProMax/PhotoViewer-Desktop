//! OCR 后台工作线程：在独立线程里跑 ONNX 推理，避免阻塞界面。

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};

use image::RgbaImage;

use crate::model_paths::OcrFiles;
use crate::ocr::{OcrEngine, TextBox};

/// 发送给工作线程的任务。
pub enum Job {
    /// 识别指定图片。
    Recognize {
        token: u64,
        path: PathBuf,
        image: RgbaImage,
        files: OcrFiles,
        allow_cpu: bool,
    },
}

/// 工作线程回传的结果。
pub enum Msg {
    /// 识别过程中的阶段进度。
    Progress {
        token: u64,
        fraction: f32,
        label: String,
    },
    /// 模型无法使用：文件缺失、加载失败或禁用 CPU 推理。
    LoadFailed { token: u64, error: String },
    /// 识别完成，失败时携带可展示的错误信息。
    Done {
        token: u64,
        result: Result<Vec<TextBox>, String>,
    },
}

/// OCR 后台加载器：串行处理识别任务。
pub struct OcrWorker {
    jobs: Sender<Job>,
    /// 后台线程回传的结果。
    pub msgs: Receiver<Msg>,
}

impl OcrWorker {
    /// 启动工作线程。引擎延迟到首个任务时才加载，避免启动即占用内存。
    pub fn spawn() -> Self {
        let (job_tx, job_rx) = channel::<Job>();
        let (msg_tx, msg_rx) = channel::<Msg>();
        std::thread::spawn(move || {
            // 引擎与它所用的文件、CPU 策略放在一起：任一项变了都要重新加载。
            let mut engine: Option<(OcrFiles, bool, OcrEngine)> = None;
            while let Ok(job) = job_rx.recv() {
                match job {
                    Job::Recognize {
                        token,
                        path,
                        image,
                        files,
                        allow_cpu,
                    } => {
                        // 标签表达式放在宏内，release 版本不会被求值。
                        perf_scope!(format!(
                            "识别任务 {}",
                            path.file_name()
                                .map(|name| name.to_string_lossy().into_owned())
                                .unwrap_or_else(|| path.to_string_lossy().into_owned())
                        ));
                        // 禁用 CPU 推理时，没有 DirectML 就直接拒绝。
                        if !allow_cpu && !crate::ort_env::directml_available() {
                            let error =
                                "已禁用 CPU 推理，而当前没有可用的 GPU 推理后端".to_string();
                            eprintln!("[ocr] 拒绝识别：{error}");
                            let _ = msg_tx.send(Msg::LoadFailed { token, error });
                            continue;
                        }
                        let need_load = match &engine {
                            None => true,
                            Some((loaded, loaded_cpu, _)) => {
                                *loaded != files || *loaded_cpu != allow_cpu
                            }
                        };
                        if need_load {
                            let _ = msg_tx.send(Msg::Progress {
                                token,
                                fraction: 0.05,
                                label: "加载模型".to_string(),
                            });
                            match OcrEngine::load(&files, allow_cpu) {
                                Ok(loaded) => engine = Some((files, allow_cpu, loaded)),
                                Err(err) => {
                                    eprintln!("[ocr] 加载模型失败: {err}");
                                    let _ = msg_tx.send(Msg::LoadFailed { token, error: err });
                                    continue;
                                }
                            }
                        }
                        let (tx, token) = (&msg_tx, token);
                        let result = engine
                            .as_mut()
                            .expect("引擎已加载")
                            .2
                            .recognize(&image, |fraction, label| {
                                let _ = tx.send(Msg::Progress {
                                    token,
                                    fraction,
                                    label: label.to_string(),
                                });
                            })
                            .map_err(|err| {
                                eprintln!("[ocr] 识别 {:?} 失败: {err}", path);
                                err
                            });
                        if let Ok(boxes) = &result {
                            eprintln!("[ocr] {:?} 识别到 {} 个文本区域", path, boxes.len());
                        }
                        let _ = msg_tx.send(Msg::Done { token, result });
                    }
                }
            }
        });
        Self {
            jobs: job_tx,
            msgs: msg_rx,
        }
    }

    /// 提交识别任务。
    pub fn recognize(
        &self,
        token: u64,
        path: PathBuf,
        image: RgbaImage,
        files: OcrFiles,
        allow_cpu: bool,
    ) {
        let _ = self.jobs.send(Job::Recognize {
            token,
            path,
            image,
            files,
            allow_cpu,
        });
    }
}
