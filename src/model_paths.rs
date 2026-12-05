//! 模型文件路径：默认位置解析、用户覆盖与按引擎分组的文件清单。
//!
//! 引擎只接收这里解析出的路径，不再自己拼文件名或读清单决定用哪个文件。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::model_layout::{EMBED_SUBDIR, OCR_SUBDIR, VLM_SUBDIR};

/// 向量模型清单文件名。
const EMBED_MANIFEST: &str = "manifest.json";
/// AI 对话模型清单文件名。
const VLM_MANIFEST: &str = "vlm_manifest.json";
/// 向量模型各塔的内置默认文件名。
const EMBED_FALLBACK: [&str; 4] = [
    "vision_fp16.onnx",
    "vision_fp16.onnx",
    "text_fp16.onnx",
    "text_fp16.onnx",
];
/// AI 对话模型与视觉投影的内置默认文件名。
const VLM_FALLBACK: [&str; 2] = ["LFM2.5-VL-450M-Q4_K_M.gguf", "mmproj-LFM2.5-VL-450m-F16.gguf"];

/// 模型分组：设置界面按组分区展示。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ModelGroup {
    Ocr,
    Embed,
    Vlm,
}

impl ModelGroup {
    /// 全部分组，顺序即设置界面里的顺序。
    pub const ALL: [ModelGroup; 3] = [ModelGroup::Ocr, ModelGroup::Embed, ModelGroup::Vlm];

    /// 界面显示名。
    pub fn label(self) -> &'static str {
        match self {
            ModelGroup::Ocr => "OCR 识别",
            ModelGroup::Embed => "向量（SigLIP2）",
            ModelGroup::Vlm => "AI 对话",
        }
    }
}

/// 可单独配置路径的模型文件。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ModelFile {
    OcrDet,
    OcrRec,
    OcrDict,
    EmbedVisionGpu,
    EmbedVisionCpu,
    EmbedTextGpu,
    EmbedTextCpu,
    EmbedTokenizer,
    VlmModel,
    VlmMmproj,
}

impl ModelFile {
    /// 全部模型文件，顺序即设置界面里的顺序。
    pub const ALL: [ModelFile; 10] = [
        ModelFile::OcrDet,
        ModelFile::OcrRec,
        ModelFile::OcrDict,
        ModelFile::EmbedVisionGpu,
        ModelFile::EmbedVisionCpu,
        ModelFile::EmbedTextGpu,
        ModelFile::EmbedTextCpu,
        ModelFile::EmbedTokenizer,
        ModelFile::VlmModel,
        ModelFile::VlmMmproj,
    ];

    /// 存档与覆盖表使用的键。
    pub fn key(self) -> &'static str {
        match self {
            ModelFile::OcrDet => "ocr.det",
            ModelFile::OcrRec => "ocr.rec",
            ModelFile::OcrDict => "ocr.dict",
            ModelFile::EmbedVisionGpu => "embed.vision_gpu",
            ModelFile::EmbedVisionCpu => "embed.vision_cpu",
            ModelFile::EmbedTextGpu => "embed.text_gpu",
            ModelFile::EmbedTextCpu => "embed.text_cpu",
            ModelFile::EmbedTokenizer => "embed.tokenizer",
            ModelFile::VlmModel => "vlm.model",
            ModelFile::VlmMmproj => "vlm.mmproj",
        }
    }

    /// 设置界面里的显示名。
    pub fn label(self) -> &'static str {
        match self {
            ModelFile::OcrDet => "检测模型 det.onnx",
            ModelFile::OcrRec => "识别模型 rec.onnx",
            ModelFile::OcrDict => "字符字典 dict.txt",
            ModelFile::EmbedVisionGpu => "视觉塔（GPU 变体）",
            ModelFile::EmbedVisionCpu => "视觉塔（CPU 变体）",
            ModelFile::EmbedTextGpu => "文本塔（GPU 变体）",
            ModelFile::EmbedTextCpu => "文本塔（CPU 变体）",
            ModelFile::EmbedTokenizer => "分词器 tokenizer.json",
            ModelFile::VlmModel => "语言模型 gguf",
            ModelFile::VlmMmproj => "视觉投影 mmproj",
        }
    }

    /// 所属分组。
    pub fn group(self) -> ModelGroup {
        match self {
            ModelFile::OcrDet | ModelFile::OcrRec | ModelFile::OcrDict => ModelGroup::Ocr,
            ModelFile::EmbedVisionGpu
            | ModelFile::EmbedVisionCpu
            | ModelFile::EmbedTextGpu
            | ModelFile::EmbedTextCpu
            | ModelFile::EmbedTokenizer => ModelGroup::Embed,
            ModelFile::VlmModel | ModelFile::VlmMmproj => ModelGroup::Vlm,
        }
    }
}

/// OCR 引擎需要的三个文件。
#[derive(Clone, Debug, PartialEq)]
pub struct OcrFiles {
    /// 检测模型。
    pub det: PathBuf,
    /// 识别模型。
    pub rec: PathBuf,
    /// 字符字典。
    pub dict: PathBuf,
}

/// 向量引擎需要的五个文件。
#[derive(Clone, Debug, PartialEq)]
pub struct EmbedFiles {
    /// 视觉塔的 GPU 变体。
    pub vision_gpu: PathBuf,
    /// 视觉塔的 CPU 变体。
    pub vision_cpu: PathBuf,
    /// 文本塔的 GPU 变体。
    pub text_gpu: PathBuf,
    /// 文本塔的 CPU 变体。
    pub text_cpu: PathBuf,
    /// 分词器。
    pub tokenizer: PathBuf,
}

/// AI 对话引擎需要的两个文件与解码参数所在的目录。
#[derive(Clone, Debug, PartialEq)]
pub struct VlmFiles {
    /// 语言模型。
    pub model: PathBuf,
    /// 视觉投影。
    pub mmproj: PathBuf,
    /// 解码参数清单所在目录。
    pub manifest_dir: PathBuf,
}

/// 解析后的模型文件路径：用户覆盖优先，未设置时用默认位置。
#[derive(Clone, Debug, PartialEq)]
pub struct ModelPaths {
    /// 键为 [`ModelFile::key`]。
    paths: BTreeMap<&'static str, PathBuf>,
    /// 默认的 AI 对话清单目录。
    vlm_dir: PathBuf,
}

impl ModelPaths {
    /// 按默认位置解析全部模型文件（读两个清单决定文件名）。
    pub fn defaults() -> Self {
        let ocr_dir = default_ocr_dir();
        let embed_dir = default_embed_dir();
        let vlm_dir = default_vlm_dir();
        let [vision_gpu, vision_cpu, text_gpu, text_cpu] = embed_manifest_names(&embed_dir);
        let [vlm_model, vlm_mmproj] = vlm_manifest_names(&vlm_dir);
        let mut paths = BTreeMap::new();
        for (file, path) in [
            (ModelFile::OcrDet, ocr_dir.join("det.onnx")),
            (ModelFile::OcrRec, ocr_dir.join("rec.onnx")),
            (ModelFile::OcrDict, ocr_dir.join("dict.txt")),
            (ModelFile::EmbedVisionGpu, embed_dir.join(vision_gpu)),
            (ModelFile::EmbedVisionCpu, embed_dir.join(vision_cpu)),
            (ModelFile::EmbedTextGpu, embed_dir.join(text_gpu)),
            (ModelFile::EmbedTextCpu, embed_dir.join(text_cpu)),
            (ModelFile::EmbedTokenizer, embed_dir.join("tokenizer.json")),
            (ModelFile::VlmModel, vlm_dir.join(vlm_model)),
            (ModelFile::VlmMmproj, vlm_dir.join(vlm_mmproj)),
        ] {
            paths.insert(file.key(), path);
        }
        Self { paths, vlm_dir }
    }

    /// 在默认路径上套用用户覆盖：空白视为未设置，未知键忽略。
    pub fn with_overrides(&self, overrides: &BTreeMap<String, String>) -> Self {
        let mut next = self.clone();
        for file in ModelFile::ALL {
            let Some(value) = overrides.get(file.key()) else {
                continue;
            };
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                next.paths.insert(file.key(), PathBuf::from(trimmed));
            }
        }
        next
    }

    /// 取某个文件的路径。
    pub fn get(&self, file: ModelFile) -> &Path {
        self.paths
            .get(file.key())
            .map(PathBuf::as_path)
            .unwrap_or_else(|| Path::new(""))
    }

    /// OCR 的三个文件。
    pub fn ocr(&self) -> OcrFiles {
        OcrFiles {
            det: self.get(ModelFile::OcrDet).to_path_buf(),
            rec: self.get(ModelFile::OcrRec).to_path_buf(),
            dict: self.get(ModelFile::OcrDict).to_path_buf(),
        }
    }

    /// 向量模型的五个文件。
    pub fn embed(&self) -> EmbedFiles {
        EmbedFiles {
            vision_gpu: self.get(ModelFile::EmbedVisionGpu).to_path_buf(),
            vision_cpu: self.get(ModelFile::EmbedVisionCpu).to_path_buf(),
            text_gpu: self.get(ModelFile::EmbedTextGpu).to_path_buf(),
            text_cpu: self.get(ModelFile::EmbedTextCpu).to_path_buf(),
            tokenizer: self.get(ModelFile::EmbedTokenizer).to_path_buf(),
        }
    }

    /// AI 对话模型的两个文件：清单目录优先取模型所在目录。
    pub fn vlm(&self) -> VlmFiles {
        let model = self.get(ModelFile::VlmModel).to_path_buf();
        let manifest_dir = model
            .parent()
            .filter(|dir| dir.join(VLM_MANIFEST).exists())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| self.vlm_dir.clone());
        VlmFiles {
            model,
            mmproj: self.get(ModelFile::VlmMmproj).to_path_buf(),
            manifest_dir,
        }
    }
}

/// 候选 models 目录：exe 同级 → exe 上两级（target/release → 仓库根）→ 当前目录。
fn candidate_dirs() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        candidates.push(dir.join("models"));
        if let Some(root) = dir.parent().and_then(|parent| parent.parent()) {
            candidates.push(root.join("models"));
        }
    }
    candidates.push(PathBuf::from("models"));
    candidates
}

/// OCR 模型目录：首个含 paddleocr/det.onnx 的候选目录下的子目录。
pub fn default_ocr_dir() -> PathBuf {
    models_root(&[OCR_SUBDIR, "det.onnx"]).join(OCR_SUBDIR)
}

/// 向量模型目录：首个含 siglip2-large-patch16-384/vision_fp16.onnx 的候选目录下的子目录。
pub fn default_embed_dir() -> PathBuf {
    models_root(&[EMBED_SUBDIR, EMBED_FALLBACK[0]]).join(EMBED_SUBDIR)
}

/// AI 对话模型目录：首个含 LFM2.5-VL/默认 gguf 的候选目录下的子目录。
pub fn default_vlm_dir() -> PathBuf {
    models_root(&[VLM_SUBDIR, VLM_FALLBACK[0]]).join(VLM_SUBDIR)
}

/// 首个含指定相对路径的候选 models 目录，全都没有时回退到当前目录下的 models。
fn models_root(probe: &[&str]) -> PathBuf {
    let probe: PathBuf = probe.iter().collect();
    candidate_dirs()
        .into_iter()
        .find(|dir| dir.join(&probe).exists())
        .unwrap_or_else(|| PathBuf::from("models"))
}

/// 向量模型各塔的 GPU / CPU 变体文件名：读清单，缺失时用内置默认名。
fn embed_manifest_names(dir: &Path) -> [String; 4] {
    let fallback = || EMBED_FALLBACK.map(str::to_string);
    let Ok(text) = std::fs::read_to_string(dir.join(EMBED_MANIFEST)) else {
        return fallback();
    };
    let Ok(json) = serde_json::from_str::<Value>(&text) else {
        return fallback();
    };
    let runtime = &json["runtime"];
    let pick = |backend: &str, tower: &str, default: &str| -> String {
        runtime[backend][tower].as_str().unwrap_or(default).to_string()
    };
    [
        pick("gpu", "vision", EMBED_FALLBACK[0]),
        pick("cpu", "vision", EMBED_FALLBACK[1]),
        pick("gpu", "text", EMBED_FALLBACK[2]),
        pick("cpu", "text", EMBED_FALLBACK[3]),
    ]
}

/// AI 对话模型与视觉投影的文件名：读清单，缺失时用内置默认名。
fn vlm_manifest_names(dir: &Path) -> [String; 2] {
    let fallback = || VLM_FALLBACK.map(str::to_string);
    let Ok(text) = std::fs::read_to_string(dir.join(VLM_MANIFEST)) else {
        return fallback();
    };
    let Ok(json) = serde_json::from_str::<Value>(&text) else {
        return fallback();
    };
    let name_of = |value: &Value, default: &str| -> String {
        value
            .as_str()
            .and_then(|raw| Path::new(raw).file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| default.to_string())
    };
    [
        name_of(&json["model"]["file"], VLM_FALLBACK[0]),
        name_of(&json["mmproj"]["file"], VLM_FALLBACK[1]),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 键必须两两不同，否则覆盖表会互相串。
    #[test]
    fn keys_are_unique() {
        let mut keys: Vec<&str> = ModelFile::ALL.iter().map(|file| file.key()).collect();
        keys.sort_unstable();
        let unique = keys.len();
        keys.dedup();
        assert_eq!(keys.len(), unique, "模型文件键不应重复");
    }

    /// 每个分组至少有一个文件，且每个文件都归属已知分组。
    #[test]
    fn every_group_has_files() {
        for group in ModelGroup::ALL {
            assert!(
                ModelFile::ALL.iter().any(|file| file.group() == group),
                "分组 {group:?} 应至少有一个模型文件"
            );
        }
    }

    /// 默认解析必须给每个文件都算出路径。
    #[test]
    fn defaults_cover_every_file() {
        let paths = ModelPaths::defaults();
        for file in ModelFile::ALL {
            assert!(
                !paths.get(file).as_os_str().is_empty(),
                "{} 应有默认路径",
                file.key()
            );
        }
    }

    /// 覆盖优先于默认路径，空白覆盖视为未设置，未知键忽略。
    #[test]
    fn overrides_replace_defaults() {
        let base = ModelPaths::defaults();
        let mut overrides = BTreeMap::new();
        overrides.insert("ocr.det".to_string(), "D:/models/my_det.onnx".to_string());
        overrides.insert("ocr.rec".to_string(), "   ".to_string());
        overrides.insert("不存在的键".to_string(), "D:/ignored".to_string());
        let merged = base.with_overrides(&overrides);
        assert_eq!(
            merged.get(ModelFile::OcrDet),
            Path::new("D:/models/my_det.onnx")
        );
        assert_eq!(merged.get(ModelFile::OcrRec), base.get(ModelFile::OcrRec));
        assert_eq!(merged.get(ModelFile::OcrDict), base.get(ModelFile::OcrDict));
    }

    /// 分组后的文件清单应与逐个取路径的结果一致。
    #[test]
    fn grouped_files_match_single_lookup() {
        let paths = ModelPaths::defaults();
        let ocr = paths.ocr();
        assert_eq!(ocr.det, paths.get(ModelFile::OcrDet));
        assert_eq!(ocr.rec, paths.get(ModelFile::OcrRec));
        assert_eq!(ocr.dict, paths.get(ModelFile::OcrDict));
        let embed = paths.embed();
        assert_eq!(embed.vision_gpu, paths.get(ModelFile::EmbedVisionGpu));
        assert_eq!(embed.vision_cpu, paths.get(ModelFile::EmbedVisionCpu));
        assert_eq!(embed.text_gpu, paths.get(ModelFile::EmbedTextGpu));
        assert_eq!(embed.text_cpu, paths.get(ModelFile::EmbedTextCpu));
        assert_eq!(embed.tokenizer, paths.get(ModelFile::EmbedTokenizer));
        let vlm = paths.vlm();
        assert_eq!(vlm.model, paths.get(ModelFile::VlmModel));
        assert_eq!(vlm.mmproj, paths.get(ModelFile::VlmMmproj));
    }
}
