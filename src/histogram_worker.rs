//! 直方图后台统计线程：大图遍历像素耗时可观，放到独立线程避免拖住界面。

use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};

use image::RgbaImage;

use crate::histogram::Histogram;

/// 发送给统计线程的任务。
pub enum Job {
    /// 统计指定图片的直方图。
    Compute {
        token: u64,
        /// 内容标识：(图片代号, 内容版本)，用于识别过期结果。
        key: (u64, u64),
        image: Arc<RgbaImage>,
    },
}

/// 统计线程回传的结果。
pub enum Msg {
    /// 统计完成。
    Done {
        token: u64,
        key: (u64, u64),
        histogram: Histogram,
    },
}

/// 后台直方图统计器：串行处理统计任务。
pub struct HistogramWorker {
    jobs: Sender<Job>,
    /// 后台线程回传的结果。
    pub msgs: Receiver<Msg>,
}

impl HistogramWorker {
    /// 启动统计线程。
    pub fn spawn() -> Self {
        let (job_tx, job_rx) = channel::<Job>();
        let (msg_tx, msg_rx) = channel::<Msg>();
        std::thread::spawn(move || {
            while let Ok(job) = job_rx.recv() {
                match job {
                    Job::Compute { token, key, image } => {
                        perf_scope!("直方图统计");
                        let histogram = Histogram::of_image(&image);
                        eprintln!(
                            "[hist] 统计完成，采样 {} 像素，峰值 {}",
                            histogram.total,
                            histogram.peak()
                        );
                        let _ = msg_tx.send(Msg::Done {
                            token,
                            key,
                            histogram,
                        });
                    }
                }
            }
        });
        Self {
            jobs: job_tx,
            msgs: msg_rx,
        }
    }

    /// 提交一次统计任务。
    pub fn compute(&self, token: u64, key: (u64, u64), image: Arc<RgbaImage>) {
        let _ = self.jobs.send(Job::Compute { token, key, image });
    }
}
