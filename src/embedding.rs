//! SigLIP2 embedding 引擎：ONNX Runtime + DirectML，运行时零 Python 依赖。
//!
//! 预处理严格对齐 Python 基线：PIL BILINEAR 定点重采样 + (x/255-0.5)/0.5；
//! 文本塔只传 input_ids（不传 attention_mask），与上游 SigLIP2 保持一致。

use std::path::Path;

use image::RgbImage;
use ndarray::{Array2, Array4};
use ort::session::Session;
use ort::value::TensorRef;
use tokenizers::tokenizer::Tokenizer;
use tokenizers::utils::padding::{PaddingDirection, PaddingParams, PaddingStrategy};
use tokenizers::utils::truncation::{TruncationDirection, TruncationParams, TruncationStrategy};

use crate::model_paths::EmbedFiles;

/// embedding 维度（SigLIP2-large 塔输出）。
pub const EMBED_DIM: usize = 1024;
/// 视觉塔输入边长（patch16-384）。
const IMAGE_SIZE: usize = 384;
/// 文本序列长度（padding/truncation 目标）。
const TEXT_LEN: usize = 64;
/// 强制走 CPU 的环境变量。
const ENV_FORCE_CPU: &str = "PHOTO_VIEWER_EMBED_CPU";
/// 定点重采样的精度位数（Pillow Resample.c 的 PRECISION_BITS）。
const PRECISION_BITS: i32 = 22;
/// 定点重采样的四舍五入偏移。
const ROUND_OFFSET: i64 = 1 << (PRECISION_BITS - 1);

/// 引擎可被后台线程独占持有。
const _: fn() = || {
    fn assert_send<T: Send>() {}
    assert_send::<EmbeddingEngine>();
};

/// 图像/文本 embedding 引擎：模型延迟加载，GPU（DirectML）优先，失败自动回退 CPU。
pub struct EmbeddingEngine {
    /// 各塔在 GPU / CPU 下使用的模型文件与分词器。
    files: EmbedFiles,
    /// 调用方是否要求优先使用 GPU。
    prefer_gpu: bool,
    /// 是否允许回退 CPU：禁用时 GPU 不可用直接报错。
    allow_cpu: bool,
    /// 当前实际后端是否为 DirectML（任一塔回退即置否）。
    gpu: bool,
    /// GPU 变体已失败，之后不再尝试 DirectML。
    gpu_failed: bool,
    /// 视觉塔会话（延迟加载）。
    vision: Option<Session>,
    /// 文本塔会话（延迟加载）。
    text: Option<Session>,
    /// 分词器（延迟加载）。
    tokenizer: Option<Tokenizer>,
}

impl EmbeddingEngine {
    /// 加载模型；prefer_gpu=false 时强制 CPU，allow_cpu=false 时禁止回退 CPU。
    pub fn load(files: &EmbedFiles, prefer_gpu: bool, allow_cpu: bool) -> Result<Self, String> {
        for path in [
            &files.vision_cpu,
            &files.text_cpu,
            &files.vision_gpu,
            &files.text_gpu,
            &files.tokenizer,
        ] {
            if !path.exists() {
                return Err(format!("缺少模型文件：{}", path.display()));
            }
        }
        let forced_cpu = std::env::var(ENV_FORCE_CPU)
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);
        let gpu = prefer_gpu && !forced_cpu && Self::gpu_available();
        if prefer_gpu && forced_cpu {
            eprintln!("[embed] 环境变量 {ENV_FORCE_CPU} 已设置，强制使用 CPU");
        }
        if !allow_cpu && !gpu {
            return Err("已禁用 CPU 推理，而当前没有可用的 GPU 推理后端".to_string());
        }
        eprintln!(
            "[embed] 引擎就绪：后端 {}（GPU 变体 视觉 {} / 文本 {}，CPU 变体 视觉 {} / 文本 {}）",
            if gpu { "DirectML" } else { "CPU" },
            files.vision_gpu.display(),
            files.text_gpu.display(),
            files.vision_cpu.display(),
            files.text_cpu.display()
        );
        Ok(Self {
            files: files.clone(),
            prefer_gpu,
            allow_cpu,
            gpu,
            gpu_failed: false,
            vision: None,
            text: None,
            tokenizer: None,
        })
    }

    /// 探测 DirectML 是否可用（进程内只探测一次）。
    pub fn gpu_available() -> bool {
        crate::ort_env::directml_available()
    }

    /// 本引擎实际使用的后端。
    pub fn using_gpu(&self) -> bool {
        self.gpu
    }

    /// 已有 RGB 图像 → L2 归一化后的 1024 维向量。
    pub fn embed_image(&mut self, image: &image::RgbImage) -> Result<Vec<f32>, String> {
        let mut raw = self.embed_image_raw(image)?;
        l2_normalize(&mut raw);
        Ok(raw)
    }

    /// 从文件解码 → L2 归一化后的 1024 维向量（解码失败返回 Err）。
    ///
    /// 只给校验工具用：批量计算走 `embedding_worker`，那里的解码认识相机 RAW。
    pub fn embed_image_file(&mut self, path: &Path) -> Result<Vec<f32>, String> {
        let decoded = image::open(path)
            .map_err(|e| format!("解码图片失败（{}）：{e}", path.display()))?;
        let rgb = decoded.to_rgb8();
        self.embed_image(&rgb)
    }

    /// 文本 → L2 归一化后的 1024 维向量（中英文都要支持）。
    pub fn embed_text(&mut self, text: &str) -> Result<Vec<f32>, String> {
        let mut raw = self.embed_text_raw(text)?;
        l2_normalize(&mut raw);
        Ok(raw)
    }

    /// 图像 → 未归一化的池化特征（一致性校验用）。
    #[allow(dead_code)]
    pub fn embed_image_raw(&mut self, image: &image::RgbImage) -> Result<Vec<f32>, String> {
        let tensor = preprocess(image);
        let run = |engine: &mut Self| -> Result<Vec<f32>, String> {
            let session = engine.vision_session()?;
            let name = input_name(session, "pixel_values");
            let outputs = session
                .run(ort::inputs![name => TensorRef::from_array_view(&tensor)
                    .map_err(|e| format!("构造视觉塔输入失败：{e}"))?])
                .map_err(|e| format!("视觉塔推理失败：{e}"))?;
            extract_features(&outputs, "image_features")
        };
        match run(self) {
            Ok(features) => Ok(features),
            Err(err) => self.retry_on_cpu(err, true, run),
        }
    }

    /// 文本 → 未归一化的池化特征（一致性校验用）。
    #[allow(dead_code)]
    pub fn embed_text_raw(&mut self, text: &str) -> Result<Vec<f32>, String> {
        let ids = self.tokenize(text)?;
        let input = Array2::<i64>::from_shape_vec((1, TEXT_LEN), ids)
            .map_err(|e| format!("构造文本输入失败：{e}"))?;
        let run = |engine: &mut Self| -> Result<Vec<f32>, String> {
            let session = engine.text_session()?;
            let name = input_name(session, "input_ids");
            let outputs = session
                .run(ort::inputs![name => TensorRef::from_array_view(&input)
                    .map_err(|e| format!("构造文本输入失败：{e}"))?])
                .map_err(|e| format!("文本塔推理失败：{e}"))?;
            extract_features(&outputs, "text_features")
        };
        match run(self) {
            Ok(features) => Ok(features),
            Err(err) => self.retry_on_cpu(err, false, run),
        }
    }

    /// GPU 推理失败时重建 CPU 会话并重试一次，之后不再使用 GPU。
    fn retry_on_cpu<T>(
        &mut self,
        err: String,
        vision: bool,
        retry: impl FnOnce(&mut Self) -> Result<T, String>,
    ) -> Result<T, String> {
        if !self.gpu {
            return Err(err);
        }
        if !self.allow_cpu {
            eprintln!("[embed] DirectML 推理失败，且已禁用 CPU 推理：{err}");
            return Err(format!("GPU 推理失败，且已禁用 CPU 推理：{err}"));
        }
        eprintln!("[embed] DirectML 推理失败，回退 CPU：{err}");
        self.gpu = false;
        self.gpu_failed = true;
        let (gpu_path, cpu_path) = if vision {
            (
                self.files.vision_gpu.clone(),
                self.files.vision_cpu.clone(),
            )
        } else {
            (self.files.text_gpu.clone(), self.files.text_cpu.clone())
        };
        let warmup: fn(&mut Session) -> bool = if vision { warmup_vision } else { warmup_text };
        let (session, gpu) = self.create_session(&gpu_path, &cpu_path, warmup)?;
        self.gpu = gpu;
        if vision {
            self.vision = Some(session);
        } else {
            self.text = Some(session);
        }
        retry(self)
    }

    /// 取得视觉塔会话（首次调用时加载）。
    fn vision_session(&mut self) -> Result<&mut Session, String> {
        if self.vision.is_none() {
            let gpu_path = self.files.vision_gpu.clone();
            let cpu_path = self.files.vision_cpu.clone();
            let use_gpu = self.prefer_gpu && self.gpu && !self.gpu_failed;
            eprintln!(
                "[embed] 加载视觉塔模型：{}",
                if use_gpu { &gpu_path } else { &cpu_path }.display()
            );
            let started = std::time::Instant::now();
            let (session, gpu) = self.create_session(&gpu_path, &cpu_path, warmup_vision)?;
            self.gpu = gpu;
            self.vision = Some(session);
            eprintln!(
                "[embed] 视觉塔加载完成，耗时 {} ms",
                started.elapsed().as_millis()
            );
        }
        Ok(self.vision.as_mut().expect("视觉塔会话已加载"))
    }

    /// 取得文本塔会话（首次调用时加载）。
    fn text_session(&mut self) -> Result<&mut Session, String> {
        if self.text.is_none() {
            let gpu_path = self.files.text_gpu.clone();
            let cpu_path = self.files.text_cpu.clone();
            let use_gpu = self.prefer_gpu && self.gpu && !self.gpu_failed;
            eprintln!(
                "[embed] 加载文本塔模型：{}",
                if use_gpu { &gpu_path } else { &cpu_path }.display()
            );
            let started = std::time::Instant::now();
            let (session, gpu) = self.create_session(&gpu_path, &cpu_path, warmup_text)?;
            self.gpu = gpu;
            self.text = Some(session);
            eprintln!(
                "[embed] 文本塔加载完成，耗时 {} ms",
                started.elapsed().as_millis()
            );
        }
        Ok(self.text.as_mut().expect("文本塔会话已加载"))
    }

    /// 创建 ONNX 会话：DirectML 需创建与预热都通过，否则改用 CPU 变体文件。
    fn create_session(
        &mut self,
        gpu_path: &Path,
        cpu_path: &Path,
        warmup: fn(&mut Session) -> bool,
    ) -> Result<(Session, bool), String> {
        let env = crate::ort_env::shared()?.clone();
        let build = |use_gpu: bool, path: &Path| -> ort::Result<Session> {
            let mut builder = Session::builder(&env)?;
            if use_gpu {
                builder = builder
                    .with_execution_providers([ort::ep::DirectML::default().build()])?;
            }
            builder.commit_from_file(path)
        };
        if self.prefer_gpu && self.gpu && !self.gpu_failed {
            let gpu_result = match build(true, gpu_path) {
                Ok(mut session) => {
                    if warmup(&mut session) {
                        eprintln!(
                            "[embed] DirectML 会话就绪并预热通过：{}（后端 DirectML）",
                            gpu_path.display()
                        );
                        Ok(session)
                    } else {
                        eprintln!(
                            "[embed] DirectML 预热未通过，回退 CPU（{} → {}）",
                            gpu_path.display(),
                            cpu_path.display()
                        );
                        Err(())
                    }
                }
                Err(err) => {
                    eprintln!(
                        "[embed] DirectML 会话创建失败，回退 CPU（{} → {}）：{err}",
                        gpu_path.display(),
                        cpu_path.display()
                    );
                    Err(())
                }
            };
            match gpu_result {
                Ok(session) => return Ok((session, true)),
                // GPU 变体不可用：记下失败，之后不再尝试 DirectML。
                Err(()) => self.gpu_failed = true,
            }
        }
        if !self.allow_cpu {
            return Err(format!(
                "GPU 推理后端不可用（{}），且已禁用 CPU 推理",
                gpu_path.display()
            ));
        }
        let session = build(false, cpu_path)
            .map_err(|e| format!("加载 ONNX 模型失败（{}）：{e}", cpu_path.display()))?;
        eprintln!("[embed] CPU 会话就绪：{}（后端 CPU）", cpu_path.display());
        Ok((session, false))
    }

    /// 文本 → 64 个 token id（padding 到 64，右侧，pad_id=0）。
    #[allow(dead_code)]
    pub fn tokenize(&mut self, text: &str) -> Result<Vec<i64>, String> {
        if self.tokenizer.is_none() {
            let path = self.files.tokenizer.clone();
            let mut tokenizer =
                Tokenizer::from_file(&path).map_err(|e| format!("加载分词器失败：{e}"))?;
            tokenizer.with_padding(Some(PaddingParams {
                strategy: PaddingStrategy::Fixed(TEXT_LEN),
                direction: PaddingDirection::Right,
                pad_to_multiple_of: None,
                pad_id: 0,
                pad_type_id: 0,
                pad_token: "<pad>".to_string(),
            }));
            tokenizer
                .with_truncation(Some(TruncationParams {
                    max_length: TEXT_LEN,
                    stride: 0,
                    strategy: TruncationStrategy::LongestFirst,
                    direction: TruncationDirection::Right,
                }))
                .map_err(|e| format!("设置分词截断失败：{e}"))?;
            eprintln!("[embed] 分词器加载完成：{}", path.display());
            self.tokenizer = Some(tokenizer);
        }
        let tokenizer = self.tokenizer.as_ref().expect("分词器已加载");
        let encoding = tokenizer
            .encode(text, true)
            .map_err(|e| format!("分词失败：{e}"))?;
        let mut ids = vec![0i64; TEXT_LEN];
        for (slot, &id) in ids.iter_mut().zip(encoding.get_ids().iter()) {
            *slot = id as i64;
        }
        Ok(ids)
    }
}

/// 原地 L2 归一化；零向量保持不变。
pub fn l2_normalize(v: &mut [f32]) {
    let sum: f32 = v.iter().map(|x| x * x).sum();
    let norm = sum.sqrt();
    if norm > 0.0 {
        for x in v.iter_mut() {
            *x /= norm;
        }
    }
}

/// 余弦相似度（入参须已归一化，即点积）。
pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b.iter()).map(|(x, y)| x * y).sum()
}

/// 图像预处理：PIL BILINEAR 拉伸到 384×384 + (x/255-0.5)/0.5，输出 [1,3,384,384]。
#[allow(dead_code)]
pub fn preprocess(image: &RgbImage) -> Array4<f32> {
    let resized = resize_pil_bilinear(image, IMAGE_SIZE, IMAGE_SIZE);
    let mut out = Array4::<f32>::zeros((1, 3, IMAGE_SIZE, IMAGE_SIZE));
    for (x, y, px) in resized.enumerate_pixels() {
        let (x, y) = (x as usize, y as usize);
        for c in 0..3 {
            out[[0, c, y, x]] = (px[c] as f32 / 255.0 - 0.5) / 0.5;
        }
    }
    out
}

/// 一维重采样系数：每个输出位置的源起点与定点权重。
struct Coeffs {
    /// 每个输出位置对应的源像素起点。
    start: Vec<usize>,
    /// 每个输出位置对应的权重（定点，2^22 标度）。
    weights: Vec<Vec<i32>>,
}

/// 复刻 Pillow Resample.c 的系数计算（triangle 滤波，支撑随缩放比加宽）。
fn compute_coeffs(in_size: usize, out_size: usize) -> Coeffs {
    let scale = in_size as f64 / out_size as f64;
    let filterscale = scale.max(1.0);
    let support = filterscale;
    let mut coeffs = Coeffs {
        start: Vec::with_capacity(out_size),
        weights: Vec::with_capacity(out_size),
    };
    for xx in 0..out_size {
        let center = (xx as f64 + 0.5) * scale;
        let mut xmin = (center - support + 0.5) as i64;
        if xmin < 0 {
            xmin = 0;
        }
        let mut xmax = (center + support + 0.5) as i64;
        if xmax > in_size as i64 {
            xmax = in_size as i64;
        }
        let count = (xmax - xmin) as usize;
        let mut raw = Vec::with_capacity(count);
        let mut sum = 0.0f64;
        for x in 0..count {
            let distance = ((x as f64 + xmin as f64 - center + 0.5) / filterscale).abs();
            let weight = if distance < 1.0 { 1.0 - distance } else { 0.0 };
            raw.push(weight);
            sum += weight;
        }
        coeffs.start.push(xmin as usize);
        coeffs.weights.push(
            raw.iter()
                .map(|&w| {
                    let normalized = if sum != 0.0 { w / sum } else { w };
                    (0.5 + normalized * (1 << PRECISION_BITS) as f64) as i32
                })
                .collect(),
        );
    }
    coeffs
}

/// PIL BILINEAR 重采样：中间结果量化为 uint8，pass 顺序与 Pillow 一致。
fn resize_pil_bilinear(src: &RgbImage, dst_w: usize, dst_h: usize) -> RgbImage {
    let (src_w, src_h) = (src.width() as usize, src.height() as usize);
    let raw = src.as_raw();
    // Pillow：纵向缩放幅度超过横向两倍时先做纵向，横向 pass 只处理需要的行。
    let horizontal_first = !((src_h > dst_h) && ((src_h - dst_h) > (src_w - dst_w) * 2));
    let out = if horizontal_first {
        let horizontal = resize_horizontal(raw, src_w, src_h, dst_w);
        resize_vertical(&horizontal, dst_w, src_h, dst_h)
    } else {
        let vertical = resize_vertical(raw, src_w, src_h, dst_h);
        resize_horizontal(&vertical, src_w, dst_h, dst_w)
    };
    RgbImage::from_raw(dst_w as u32, dst_h as u32, out).expect("重采样尺寸一致")
}

/// 横向重采样：源 (src_w, src_h) → (dst_w, src_h)。
fn resize_horizontal(src: &[u8], src_w: usize, src_h: usize, dst_w: usize) -> Vec<u8> {
    let coeffs = compute_coeffs(src_w, dst_w);
    let mut out = vec![0u8; dst_w * src_h * 3];
    for y in 0..src_h {
        let row_in = &src[y * src_w * 3..(y + 1) * src_w * 3];
        let row_out = &mut out[y * dst_w * 3..(y + 1) * dst_w * 3];
        for (xx, weights) in coeffs.weights.iter().enumerate() {
            let base = coeffs.start[xx];
            for ch in 0..3 {
                let mut acc = ROUND_OFFSET;
                for (i, &k) in weights.iter().enumerate() {
                    acc += row_in[(base + i) * 3 + ch] as i64 * k as i64;
                }
                row_out[xx * 3 + ch] = (acc >> PRECISION_BITS).clamp(0, 255) as u8;
            }
        }
    }
    out
}

/// 纵向重采样：源 (src_w, src_h) → (src_w, dst_h)。
fn resize_vertical(src: &[u8], src_w: usize, src_h: usize, dst_h: usize) -> Vec<u8> {
    let coeffs = compute_coeffs(src_h, dst_h);
    let mut out = vec![0u8; src_w * dst_h * 3];
    for yy in 0..dst_h {
        let base = coeffs.start[yy];
        let weights = &coeffs.weights[yy];
        for x in 0..src_w {
            for ch in 0..3 {
                let mut acc = ROUND_OFFSET;
                for (i, &k) in weights.iter().enumerate() {
                    acc += src[((base + i) * src_w + x) * 3 + ch] as i64 * k as i64;
                }
                out[(yy * src_w + x) * 3 + ch] = (acc >> PRECISION_BITS).clamp(0, 255) as u8;
            }
        }
    }
    out
}

/// 视觉塔预热：跑一次全零输入，确认 DirectML 真能执行（部分模型会在首跑初始化失败）。
fn warmup_vision(session: &mut Session) -> bool {
    let input = Array4::<f32>::zeros((1, 3, IMAGE_SIZE, IMAGE_SIZE));
    let name = input_name(session, "pixel_values");
    match session.run(ort::inputs![name => TensorRef::from_array_view(&input).unwrap()]) {
        Ok(_) => true,
        Err(err) => {
            eprintln!("[embed] DirectML 视觉塔预热失败：{err}");
            false
        }
    }
}

/// 文本塔预热：跑一次全零 input_ids。
fn warmup_text(session: &mut Session) -> bool {
    let input = Array2::<i64>::zeros((1, TEXT_LEN));
    let name = input_name(session, "input_ids");
    match session.run(ort::inputs![name => TensorRef::from_array_view(&input).unwrap()]) {
        Ok(_) => true,
        Err(err) => {
            eprintln!("[embed] DirectML 文本塔预热失败：{err}");
            false
        }
    }
}

/// 读取模型输入名（缺失时用约定名）。
fn input_name(session: &Session, fallback: &str) -> String {
    session
        .inputs()
        .first()
        .map(|outlet| outlet.name().to_string())
        .unwrap_or_else(|| fallback.to_string())
}

/// 从模型输出中取出 1024 维特征。
fn extract_features(
    outputs: &ort::session::SessionOutputs,
    label: &str,
) -> Result<Vec<f32>, String> {
    let output = &outputs[0];
    let (shape, data) = output
        .try_extract_tensor::<f32>()
        .map_err(|e| format!("读取{label}失败：{e}"))?;
    if shape.iter().product::<i64>() != EMBED_DIM as i64 {
        return Err(format!("{label} 维度异常：{shape:?}"));
    }
    Ok(data.to_vec())
}
