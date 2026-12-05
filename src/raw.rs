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

/// 解码图片为 RGBA：相机 RAW 走专用显影，其余交给 image crate。
///
/// 打开图片、算向量与搜索缩略图都走这里，三处对 RAW 的处理保持一致。
pub fn decode_rgba(path: &Path) -> Result<RgbaImage, String> {
    if is_raw_path(path) {
        return decode(path);
    }
    let reader = image::ImageReader::open(path)
        .map_err(|err| format!("无法打开文件: {err}"))?
        .with_guessed_format()
        .map_err(|err| format!("无法识别图片格式: {err}"))?;
    reader
        .decode()
        .map(|img| img.to_rgba8())
        .map_err(|err| format!("解码失败: {err}"))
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

    /// 统一解码：普通图片交给 image crate，RAW 走显影分支。
    #[test]
    fn decode_rgba_routes_raw_and_normal_images() {
        let dir = std::env::temp_dir().join("photo-viewer-raw-decode-rgba");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // 普通 PNG：正常解码。
        let png = dir.join("a.png");
        image::RgbaImage::new(8, 6).save(&png).unwrap();
        let decoded = decode_rgba(&png).expect("PNG 应能解码");
        assert_eq!((decoded.width(), decoded.height()), (8, 6));

        // 假的 RAW：应落到 RAW 分支并报 RAW 错误，而不是 image crate 的格式错误。
        let fake = dir.join("fake.ARW");
        std::fs::write(&fake, b"not-a-raw").unwrap();
        let err = decode_rgba(&fake).unwrap_err();
        assert!(err.contains("RAW"), "RAW 文件应走 RAW 分支：{err}");

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
