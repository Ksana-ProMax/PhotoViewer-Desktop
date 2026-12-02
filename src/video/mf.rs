//! Media Foundation 解码后端：把视频文件解成 RGBA 帧。
//! 只负责单帧解码与像素格式转换，播放节奏由上层模块控制。

use std::path::Path;
use std::sync::{Mutex, Once};

use image::RgbaImage;
use windows::core::{Interface, GUID, PCWSTR};
use windows::Win32::Media::MediaFoundation::{
    IMFAttributes, IMFMediaType, IMFSourceReader, MFCreateAttributes, MFCreateMediaType,
    MFCreateSourceReaderFromURL, MFStartup, MF_MT_ALL_SAMPLES_INDEPENDENT, MF_MT_DEFAULT_STRIDE,
    MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF_PD_DURATION,
    MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, MF_SOURCE_READER_MEDIASOURCE,
    MF_SOURCE_READERF_ENDOFSTREAM, MF_VERSION, MFSTARTUP_LITE, MFMediaType_Video,
    MFVideoFormat_I420, MFVideoFormat_NV12, MFVideoFormat_RGB32,
};
use windows::Win32::System::Com::StructuredStorage::{
    PropVariantClear, PROPVARIANT, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
use windows::Win32::System::Variant::{VT_I4, VT_I8, VT_UI4, VT_UI8};

/// COM 初始化守卫：线程结束时自动反初始化。
pub struct ComGuard;

impl Drop for ComGuard {
    fn drop(&mut self) {
        // 与 CoInitializeEx 成对调用，即使返回 S_FALSE 也需要反初始化。
        unsafe { CoUninitialize() };
    }
}

/// 在当前线程初始化 COM；Media Foundation 是 COM 组件，必须先初始化。
pub fn init_com() -> Result<ComGuard, String> {
    let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    if hr.is_err() {
        return Err(format!("COM 初始化失败: {hr:?}"));
    }
    Ok(ComGuard)
}

/// 帧的像素格式：决定 MF 输出缓冲的内存布局。
#[derive(Clone, Copy, PartialEq, Debug)]
enum PixelFormat {
    /// 32 位 RGB，内存字节序为 B、G、R、X（等价 D3DFMT_X8R8G8B8）。
    Rgb32,
    /// NV12：Y 平面 + 交织 UV 平面。
    Nv12,
    /// I420：Y、U、V 三个平面。
    I420,
}

/// 视频元信息。
pub struct MediaInfo {
    /// 总时长（秒）。
    pub duration: f64,
    /// 宽度（像素）。
    pub width: u32,
    /// 高度（像素）。
    pub height: u32,
}

/// 帧长边上限：超过则等比缩小，避免 UI 每帧上传 4K 数据。
pub const MAX_FRAME_EDGE: u32 = 1920;

/// 等比缩到长边不超过上限的目标尺寸。
pub fn capped_size(width: u32, height: u32) -> (u32, u32) {
    let longest = width.max(height);
    if longest <= MAX_FRAME_EDGE {
        return (width, height);
    }
    let scale = MAX_FRAME_EDGE as f32 / longest as f32;
    (
        ((width as f32 * scale).round() as u32).max(1),
        ((height as f32 * scale).round() as u32).max(1),
    )
}

/// 把 MF 的 BGRX 缓冲转成 RGBA 图像：整帧复制后原地交换 R、B 通道。
pub fn bgra_to_rgba(data: &[u8], width: u32, height: u32) -> Option<RgbaImage> {
    let need = width as usize * height as usize * 4;
    if data.len() < need {
        return None;
    }
    let mut buffer = data[..need].to_vec();
    for pixel in buffer.chunks_exact_mut(4) {
        pixel.swap(0, 2);
        pixel[3] = 255;
    }
    RgbaImage::from_raw(width, height, buffer)
}

/// 盒式平均缩小：每个目标像素取对应源区域的平均值，缩放才不会出锯齿。
pub fn downscale(src: &RgbaImage, dst_w: u32, dst_h: u32) -> RgbaImage {
    let (src_w, src_h) = (src.width(), src.height());
    let mut dst = RgbaImage::new(dst_w, dst_h);
    let source = src.as_raw();
    let pixels = dst.as_mut();
    let x_ratio = src_w as f32 / dst_w as f32;
    let y_ratio = src_h as f32 / dst_h as f32;
    for oy in 0..dst_h {
        let y0 = (oy as f32 * y_ratio).floor() as u32;
        let y1 = (((oy + 1) as f32 * y_ratio).ceil() as u32).min(src_h).max(y0 + 1);
        for ox in 0..dst_w {
            let x0 = (ox as f32 * x_ratio).floor() as u32;
            let x1 = (((ox + 1) as f32 * x_ratio).ceil() as u32).min(src_w).max(x0 + 1);
            let mut sum = [0u32; 4];
            let mut count = 0u32;
            for sy in y0..y1 {
                for sx in x0..x1 {
                    let index = ((sy * src_w + sx) * 4) as usize;
                    for channel in 0..4 {
                        sum[channel] += source[index + channel] as u32;
                    }
                    count += 1;
                }
            }
            let target = ((oy * dst_w + ox) * 4) as usize;
            for channel in 0..4 {
                pixels[target + channel] = (sum[channel] / count) as u8;
            }
        }
    }
    dst
}

/// 解出的一帧。
pub struct Frame {
    /// 呈现时间戳（秒）。
    pub pts: f64,
    /// 像素数据。
    pub image: RgbaImage,
}

/// 解码器：持有 source reader 与已协商好的输出格式。
pub struct Decoder {
    reader: IMFSourceReader,
    stream: u32,
    format: PixelFormat,
    /// 媒体类型里的显示宽度。
    width: u32,
    /// 媒体类型里的显示高度。
    height: u32,
    duration: f64,
    /// 是否已经打印过实际帧尺寸。
    logged_geometry: bool,
}

impl Decoder {
    /// 打开视频文件并协商解码输出格式。
    pub fn open(path: &Path) -> Result<Self, String> {
        startup()?;

        let url = file_url(path);
        let url_wide = wide(&url);
        // 打开时请求视频处理器，负责把解码输出转成 RGB32。
        let mut attrs: Option<IMFAttributes> = None;
        unsafe { MFCreateAttributes(&mut attrs, 0) }
            .map_err(|e| format!("创建 MF 属性失败: {e:?}"))?;
        let attrs = attrs.ok_or_else(|| "创建 MF 属性失败".to_string())?;
        unsafe { attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1) }.ok();

        let reader = unsafe { MFCreateSourceReaderFromURL(PCWSTR(url_wide.as_ptr()), &attrs) }
            .map_err(|e| format!("打开视频失败({url}): {e:?}"))?;

        let stream = (0..8u32)
            .find(|&index| is_video_stream(&reader, index))
            .ok_or_else(|| "文件里没有视频流".to_string())?;

        let native = unsafe { reader.GetNativeMediaType(stream, 0) }
            .map_err(|e| format!("读取媒体类型失败: {e:?}"))?;
        let native_attrs = native
            .cast::<IMFAttributes>()
            .map_err(|e| format!("读取媒体属性失败: {e:?}"))?;
        let frame_size = unsafe { native_attrs.GetUINT64(&MF_MT_FRAME_SIZE) }.unwrap_or(0);
        let (width, height) = ((frame_size >> 32) as u32, frame_size as u32);
        if width == 0 || height == 0 {
            return Err("无法确定视频分辨率".to_string());
        }
        let frame_rate = unsafe { native_attrs.GetUINT64(&MF_MT_FRAME_RATE) }.unwrap_or(0);

        let format = negotiate_format(&reader, stream, frame_size, frame_rate)?;
        let current = unsafe { reader.GetCurrentMediaType(stream) }
            .map_err(|e| format!("读取当前媒体类型失败: {e:?}"))?;
        let current_attrs = current
            .cast::<IMFAttributes>()
            .map_err(|e| format!("读取当前媒体属性失败: {e:?}"))?;
        let stride = unsafe { current_attrs.GetUINT32(&MF_MT_DEFAULT_STRIDE) }
            .unwrap_or(width * 4);

        let duration = read_duration(&reader);
        eprintln!(
            "[video] 解码器就绪: {width}x{height}, 时长 {duration:.2}s, 格式 {format:?}, 跨度 {stride}"
        );

        Ok(Self {
            reader,
            stream,
            format,
            width,
            height,
            duration,
            logged_geometry: false,
        })
    }

    /// 视频元信息。
    pub fn info(&self) -> MediaInfo {
        MediaInfo {
            duration: self.duration,
            width: self.width,
            height: self.height,
        }
    }

    /// 读取下一帧；返回 None 表示流已结束。
    pub fn read_frame(&mut self) -> Result<Option<Frame>, String> {
        let mut flags: u32 = 0;
        let mut timestamp: i64 = 0;
        let mut sample = None;
        unsafe {
            self.reader
                .ReadSample(self.stream, 0, None, Some(&mut flags), Some(&mut timestamp), Some(&mut sample))
        }
        .map_err(|e| format!("读取样本失败: {e:?}"))?;

        if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
            return Ok(None);
        }
        // 时间戳缺失或流跳跃（stream tick）时没有像素可用。
        let Some(sample) = sample else {
            return Ok(None);
        };

        let buffer = unsafe { sample.ConvertToContiguousBuffer() }
            .map_err(|e| format!("取连续缓冲区失败: {e:?}"))?;
        let mut pointer: *mut u8 = std::ptr::null_mut();
        let mut max_length: u32 = 0;
        let mut current_length: u32 = 0;
        unsafe { buffer.Lock(&mut pointer, Some(&mut max_length), Some(&mut current_length)) }
            .map_err(|e| format!("锁定缓冲区失败: {e:?}"))?;
        // 解锁后 MF 内存可能被回收，先复制出来。
        let data = if pointer.is_null() {
            Vec::new()
        } else {
            unsafe { std::slice::from_raw_parts(pointer, current_length as usize) }.to_vec()
        };
        unsafe {
            let _ = buffer.Unlock();
        }

        let image = self.to_image(&data)?;
        Ok(Some(Frame {
            pts: timestamp as f64 / 1e7,
            image,
        }))
    }

    /// 跳转到指定秒数。
    pub fn seek(&mut self, seconds: f64) -> Result<(), String> {
        let position = (seconds * 1e7).round() as i64;
        let variant = prop_i64(position);
        // GUID_NULL 表示时间单位是 100 纳秒，位置值必须是 VT_I8。
        unsafe { self.reader.SetCurrentPosition(&GUID::zeroed(), &variant) }
            .map_err(|e| format!("跳转失败: {e:?}"))?;
        unsafe { let _ = self.reader.Flush(self.stream); }
        Ok(())
    }

    /// 把 MF 缓冲转成 RGBA 图像。
    fn to_image(&mut self, data: &[u8]) -> Result<RgbaImage, String> {
        let (width, height) = resolve_frame_size(data.len(), self.width, self.height, self.format)
            .ok_or_else(|| "无法确定帧的实际尺寸".to_string())?;
        // 长边超过上限时等比缩小：比例必须保持，否则画面会被压扁。
        let (target_w, target_h) = capped_size(width, height);
        if !self.logged_geometry {
            self.logged_geometry = true;
            eprintln!(
                "[video] 帧实际尺寸 {width}x{height}，媒体类型显示尺寸 {}x{}",
                self.width, self.height
            );
            if (target_w, target_h) != (width, height) {
                eprintln!("[video] 帧缩小到 {target_w}x{target_h}（保持比例）");
            }
        }
        let image = match self.format {
            PixelFormat::Rgb32 => bgra_to_rgba(data, width, height)
                .ok_or_else(|| "RGB32 帧数据长度不足".to_string())?,
            PixelFormat::Nv12 => self.yuv_to_rgba(data, width, height, YuvLayout::Nv12)?,
            PixelFormat::I420 => self.yuv_to_rgba(data, width, height, YuvLayout::I420)?,
        };
        if target_w == width && target_h == height {
            return Ok(image);
        }
        Ok(downscale(&image, target_w, target_h))
    }

    /// YUV 帧转 RGBA：NV12 与 I420 的平面排布不同。
    fn yuv_to_rgba(
        &self,
        data: &[u8],
        width: u32,
        height: u32,
        layout: YuvLayout,
    ) -> Result<RgbaImage, String> {
        let width = width as usize;
        let height = height as usize;
        let mut image = RgbaImage::new(width as u32, height as u32);
        let pixels = image.as_mut();
        match layout {
            YuvLayout::Nv12 => {
                let luma_size = width * height;
                let chroma_stride = width;
                if data.len() < luma_size + chroma_stride * (height / 2) {
                    return Err("NV12 帧数据长度不足".to_string());
                }
                for y in 0..height {
                    for x in 0..width {
                        let luma = data[y * width + x] as i32;
                        let chroma = luma_size + (y / 2) * chroma_stride + (x / 2) * 2;
                        let (r, g, b) = yuv_to_rgb(luma, data[chroma], data[chroma + 1]);
                        let target = (y * width + x) * 4;
                        pixels[target] = r;
                        pixels[target + 1] = g;
                        pixels[target + 2] = b;
                        pixels[target + 3] = 255;
                    }
                }
            }
            YuvLayout::I420 => {
                let luma_size = width * height;
                let chroma_stride = (width + 1) / 2;
                let chroma_size = chroma_stride * (height / 2);
                if data.len() < luma_size + chroma_size * 2 {
                    return Err("I420 帧数据长度不足".to_string());
                }
                let u_plane = luma_size;
                let v_plane = u_plane + chroma_size;
                for y in 0..height {
                    for x in 0..width {
                        let luma = data[y * width + x] as i32;
                        let chroma = (y / 2) * chroma_stride + (x / 2);
                        let (r, g, b) = yuv_to_rgb(
                            luma,
                            data[u_plane + chroma],
                            data[v_plane + chroma],
                        );
                        let target = (y * width + x) * 4;
                        pixels[target] = r;
                        pixels[target + 1] = g;
                        pixels[target + 2] = b;
                        pixels[target + 3] = 255;
                    }
                }
            }
        }
        Ok(image)
    }
}

/// YUV 帧的平面排布。
enum YuvLayout {
    Nv12,
    I420,
}

/// MF 进程级初始化，整个进程只做一次。
fn startup() -> Result<(), String> {
    static START: Once = Once::new();
    static RESULT: Mutex<Option<Result<(), String>>> = Mutex::new(None);
    START.call_once(|| {
        let result = unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE) }
            .map_err(|e| format!("MFStartup 失败: {e:?}"));
        *RESULT.lock().unwrap() = Some(result);
    });
    RESULT.lock().unwrap().clone().unwrap_or(Ok(()))
}

/// 判断某个流是不是视频流。
fn is_video_stream(reader: &IMFSourceReader, index: u32) -> bool {
    let Ok(native) = (unsafe { reader.GetNativeMediaType(index, 0) }) else {
        return false;
    };
    let Ok(attrs) = native.cast::<IMFAttributes>() else {
        return false;
    };
    unsafe { attrs.GetGUID(&MF_MT_MAJOR_TYPE) }
        .map(|major| major == MFMediaType_Video)
        .unwrap_or(false)
}

/// 依次尝试 RGB32、NV12、I420，直到解码器接受输出类型。
fn negotiate_format(
    reader: &IMFSourceReader,
    stream: u32,
    frame_size: u64,
    frame_rate: u64,
) -> Result<PixelFormat, String> {
    let candidates = [
        (PixelFormat::Rgb32, MFVideoFormat_RGB32),
        (PixelFormat::Nv12, MFVideoFormat_NV12),
        (PixelFormat::I420, MFVideoFormat_I420),
    ];
    for (format, subtype) in candidates {
        let media_type = build_output_type(subtype, frame_size, frame_rate)?;
        match unsafe { reader.SetCurrentMediaType(stream, None, &media_type) } {
            Ok(()) => return Ok(format),
            Err(e) => eprintln!("[video] 输出类型不被接受({subtype:?}): {e:?}"),
        }
    }
    Err("无法协商解码输出格式".to_string())
}

/// 构造解码输出媒体类型：视频 + 指定像素格式 + 帧尺寸。
fn build_output_type(
    subtype: GUID,
    frame_size: u64,
    frame_rate: u64,
) -> Result<IMFMediaType, String> {
    let media_type = unsafe { MFCreateMediaType() }.map_err(|e| format!("创建媒体类型失败: {e:?}"))?;
    let attrs = media_type
        .cast::<IMFAttributes>()
        .map_err(|e| format!("取媒体属性失败: {e:?}"))?;
    unsafe {
        attrs
            .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .map_err(|e| format!("设置主类型失败: {e:?}"))?;
        attrs
            .SetGUID(&MF_MT_SUBTYPE, &subtype)
            .map_err(|e| format!("设置子类型失败: {e:?}"))?;
        attrs
            .SetUINT64(&MF_MT_FRAME_SIZE, frame_size)
            .map_err(|e| format!("设置帧尺寸失败: {e:?}"))?;
        if frame_rate != 0 {
            attrs
                .SetUINT64(&MF_MT_FRAME_RATE, frame_rate)
                .map_err(|e| format!("设置帧率失败: {e:?}"))?;
        }
        // 标记采样独立，便于跳转后重新解码。
        attrs
            .SetUINT32(&MF_MT_ALL_SAMPLES_INDEPENDENT, 1)
            .map_err(|e| format!("设置采样独立标志失败: {e:?}"))?;
    }
    Ok(media_type)
}

/// 读取媒体源的总时长（秒），取不到时返回 0。
fn read_duration(reader: &IMFSourceReader) -> f64 {
    let index = MF_SOURCE_READER_MEDIASOURCE.0 as u32;
    let Ok(mut variant) = (unsafe { reader.GetPresentationAttribute(index, &MF_PD_DURATION) }) else {
        return 0.0;
    };
    let value = unsafe { prop_u64(&variant) }.unwrap_or(0);
    unsafe {
        let _ = PropVariantClear(&mut variant);
    }
    value as f64 / 1e7
}

/// 把本地路径转成 MF 需要的 file:/// URL。
///
/// 非 ASCII 字符保持原样（MF 按 UTF-16 解析 URL），只对 ASCII 里的特殊字符做百分号编码。
fn file_url(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    let mut url = String::from("file:///");
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '.' | '_' | '~' | '/' | ':') {
            url.push(ch);
        } else if ch.is_ascii() {
            let mut buffer = [0u8; 4];
            for byte in ch.encode_utf8(&mut buffer).as_bytes() {
                url.push('%');
                url.push_str(&format!("{byte:02X}"));
            }
        } else {
            url.push(ch);
        }
    }
    url
}

/// 反推解码帧的真实像素尺寸。
///
/// 媒体类型里的尺寸是裁剪后的显示尺寸，而解码器给出的缓冲区是按编码尺寸对齐的整帧，
/// 直接按显示尺寸取行会错位，所以按缓冲区长度反推真实宽高。
fn resolve_frame_size(
    data_len: usize,
    width: u32,
    height: u32,
    format: PixelFormat,
) -> Option<(u32, u32)> {
    let height = height as usize;
    match format {
        PixelFormat::Rgb32 => {
            // 每像素 4 字节，整帧长度必须是行字节数的整数倍。
            let mut w = width as usize;
            while w * 4 * height <= data_len {
                let row = w * 4;
                if data_len % row == 0 && data_len / row >= height {
                    return Some((w as u32, (data_len / row) as u32));
                }
                w += 1;
            }
            None
        }
        PixelFormat::Nv12 | PixelFormat::I420 => {
            // 亮度与色度平面合计每像素 1.5 字节。
            let total = data_len * 2;
            let mut w = width as usize;
            while w * 3 * height <= total {
                if total % (w * 3) == 0 && total / (w * 3) >= height {
                    return Some((w as u32, (total / (w * 3)) as u32));
                }
                w += 1;
            }
            None
        }
    }
}

/// 把 Rust 字符串转成带结尾零的 UTF-16 宽字符串。
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 取出 PROPVARIANT 里的整数。
unsafe fn prop_u64(variant: &PROPVARIANT) -> Option<u64> {
    // PROPVARIANT 内部是 union，读具体分支必须 unsafe。
    unsafe {
        let inner = &variant.Anonymous.Anonymous;
        match inner.vt {
            VT_UI8 => Some(inner.Anonymous.uhVal),
            VT_I8 => Some(inner.Anonymous.hVal as u64),
            VT_UI4 => Some(inner.Anonymous.ulVal as u64),
            VT_I4 => Some(inner.Anonymous.lVal as u64),
            _ => None,
        }
    }
}

/// 构造一个 VT_I8 的 PROPVARIANT。
fn prop_i64(value: i64) -> PROPVARIANT {
    let mut variant = PROPVARIANT::default();
    // union 字段写入是安全的，这里只填 VT_I8 分支。
    variant.Anonymous.Anonymous = std::mem::ManuallyDrop::new(PROPVARIANT_0_0 {
        vt: VT_I8,
        wReserved1: 0,
        wReserved2: 0,
        wReserved3: 0,
        Anonymous: PROPVARIANT_0_0_0 { hVal: value },
    });
    variant
}

/// BT.601 的 YUV 转 RGB。
fn yuv_to_rgb(y: i32, u: u8, v: u8) -> (u8, u8, u8) {
    let y = y as f32;
    let u = u as f32 - 128.0;
    let v = v as f32 - 128.0;
    let r = y + 1.402 * v;
    let g = y - 0.344_136 * u - 0.714_136 * v;
    let b = y + 1.772 * u;
    (
        r.clamp(0.0, 255.0) as u8,
        g.clamp(0.0, 255.0) as u8,
        b.clamp(0.0, 255.0) as u8,
    )
}
