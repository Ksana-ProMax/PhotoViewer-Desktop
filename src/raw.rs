//! 相机 RAW 解码：优先完整显影，显影失败时退回相机内嵌的预览图。

use std::path::Path;
use std::time::Instant;

use flashraw::{Backend, DecodeOptions, FlashRaw, OutputFormat, RawPixelData};
use image::RgbaImage;

/// 相机 RAW 的扩展名：目录浏览与打开对话框据此收录原始照片。
pub const RAW_EXTENSIONS: &[&str] = &[
    "arw", "srf", "sr2", "nef", "nrw", "cr2", "cr3", "dng", "raf", "rw2", "orf", "pef", "dcr",
    "mrw", "iiq", "3fr", "kdc", "erf", "mef", "mos", "ari", "x3f", "rwl",
];

/// 是否是相机 RAW 文件：按扩展名判断。
pub fn is_raw_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| RAW_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
}

/// 解码 RAW：完整显影优先，失败时用相机内嵌的预览图。
pub fn decode(path: &Path) -> Result<RgbaImage, String> {
    let raw = FlashRaw::open_path(path).map_err(|err| format!("无法打开 RAW 文件: {err}"))?;
    let meta = raw.metadata();
    eprintln!(
        "[raw] {} {}x{} 格式 {:?} 压缩 {:?}",
        meta.camera(),
        meta.width,
        meta.height,
        meta.format,
        meta.compression
    );
    let started = Instant::now();
    let frame = match raw.decode(DecodeOptions {
        backend: Backend::Auto,
        output: OutputFormat::Rgba8,
        ..Default::default()
    }) {
        Ok(frame) => frame,
        Err(err) => {
            eprintln!("[raw] 显影失败，改用内嵌预览: {err}");
            return decode_preview(&raw);
        }
    };
    for warning in frame.warnings() {
        eprintln!("[raw] 显影告警: {warning:?}");
    }
    let (width, height) = (frame.width, frame.height);
    eprintln!(
        "[raw] 显影完成 {width}x{height} 耗时 {:?}",
        started.elapsed()
    );
    match frame.data {
        RawPixelData::U8(buffer) => RgbaImage::from_raw(width, height, buffer)
            .ok_or_else(|| "RAW 显影结果尺寸异常".to_string()),
        _ => Err("RAW 显影结果不是 8 位数据".to_string()),
    }
}

/// 内嵌预览图：相机自己渲染的那张 JPEG，显影不可用时的兜底。
fn decode_preview(raw: &FlashRaw<'_>) -> Result<RgbaImage, String> {
    let Some(preview) = raw.preview() else {
        return Err("RAW 显影失败，且文件内没有可用的预览图".to_string());
    };
    let bytes = raw
        .preview_bytes(preview)
        .map_err(|err| format!("读取内嵌预览失败: {err}"))?;
    let image = image::load_from_memory(bytes).map_err(|err| format!("内嵌预览解码失败: {err}"))?;
    Ok(image.to_rgba8())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_raw_extensions() {
        assert!(is_raw_path(Path::new("a.ARW")));
        assert!(is_raw_path(Path::new("dir/a.nef")));
        assert!(is_raw_path(Path::new("a.dng")));
        assert!(!is_raw_path(Path::new("a.jpg")));
        assert!(!is_raw_path(Path::new("a")));
    }

    /// 用仓库里的索尼样张验证真实解码；样张不在时跳过。
    #[test]
    fn decodes_sony_arw_sample() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tools")
            .join("Sony - ILCE-7CM2 - 14bit (4_3).ARW");
        if !path.exists() {
            eprintln!("跳过：样张不存在 {}", path.display());
            return;
        }
        let image = decode(&path).expect("ARW 应能解码");
        assert!(
            image.width() >= 6000 && image.height() >= 4000,
            "显影尺寸异常: {}x{}",
            image.width(),
            image.height()
        );
    }
}
