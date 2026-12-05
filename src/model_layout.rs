//! 模型目录布局：models/ 下按模型分子目录，build.rs 与运行时共用同一份名字。

/// OCR（PaddleOCR PP-OCRv5）子目录名。
pub const OCR_SUBDIR: &str = "paddleocr";
/// AI 对话（LFM2.5-VL）子目录名。
pub const VLM_SUBDIR: &str = "LFM2.5-VL";
/// 向量（SigLIP2）子目录名：运行时 ONNX 与转换源模型同目录。
pub const EMBED_SUBDIR: &str = "siglip2-large-patch16-384";
