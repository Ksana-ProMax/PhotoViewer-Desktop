//! 模型相关设置：模型文件路径、禁用 CPU 推理、清除缓存，以及推理被拒与模型报错的弹窗。

use super::*;
use super::widgets::{label_hit, window_frame};

use crate::model_paths::{ModelFile, ModelGroup, ModelPaths};

/// 设置窗口的分页。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum SettingsTab {
    General,
    Models,
}

impl SettingsTab {
    /// 全部分页，顺序即界面里的顺序。
    pub(super) const ALL: [SettingsTab; 2] = [SettingsTab::General, SettingsTab::Models];

    /// 界面显示名。
    pub(super) fn label(self) -> &'static str {
        match self {
            SettingsTab::General => "通用",
            SettingsTab::Models => "模型相关",
        }
    }
}

impl PhotoViewer {
    /// 当前生效的模型文件路径：默认位置套上用户覆盖。
    pub(super) fn model_paths(&self) -> ModelPaths {
        self.model_defaults.with_overrides(&self.settings.model_paths)
    }

    /// 是否允许 CPU 推理。
    pub(super) fn allow_cpu(&self) -> bool {
        !self.settings.no_cpu_inference
    }

    /// 禁用 CPU 推理而模型只能用 CPU 时：拒绝推理并弹窗告知用户。
    pub(super) fn refuse_cpu_inference(&mut self, what: &str) {
        let message = format!(
            "{what}当前只能使用 CPU 推理，而设置里已勾选「不使用 CPU 推理」，本次推理已拒绝。"
        );
        eprintln!("[cpu] 拒绝推理：{message}");
        self.cpu_refuse = Some(message);
    }

    /// 模型无法使用：弹窗与状态栏同时告知用户。
    pub(super) fn report_model_error(&mut self, error: String) {
        eprintln!("[model] 模型无法使用：{error}");
        self.status = Some(error.clone());
        self.model_error = Some(error);
    }

    /// 模型分页：禁用 CPU 推理开关与各模型文件的路径；query 非空时只画命中的项目。
    pub(super) fn model_settings_tab(&mut self, ui: &mut egui::Ui, query: &str) -> bool {
        let mut shown = false;
        let label = "不使用 CPU 推理";
        if label_hit(label, query) {
            shown = true;
            ui.checkbox(&mut self.settings.no_cpu_inference, label);
            ui.label(
                egui::RichText::new("勾选后，模型只能用 CPU 推理时程序会直接拒绝并弹窗告知。")
                    .small(),
            );
        }
        if query.is_empty() {
            ui.separator();
            egui::ScrollArea::vertical()
                .max_height(300.0)
                .show(ui, |ui| shown |= self.model_path_rows(ui, query));
        } else {
            // 搜索模式下由外层滚动区接管，不再套一层滚动。
            shown |= self.model_path_rows(ui, query);
        }
        shown
    }

    /// 各分组的模型文件路径行；query 非空时只画命中的文件，且不画分组抬头。
    fn model_path_rows(&mut self, ui: &mut egui::Ui, query: &str) -> bool {
        let mut shown = false;
        for group in ModelGroup::ALL {
            let files: Vec<ModelFile> = ModelFile::ALL
                .into_iter()
                .filter(|file| file.group() == group && label_hit(file.label(), query))
                .collect();
            if files.is_empty() {
                continue;
            }
            if query.is_empty() {
                ui.label(egui::RichText::new(group.label()).strong());
            }
            for file in files {
                self.model_path_row(ui, file);
                shown = true;
            }
            ui.add_space(4.0);
        }
        shown
    }

    /// 一个模型文件路径：可改的文本框、「浏览…」与恢复默认。
    fn model_path_row(&mut self, ui: &mut egui::Ui, file: ModelFile) {
        let default = self.model_defaults.get(file).to_path_buf();
        let overridden = self.settings.model_paths.contains_key(file.key());
        let mut text = self
            .settings
            .model_paths
            .get(file.key())
            .cloned()
            .unwrap_or_else(|| default.to_string_lossy().into_owned());
        ui.horizontal(|ui| {
            ui.label(file.label());
            let response = ui.add(
                egui::TextEdit::singleline(&mut text)
                    .desired_width(240.0)
                    .hint_text(default.to_string_lossy()),
            );
            if response.changed() {
                self.set_model_path(file, text.clone());
            }
            if ui.button("浏览…").clicked()
                && let Some(picked) = Self::pick_model_file(file)
            {
                self.set_model_path(file, picked);
            }
            if overridden && ui.button("默认").on_hover_text("恢复默认路径").clicked() {
                self.settings.model_paths.remove(file.key());
            }
        });
        // 路径不存在时先提示：真正报错发生在推理时。
        let effective = self.effective_model_path(file);
        if !effective.exists() {
            ui.colored_label(
                egui::Color32::from_rgb(230, 120, 110),
                format!("文件不存在：{}", effective.display()),
            );
        }
    }

    /// 某个模型文件当前生效的路径：用户覆盖优先，空白回退默认。
    fn effective_model_path(&self, file: ModelFile) -> PathBuf {
        self.settings
            .model_paths
            .get(file.key())
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| self.model_defaults.get(file).to_path_buf())
    }

    /// 写入路径覆盖：空白或与默认路径相同时视为未设置。
    fn set_model_path(&mut self, file: ModelFile, value: String) {
        let trimmed = value.trim().to_string();
        if trimmed.is_empty() || trimmed == self.model_defaults.get(file).to_string_lossy() {
            self.settings.model_paths.remove(file.key());
        } else {
            self.settings
                .model_paths
                .insert(file.key().to_string(), trimmed);
        }
    }

    /// 弹出系统文件选择框选一个模型文件。
    fn pick_model_file(file: ModelFile) -> Option<String> {
        let (name, extensions): (&str, &[&str]) = match file {
            ModelFile::OcrDict => ("字典", &["txt"]),
            ModelFile::EmbedTokenizer => ("JSON", &["json"]),
            ModelFile::VlmModel | ModelFile::VlmMmproj => ("GGUF", &["gguf"]),
            _ => ("ONNX", &["onnx"]),
        };
        rfd::FileDialog::new()
            .add_filter(name, extensions)
            .pick_file()
            .map(|path| path.to_string_lossy().into_owned())
    }

    /// 请求清除所有缓存：先统计张数，交给确认框。
    pub(super) fn request_clear_cache(&mut self) {
        if let Some(reason) = self.cache_clear_block_reason() {
            eprintln!("[cache] {reason}，暂不能清除缓存");
            self.status = Some(format!("{reason}，暂不能清除缓存"));
            return;
        }
        let count = self.embed_store_mut().map(|store| store.len()).unwrap_or(0);
        eprintln!("[cache] 请求清除缓存，当前 {count} 条记录");
        self.cache_clear_confirm = Some(count);
    }

    /// 清除缓存被挡住的原因：没有原因时返回 None。
    fn cache_clear_block_reason(&self) -> Option<&'static str> {
        if self.embed_running {
            return Some("正在计算向量");
        }
        if self.similar_running {
            return Some("正在搜索相似图片");
        }
        if self.ocr_running {
            return Some("识别进行中");
        }
        if self.vlm_running || self.vlm_loading {
            return Some("AI 推理进行中");
        }
        None
    }

    /// 清除 embedding 缓存文件，并重置内存里的记录库与检索结果。
    fn clear_embedding_cache(&mut self) {
        let outcome = match self.embed_store_mut() {
            Some(store) => store.clear(),
            None => Err("记录库未打开".to_string()),
        };
        match outcome {
            Ok(removed) => {
                self.similar_results.clear();
                self.similar_db_len = 0;
                self.similar_status = None;
                self.status = Some(format!("已清除 {removed} 张图片的向量缓存"));
                eprintln!("[cache] 缓存已清除，共 {removed} 条");
            }
            Err(err) => {
                eprintln!("[cache] 清除缓存失败：{err}");
                self.status = Some(err);
            }
        }
    }

    /// 清除缓存确认框：告知将清除多少张图片的缓存，确认后才删文件。
    pub(super) fn cache_clear_confirm_modal(&mut self, ctx: &egui::Context) {
        let Some(count) = self.cache_clear_confirm else {
            return;
        };
        let bg = self.settings.background;
        let mut cancel = false;
        let mut confirm = false;
        let response = egui::Modal::new(egui::Id::unique("cache_clear_confirm"))
            .frame(window_frame(ctx, bg))
            .show(ctx, |ui| {
                ui.label(format!("将清除 {count} 张图片的向量缓存。"));
                ui.label("清除后这些图片要重新计算向量，相似度查找也会失去已有数据。");
                ui.horizontal(|ui| {
                    if ui.button("取消").clicked() {
                        cancel = true;
                    }
                    if ui.button("确认清除").clicked() {
                        confirm = true;
                    }
                });
            });
        if confirm {
            self.cache_clear_confirm = None;
            self.clear_embedding_cache();
            return;
        }
        if cancel || response.should_close() {
            eprintln!("[cache] 已取消清除缓存");
            self.cache_clear_confirm = None;
        }
    }

    /// CPU 推理被拒的弹窗：告知用户原因。
    pub(super) fn cpu_refuse_modal(&mut self, ctx: &egui::Context) {
        let Some(message) = self.cpu_refuse.clone() else {
            return;
        };
        let bg = self.settings.background;
        let mut close = false;
        let response = egui::Modal::new(egui::Id::unique("cpu_refuse"))
            .frame(window_frame(ctx, bg))
            .show(ctx, |ui| {
                ui.label(egui::RichText::new("已拒绝推理").strong());
                ui.label(&message);
                ui.label("可以在「设置 → 模型相关」里取消勾选后再试。");
                if ui.button("知道了").clicked() {
                    close = true;
                }
            });
        if close || response.should_close() {
            self.cpu_refuse = None;
        }
    }

    /// 模型无法使用的弹窗：路径改错或文件缺失时在推理阶段报错。
    pub(super) fn model_error_modal(&mut self, ctx: &egui::Context) {
        let Some(message) = self.model_error.clone() else {
            return;
        };
        let bg = self.settings.background;
        let mut close = false;
        let response = egui::Modal::new(egui::Id::unique("model_error"))
            .frame(window_frame(ctx, bg))
            .show(ctx, |ui| {
                ui.label(egui::RichText::new("模型无法使用").strong());
                ui.label(&message);
                ui.label("请在「设置 → 模型相关」里检查模型文件路径。");
                if ui.button("知道了").clicked() {
                    close = true;
                }
            });
        if close || response.should_close() {
            self.model_error = None;
        }
    }
}
