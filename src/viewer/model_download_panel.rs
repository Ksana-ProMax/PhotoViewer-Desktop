//! 模型文件缺失时的确认弹窗、下载进度与下载完成后的配置关联。

use super::widgets::window_frame;
use super::*;

use crate::model_download::{self, ModelDownloadWorker, Msg, RepoFile};
use crate::model_paths::ModelGroup;

/// 待确认的缺失模型下载：记下要提示的缺失文件与实际下载批次。
#[derive(Clone)]
pub(super) struct ModelDlConfirm {
    /// 缺失的文件：确认框里逐条列出。
    pub(super) missing: Vec<&'static RepoFile>,
    /// 下载批次：缺失文件加同组清单文件。
    pub(super) files: Vec<&'static RepoFile>,
}

/// 当前下载的进度。
#[derive(Clone, Default)]
pub(super) struct ModelDlProgress {
    /// 正在下载的文件相对路径。
    rel: String,
    /// 已下载字节数。
    downloaded: u64,
    /// 总字节数：服务端没给长度时为 None。
    total: Option<u64>,
}

/// 字节数转成 MB 的显示文本。
fn megabytes(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1024.0 / 1024.0)
}

impl PhotoViewer {
    /// 推理前的模型文件预检：缺文件时记下待确认状态并中止本次推理。
    ///
    /// 返回 true 表示模型文件齐全，可以继续推理。
    pub(super) fn ensure_models(&mut self, group: ModelGroup, what: &str) -> bool {
        eprintln!("[model-dl] 检查{what}需要的模型文件（{group:?}）");
        let paths = self.model_paths();
        let missing = model_download::missing_files(group, &paths);
        if missing.is_empty() {
            eprintln!("[model-dl] {what}的模型文件齐全");
            return true;
        }
        for file in &missing {
            eprintln!("[model-dl] {what}缺少模型文件 {}", file.rel);
        }
        // 同一时间只允许一个确认框：已有确认框或正在下载时不重复弹。
        if self.model_dl_confirm.is_some() || self.model_dl_worker.is_some() {
            eprintln!("[model-dl] 已有确认框或下载在进行，不重复弹窗");
            return false;
        }
        let files = model_download::download_set(group, &paths);
        self.model_dl_confirm = Some(ModelDlConfirm { missing, files });
        eprintln!("[model-dl] {what}已弹出缺失确认框");
        false
    }

    /// 缺失确认框：列出缺失的文件，确认后开始下载。
    pub(super) fn model_dl_confirm_modal(&mut self, ctx: &egui::Context) {
        let Some(confirm) = self.model_dl_confirm.clone() else {
            return;
        };
        let bg = self.settings.background;
        let mut cancel = false;
        let mut start = false;
        let response = egui::Modal::new(egui::Id::unique("model_dl_confirm"))
            .frame(window_frame(ctx, bg))
            .show(ctx, |ui| {
                ui.label(egui::RichText::new("缺少模型文件").strong());
                ui.label("以下模型文件缺失：");
                for file in &confirm.missing {
                    ui.label(format!("· {}", file.rel));
                }
                ui.label(
                    "是否从 ModelScope 下载？下载需要联网，文件会保存到程序旁边的 models 文件夹。",
                );
                ui.horizontal(|ui| {
                    if ui.button("取消").clicked() {
                        cancel = true;
                    }
                    if ui.button("下载").clicked() {
                        start = true;
                    }
                });
            });
        if start {
            self.model_dl_confirm = None;
            self.model_dl_start(confirm.files);
            return;
        }
        if cancel || response.should_close() {
            eprintln!("[model-dl] 用户取消下载");
            self.model_dl_confirm = None;
        }
    }

    /// 提交下载任务：后台线程串行下载，界面只收进度消息。
    pub(super) fn model_dl_start(&mut self, files: Vec<&'static RepoFile>) {
        let root = model_download::download_root();
        eprintln!(
            "[model-dl] 开始下载 {} 个文件到 {}",
            files.len(),
            root.display()
        );
        let worker = ModelDownloadWorker::spawn();
        worker.start(files.clone(), root);
        self.model_dl_worker = Some(worker);
        self.model_dl_job = files;
        self.model_dl_done.clear();
        self.model_dl_progress = ModelDlProgress::default();
        self.model_dl_failed = None;
        self.model_dl_canceled = false;
    }

    /// 收取下载线程的消息：进度、完成与收尾。
    pub(super) fn model_dl_poll(&mut self, ctx: &egui::Context) {
        loop {
            // 借用只在取消息的瞬间，拿到消息后立刻放开，避免与状态写入冲突。
            let msg = {
                let Some(worker) = &self.model_dl_worker else {
                    return;
                };
                worker.msgs.try_recv()
            };
            match msg {
                Ok(Msg::Progress {
                    rel,
                    downloaded,
                    total,
                }) => {
                    self.model_dl_progress = ModelDlProgress {
                        rel: rel.to_string(),
                        downloaded,
                        total,
                    };
                    ctx.request_repaint_after(POLL_INTERVAL);
                }
                Ok(Msg::FileDone { rel, path }) => {
                    eprintln!("[model-dl] 文件下载完成 {} -> {}", rel, path.display());
                    if let Some(file) = self.model_dl_job.iter().find(|file| file.rel == rel) {
                        self.model_dl_done.push(*file);
                    }
                    ctx.request_repaint();
                }
                Ok(Msg::Finished { result }) => {
                    self.model_dl_finish(result);
                    return;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => return,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    eprintln!("[model-dl] 下载线程已断开");
                    self.model_dl_finish(Err("下载线程已断开".to_string()));
                    return;
                }
            }
        }
    }

    /// 下载收尾：已完成的文件照样关联进配置，失败原因交给弹窗。
    fn model_dl_finish(&mut self, result: Result<(), String>) {
        let canceled = self.model_dl_canceled;
        self.model_dl_worker = None;
        match result {
            Ok(()) => {
                eprintln!("[model-dl] 全部文件下载完成");
                self.model_dl_failed = None;
                self.model_dl_associate();
            }
            Err(err) => {
                eprintln!("[model-dl] 下载失败：{err}");
                // 已经下载完的文件照样关联进配置，不要丢。
                self.model_dl_associate();
                if canceled {
                    eprintln!("[model-dl] 下载已被用户取消");
                    self.model_dl_failed = None;
                } else {
                    self.model_dl_failed = Some(err);
                }
            }
        }
    }

    /// 把下载完成的文件写进设置覆盖表，并重新解析默认路径。
    fn model_dl_associate(&mut self) {
        let root = model_download::download_root();
        let files = std::mem::take(&mut self.model_dl_done);
        let entries = model_download::config_entries(&files, &root);
        for (key, path) in &entries {
            eprintln!("[model-dl] 写入配置 {key} = {path}");
            self.settings.model_paths.insert(key.clone(), path.clone());
        }
        // 默认位置可能被新下载的清单文件改写，重新解析一次。
        self.model_defaults = ModelPaths::defaults();
        self.settings_dirty = true;
        if !entries.is_empty() {
            self.status = Some("模型文件已下载并关联到配置".to_string());
        }
    }

    /// 下载进度弹窗：显示当前文件与进度，取消时保留已下载的文件。
    pub(super) fn model_dl_progress_modal(&mut self, ctx: &egui::Context) {
        if self.model_dl_worker.is_none() && self.model_dl_failed.is_none() {
            return;
        }
        let bg = self.settings.background;
        let failed = self.model_dl_failed.clone();
        let progress = self.model_dl_progress.clone();
        let mut cancel = false;
        let mut close = false;
        let response = egui::Modal::new(egui::Id::unique("model_dl_progress"))
            .frame(window_frame(ctx, bg))
            .show(ctx, |ui| {
                if let Some(err) = &failed {
                    ui.label(format!("下载失败：{err}"));
                    if ui.button("关闭").clicked() {
                        close = true;
                    }
                    return;
                }
                ui.label(egui::RichText::new("正在下载模型文件").strong());
                ui.label(format!("文件：{}", progress.rel));
                match progress.total {
                    Some(total) => {
                        let ratio = if total == 0 {
                            0.0
                        } else {
                            (progress.downloaded as f32 / total as f32).clamp(0.0, 1.0)
                        };
                        ui.add(egui::ProgressBar::new(ratio).desired_width(280.0));
                        ui.label(format!(
                            "{} / {}",
                            megabytes(progress.downloaded),
                            megabytes(total)
                        ));
                    }
                    None => {
                        // 服务端没给总长度：用不确定进度条表示。
                        ui.add(
                            egui::ProgressBar::new(0.0)
                                .desired_width(280.0)
                                .animate(true),
                        );
                        ui.label(format!("已下载 {}", megabytes(progress.downloaded)));
                    }
                }
                if ui.button("取消").clicked() {
                    cancel = true;
                }
            });
        if cancel {
            eprintln!("[model-dl] 用户取消下载，已完成的文件保留");
            self.model_dl_canceled = true;
            if let Some(worker) = &self.model_dl_worker {
                worker.cancel();
            }
        }
        if close || (failed.is_some() && response.should_close()) {
            self.model_dl_failed = None;
        }
    }
}
