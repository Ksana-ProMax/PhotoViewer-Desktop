//! 本地视觉语言模型（LFM2.5-VL）：进程内调用 llama.cpp 推理，运行时不需要 Python。
//!
//! llama.cpp 以官方预编译动态库（release b12977 == tag v1.1.1）随 exe 分发，
//! 运行时用 LoadLibrary + GetProcAddress 取符号，因此 cargo build 不依赖 C++ 工具链。
//! 模型与视觉投影（mmproj）都放在 models/ 目录；解码参数与 Python 基准
//! （tools/vlm_python/run_vlm.py）严格对齐，参数来源见 models/vlm_manifest.json。

use std::ffi::{CStr, CString, c_char, c_void};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// 推理后端：GPU（Vulkan）优先，否则 CPU。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Backend {
    /// Vulkan GPU 后端，device 为设备名。
    Gpu { device: String },
    /// 纯 CPU 后端。
    Cpu,
}

impl Backend {
    /// 是否把模型层卸载到 GPU。
    fn is_gpu(&self) -> bool {
        matches!(self, Backend::Gpu { .. })
    }

    /// 后端名称：GPU 时是设备名，CPU 时是 "CPU"。
    pub fn name(&self) -> &str {
        match self {
            Backend::Gpu { device } => device,
            Backend::Cpu => "CPU",
        }
    }
}

/// 解码参数：必须与 Python 基准逐项一致，否则贪心结果会分叉。
struct DecodeConfig {
    model_file: String,
    mmproj_file: String,
    n_ctx: u32,
    n_batch: u32,
    n_ubatch: u32,
    max_tokens: usize,
    /// 聊天模板渲染结果，{media_marker} 放图像占位符，{text} 放用户文本。
    prompt_pattern: String,
}

impl DecodeConfig {
    /// 从 models/vlm_manifest.json 读取；文件缺失时用与基准一致的默认值。
    fn load(models_dir: &Path) -> Self {
        let mut cfg = Self {
            model_file: "LFM2.5-VL-450M-Q4_K_M.gguf".to_string(),
            mmproj_file: "mmproj-LFM2.5-VL-450m-F16.gguf".to_string(),
            n_ctx: 4096,
            n_batch: 2048,
            n_ubatch: 512,
            max_tokens: 512,
            prompt_pattern:
                "<|im_start|>user\n{media_marker}{text}<|im_end|>\n<|im_start|>assistant\n"
                    .to_string(),
        };
        let path = models_dir.join("vlm_manifest.json");
        let Ok(text) = std::fs::read_to_string(&path) else {
            eprintln!("[vlm] 未找到 {}，使用内置默认解码参数", path.display());
            return cfg;
        };
        let Ok(json) = serde_json::from_str::<serde_json::Value>(&text) else {
            eprintln!("[vlm] 解析 {} 失败，使用内置默认解码参数", path.display());
            return cfg;
        };
        if let Some(name) = file_name_of(&json["model"]["file"]) {
            cfg.model_file = name;
        }
        if let Some(name) = file_name_of(&json["mmproj"]["file"]) {
            cfg.mmproj_file = name;
        }
        if let Some(v) = json["runtime"]["n_ctx"].as_u64() {
            cfg.n_ctx = v as u32;
        }
        if let Some(v) = json["runtime"]["n_batch"].as_u64() {
            cfg.n_batch = v as u32;
        }
        if let Some(v) = json["runtime"]["n_ubatch"].as_u64() {
            cfg.n_ubatch = v as u32;
        }
        if let Some(v) = json["sampling"]["max_tokens"].as_u64() {
            cfg.max_tokens = v as usize;
        }
        if let Some(s) = json["chat_template"]["prompt_pattern"].as_str() {
            cfg.prompt_pattern = s.replace("\\n", "\n");
        }
        eprintln!(
            "[vlm] 解码参数来自 {}: n_ctx={} n_batch={} n_ubatch={} max_tokens={}",
            path.display(),
            cfg.n_ctx,
            cfg.n_batch,
            cfg.n_ubatch,
            cfg.max_tokens
        );
        cfg
    }
}

/// 取 JSON 里文件路径的文件名部分。
fn file_name_of(value: &serde_json::Value) -> Option<String> {
    let raw = value.as_str()?;
    Path::new(raw)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
}

/// 默认模型目录：exe 同级 models/ → 仓库根 models/ → 当前目录 models/。
pub fn default_models_dir() -> PathBuf {
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        candidates.push(dir.join("models"));
        // target/release/photo-viewer.exe → 上两级是仓库根目录。
        if let Some(root) = dir.parent().and_then(|p| p.parent()) {
            candidates.push(root.join("models"));
        }
    }
    candidates.push(PathBuf::from("models"));
    candidates
        .into_iter()
        .find(|dir| dir.join("LFM2.5-VL-450M-Q4_K_M.gguf").exists())
        .unwrap_or_else(|| PathBuf::from("models"))
}

/// VLM 引擎：持有 llama.cpp 的模型、上下文与视觉投影上下文。
pub struct VlmEngine {
    model: *mut c_void,
    ctx: *mut c_void,
    mctx: *mut c_void,
    vocab: *const c_void,
    cfg: DecodeConfig,
}

impl Drop for VlmEngine {
    fn drop(&mut self) {
        let Ok(api) = api::get() else { return };
        unsafe {
            if !self.mctx.is_null() {
                (api.mtmd_free)(self.mctx);
            }
            if !self.ctx.is_null() {
                (api.llama_free)(self.ctx);
            }
            if !self.model.is_null() {
                (api.llama_model_free)(self.model);
            }
        }
    }
}

impl VlmEngine {
    /// 探测本机可用的推理后端；不加载模型，只枚举后端设备。
    pub fn probe() -> Backend {
        let api = match api::get() {
            Ok(api) => api,
            Err(err) => {
                eprintln!("[vlm] 加载 llama.cpp 动态库失败：{err}");
                return Backend::Cpu;
            }
        };
        unsafe {
            (api.llama_backend_init)();
            let count = (api.ggml_backend_dev_count)();
            for i in 0..count {
                let dev = (api.ggml_backend_dev_get)(i);
                if dev.is_null() {
                    continue;
                }
                // 1 = GGML_BACKEND_DEVICE_TYPE_GPU
                if (api.ggml_backend_dev_type)(dev) != 1 {
                    continue;
                }
                let name = cstr_to_string((api.ggml_backend_dev_name)(dev));
                // 真正初始化一次设备，确认驱动可用（Vulkan 设备创建失败时回退 CPU）。
                let handle = (api.ggml_backend_dev_init)(dev, std::ptr::null());
                if handle.is_null() {
                    eprintln!("[vlm] GPU 设备 {name} 初始化失败，回退 CPU");
                    continue;
                }
                (api.ggml_backend_free)(handle);
                eprintln!("[vlm] 探测到可用 GPU 后端: {name}");
                return Backend::Gpu { device: name };
            }
        }
        eprintln!("[vlm] 未发现可用 GPU 后端，使用 CPU");
        Backend::Cpu
    }

    /// 加载模型与视觉投影；backend 决定是否把层卸载到 GPU。
    pub fn load(models_dir: &Path, backend: Backend) -> Result<Self, String> {
        let api = api::get()?;
        let cfg = DecodeConfig::load(models_dir);
        let model_path = models_dir.join(&cfg.model_file);
        let mmproj_path = models_dir.join(&cfg.mmproj_file);
        for path in [&model_path, &mmproj_path] {
            if !path.exists() {
                return Err(format!("缺少模型文件：{}", path.display()));
            }
        }
        let c_model = path_to_cstring(&model_path)?;
        let c_mmproj = path_to_cstring(&mmproj_path)?;

        unsafe {
            (api.llama_backend_init)();

            let mut mp = (api.llama_model_default_params)();
            // -1 表示全部层卸载到 GPU。
            mp.n_gpu_layers = if backend.is_gpu() { -1 } else { 0 };
            let model = (api.llama_model_load_from_file)(c_model.as_ptr(), mp);
            if model.is_null() {
                return Err(format!("加载模型失败：{}", model_path.display()));
            }

            let mut cp = (api.llama_context_default_params)();
            cp.n_ctx = cfg.n_ctx;
            cp.n_batch = cfg.n_batch;
            cp.n_ubatch = cfg.n_ubatch;
            cp.n_seq_max = 1;
            // 与 llama-server 默认一致：使用全部逻辑核心。
            let threads = std::thread::available_parallelism()
                .map(|n| n.get() as i32)
                .unwrap_or(4);
            cp.n_threads = threads;
            // 诊断开关：与基准比对数值差异时覆盖提示词解码线程数。
            cp.n_threads_batch = std::env::var("VLM_N_THREADS_BATCH")
                .ok()
                .and_then(|v| v.parse::<i32>().ok())
                .unwrap_or(threads);
            let ctx = (api.llama_init_from_model)(model, cp);
            if ctx.is_null() {
                (api.llama_model_free)(model);
                return Err("创建 llama 上下文失败".to_string());
            }
            // 结构体布局写错时 n_ctx 不会生效，这里直接暴露问题。
            let actual_ctx = (api.llama_n_ctx)(ctx);
            if actual_ctx != cfg.n_ctx {
                eprintln!(
                    "[vlm] n_ctx 生效值 {actual_ctx} 与期望 {} 不一致",
                    cfg.n_ctx
                );
            }

            let vocab = (api.llama_model_get_vocab)(model);
            let mut mparams = (api.mtmd_context_params_default)();
            mparams.use_gpu = backend.is_gpu();
            // 诊断开关：与基准比对数值差异时覆盖视觉编码线程数。
            mparams.n_threads = std::env::var("VLM_ENC_THREADS")
                .ok()
                .and_then(|v| v.parse::<i32>().ok())
                .unwrap_or(threads);
            mparams.print_timings = false;
            let mctx = (api.mtmd_init_from_file)(c_mmproj.as_ptr(), model, mparams);
            if mctx.is_null() {
                (api.llama_free)(ctx);
                (api.llama_model_free)(model);
                return Err(format!("加载视觉投影失败：{}", mmproj_path.display()));
            }

            eprintln!(
                "[vlm] 引擎就绪: backend={} n_ctx={} n_batch={} n_ubatch={} threads={}",
                backend.name(),
                actual_ctx,
                cfg.n_batch,
                cfg.n_ubatch,
                threads
            );
            Ok(Self {
                model,
                ctx,
                mctx,
                vocab,
                cfg,
            })
        }
    }

    /// 对单张图片 + 单条 prompt 做贪婪解码，流式回调每个增量文本。
    ///
    /// cancel 置位后尽快停止；返回完整输出文本（不含 EOS）。
    pub fn infer(
        &mut self,
        image: &Path,
        prompt: &str,
        sink: &mut dyn FnMut(&str),
        cancel: &AtomicBool,
    ) -> Result<String, String> {
        self.infer_with_token_ids(image, prompt, sink, cancel, &mut Vec::new())
    }

    /// 与 infer 相同，另外把采样出的 token id 追加到 token_ids（一致性校验用）。
    pub fn infer_with_token_ids(
        &mut self,
        image: &Path,
        prompt: &str,
        sink: &mut dyn FnMut(&str),
        cancel: &AtomicBool,
        token_ids: &mut Vec<i32>,
    ) -> Result<String, String> {
        let api = api::get()?;
        let c_image = path_to_cstring(image)?;
        unsafe {
            // 1. 读图
            let wrapper = (api.mtmd_helper_bitmap_init_from_file)(
                self.mctx,
                c_image.as_ptr(),
                false,
                (api.mtmd_helper_init_opt_default)(),
            );
            if wrapper.bitmap.is_null() {
                return Err(format!("读取图片失败：{}", image.display()));
            }
            let bitmap = wrapper.bitmap;

            let result = self.run_prompt(prompt, bitmap, sink, cancel, token_ids);
            (api.mtmd_bitmap_free)(bitmap);
            result
        }
    }

    /// 组装提示词 → 分块 → 逐块送入模型 → 贪婪解码。
    fn run_prompt(
        &mut self,
        prompt: &str,
        bitmap: *mut c_void,
        sink: &mut dyn FnMut(&str),
        cancel: &AtomicBool,
        token_ids: &mut Vec<i32>,
    ) -> Result<String, String> {
        let api = api::get()?;
        unsafe {
            // 1. 用 GGUF 内置模板渲染提示词，图像占位符替换为 mtmd 的 marker
            let marker = cstr_to_string((api.mtmd_get_marker)(self.mctx));
            let formatted = render_prompt(&self.cfg.prompt_pattern, &marker, prompt);
            eprintln!("[vlm] 提示词模板渲染结果: {formatted:?}");

            // 2. 按 marker 切段，图像块插在段与段之间
            let segments: Vec<&str> = formatted.split(marker.as_str()).collect();
            eprintln!(
                "[vlm] marker={:?} 段数={} 各段={:?}",
                marker,
                segments.len(),
                segments
            );
            for (si, segment) in segments.iter().enumerate() {
                let cap = segment.len() + 16;
                let mut buf = vec![0i32; cap];
                let got = (api.llama_tokenize)(
                    self.vocab,
                    segment.as_ptr() as *const c_char,
                    segment.len() as i32,
                    buf.as_mut_ptr(),
                    cap as i32,
                    false,
                    true,
                );
                let ids: Vec<i32> = buf[..got.max(0) as usize].to_vec();
                let owned = segment.to_string();
                let mut buf2 = vec![0i32; owned.len() + 16];
                let got2 = (api.llama_tokenize)(
                    self.vocab,
                    owned.as_ptr() as *const c_char,
                    owned.len() as i32,
                    buf2.as_mut_ptr(),
                    (owned.len() + 16) as i32,
                    false,
                    true,
                );
                let ids2: Vec<i32> = buf2[..got2.max(0) as usize].to_vec();
                // 同一段文本连续分词两次，验证结果是否稳定
                let mut buf3 = vec![0i32; owned.len() + 16];
                let got3 = (api.llama_tokenize)(
                    self.vocab,
                    owned.as_ptr() as *const c_char,
                    owned.len() as i32,
                    buf3.as_mut_ptr(),
                    (owned.len() + 16) as i32,
                    false,
                    true,
                );
                let ids3: Vec<i32> = buf3[..got3.max(0) as usize].to_vec();
                eprintln!(
                    "[vlm] 段 {si}: {segment:?} -> 切片 {ids:?} / 副本 {ids2:?} / 再一次 {ids3:?}"
                );
            }
            for (label, probe) in [
                ("user\\n", "user\n".to_string()),
                ("bos+user\\n", "<|startoftext|>user\n".to_string()),
                ("tail", "Describe this image in detail.\nassistant\n".to_string()),
                ("full", formatted.clone()),
            ] {
                let cap = probe.len() + 16;
                let mut buf = vec![0i32; cap];
                let got = (api.llama_tokenize)(
                    self.vocab,
                    probe.as_ptr() as *const c_char,
                    probe.len() as i32,
                    buf.as_mut_ptr(),
                    cap as i32,
                    false,
                    true,
                );
                let ids: Vec<i32> = buf[..got.max(0) as usize].to_vec();
                eprintln!("[vlm] 探针 {label}: {ids:?}");
            }
            let mut texts: Vec<api::MtmdInputText> = Vec::with_capacity(segments.len());
            let mut parts: Vec<api::MtmdInputPart> = Vec::new();
            for segment in segments.iter() {
                texts.push(api::MtmdInputText {
                    text: segment.as_ptr() as *const c_char,
                    text_len: segment.len(),
                    add_special: false,
                    parse_special: true,
                });
            }
            // texts 已分配完毕，指向它的指针不会再失效
            for i in 0..segments.len() {
                parts.push(api::MtmdInputPart {
                    text: &texts[i],
                    bitmap: std::ptr::null(),
                });
                if i + 1 < segments.len() {
                    parts.push(api::MtmdInputPart {
                        text: std::ptr::null(),
                        bitmap,
                    });
                }
            }
            let part_ptrs: Vec<*const api::MtmdInputPart> =
                parts.iter().map(|p| p as *const _).collect();

            // 3. 分词（add_special 决定是否再补一个 BOS）
            //    GGUF 模板里已经带了 BOS 文本时不能再补，否则会多出一个 token。
            let bos_text = token_to_piece_ex(self.vocab, (api.llama_vocab_bos)(self.vocab), true);
            let add_special = !formatted.starts_with(&bos_text);
            eprintln!("[vlm] BOS 文本={bos_text:?} add_special={add_special}");
            let chunks = (api.mtmd_input_chunks_init)();
            let res = (api.mtmd_tokenize_from_parts)(
                self.mctx,
                chunks,
                part_ptrs.as_ptr(),
                part_ptrs.len(),
                add_special,
            );
            if res != 0 {
                (api.mtmd_input_chunks_free)(chunks);
                return Err(format!("提示词分词失败：{res}"));
            }

            // 4. 逐块解码：文本块逐 token，图像块用 mtmd 编码出的 embedding。
            //    llama-server 对因果模型也是逐块解码，图像编码按批合并（≤1024 token），
            //    这里保持一致，避免浮点差异让贪心结果分叉。
            (api.llama_memory_clear)((api.llama_get_memory)(self.ctx), true);
            let n_chunks = (api.mtmd_input_chunks_size)(chunks);
            let n_embd = (api.llama_model_n_embd_inp)(self.model) as usize;
            let mut mbatch: *mut c_void = std::ptr::null_mut();
            let mut n_past: i32 = 0;
            for i in 0..n_chunks {
                let chunk = (api.mtmd_input_chunks_get)(chunks, i);
                let chunk_type = (api.mtmd_input_chunk_get_type)(chunk);
                if cancel.load(Ordering::Relaxed) {
                    if !mbatch.is_null() {
                        (api.mtmd_batch_free)(mbatch);
                    }
                    (api.mtmd_input_chunks_free)(chunks);
                    return Err("已取消".to_string());
                }
                let batch = (api.llama_batch_ext_init)(self.ctx);
                let mut last_idx: i32 = -1;
                if chunk_type == 0 {
                    // 文本块：逐个 token 加入批次
                    let mut n = 0usize;
                    let toks = (api.mtmd_input_chunk_get_tokens_text)(chunk, &mut n);
                    for k in 0..n {
                        let idx = (api.llama_batch_ext_add_token)(batch, 0, *toks.add(k));
                        if idx < 0 {
                            (api.llama_batch_ext_free)(batch);
                            (api.mtmd_input_chunks_free)(chunks);
                            return Err(format!("文本块 {i} 的 token 加入批次失败：{idx}"));
                        }
                        let pos = n_past;
                        (api.llama_batch_ext_set_pos)(batch, idx, &pos);
                        n_past += 1;
                        last_idx = idx;
                    }
                } else {
                    // 图像块：先由 mtmd 编码出 embedding，再按行加入批次
                    let mut embd = std::ptr::null_mut();
                    if !mbatch.is_null() {
                        embd = (api.mtmd_batch_get_output_embd)(mbatch, chunk);
                    }
                    if embd.is_null() {
                        if !mbatch.is_null() {
                            (api.mtmd_batch_free)(mbatch);
                        }
                        mbatch = (api.mtmd_batch_init)(self.mctx);
                        let res = (api.mtmd_batch_add_chunk)(mbatch, chunk);
                        if res != 0 {
                            (api.mtmd_batch_free)(mbatch);
                            (api.llama_batch_ext_free)(batch);
                            (api.mtmd_input_chunks_free)(chunks);
                            return Err(format!("图像块 {i} 加入批处理失败：{res}"));
                        }
                        // 后续媒体块能合并就合并，与服务端编码批次一致
                        for j in (i + 1)..n_chunks {
                            let next = (api.mtmd_input_chunks_get)(chunks, j);
                            if (api.mtmd_input_chunk_get_type)(next) == 0 {
                                continue;
                            }
                            if (api.mtmd_batch_add_chunk)(mbatch, next) != 0 {
                                break;
                            }
                        }
                        let res = (api.mtmd_batch_encode)(mbatch);
                        if res != 0 {
                            (api.mtmd_batch_free)(mbatch);
                            (api.llama_batch_ext_free)(batch);
                            (api.mtmd_input_chunks_free)(chunks);
                            return Err(format!("图像块 {i} 编码失败：{res}"));
                        }
                        embd = (api.mtmd_batch_get_output_embd)(mbatch, chunk);
                    }
                    if embd.is_null() {
                        (api.mtmd_batch_free)(mbatch);
                        (api.llama_batch_ext_free)(batch);
                        (api.mtmd_input_chunks_free)(chunks);
                        return Err(format!("图像块 {i} 未取到 embedding"));
                    }
                    let n_rows = (api.mtmd_input_chunk_get_n_tokens)(chunk);
                    for r in 0..n_rows {
                        let row = api::LlamaEmbd {
                            data: embd.add(r * n_embd),
                            n_rows: 1,
                            n_embd,
                        };
                        let idx = (api.llama_batch_ext_add_embd)(batch, 0, row);
                        if idx < 0 {
                            (api.mtmd_batch_free)(mbatch);
                            (api.llama_batch_ext_free)(batch);
                            (api.mtmd_input_chunks_free)(chunks);
                            return Err(format!("图像块 {i} 的 embedding 加入批次失败：{idx}"));
                        }
                        let pos = n_past;
                        (api.llama_batch_ext_set_pos)(batch, idx, &pos);
                        n_past += 1;
                        last_idx = idx;
                    }
                }
                // 只有整条提示词的最后一个 token 需要 logits，供首轮采样使用
                if i + 1 == n_chunks && last_idx >= 0 {
                    (api.llama_batch_ext_set_output_logits)(batch, last_idx, true);
                }
                let res = (api.llama_process)(self.ctx, 1, batch);
                (api.llama_batch_ext_free)(batch);
                eprintln!("[vlm] 块 {i} 解码完成，n_past={n_past}");
                if res != 0 {
                    if !mbatch.is_null() {
                        (api.mtmd_batch_free)(mbatch);
                    }
                    (api.mtmd_input_chunks_free)(chunks);
                    return Err(format!("提示词解码失败：{res}"));
                }
            }
            if !mbatch.is_null() {
                (api.mtmd_batch_free)(mbatch);
            }
            (api.mtmd_input_chunks_free)(chunks);
            eprintln!("[vlm] 提示词送入完成，n_past={n_past}");

            // 5. 贪婪解码
            let smpl = (api.llama_sampler_chain_init)((api.llama_sampler_chain_default_params)());
            (api.llama_sampler_chain_add)(smpl, (api.llama_sampler_init_greedy)());
            let batch = (api.llama_batch_ext_init)(self.ctx);
            // 按字节累积，SPM 的一个 token 可能只是半个 UTF-8 字符
            let mut bytes: Vec<u8> = Vec::new();
            let mut text = String::new();
            let mut n_generated = 0usize;
            // 诊断开关：逐 token 打印 logprob，用于与基准逐位对照（正常推理不开启）。
            let debug_logprob = std::env::var("VLM_DEBUG_LOGPROB").is_ok();
            for _ in 0..self.cfg.max_tokens {
                if cancel.load(Ordering::Relaxed) {
                    eprintln!("[vlm] 推理被取消，已生成 {n_generated} 个 token");
                    break;
                }
                let token = (api.llama_sampler_sample)(smpl, self.ctx, -1);
                (api.llama_sampler_accept)(smpl, token);
                if debug_logprob {
                    let logits = (api.llama_get_logits_ith)(self.ctx, -1);
                    let n_vocab = (api.llama_vocab_n_tokens)(self.vocab) as usize;
                    if !logits.is_null() {
                        let mut max = f32::NEG_INFINITY;
                        for i in 0..n_vocab {
                            max = max.max(*logits.add(i));
                        }
                        let mut sum = 0f32;
                        for i in 0..n_vocab {
                            sum += (*logits.add(i) - max).exp();
                        }
                        let lse = max + sum.ln();
                        let lp = *logits.add(token as usize) - lse;
                        eprintln!("[vlm] step {n_generated} token={token} logprob={lp:.6}");
                    }
                }
                token_ids.push(token);
                if (api.llama_vocab_is_eog)(self.vocab, token) {
                    break;
                }
                bytes.extend_from_slice(&token_to_piece_bytes(self.vocab, token));
                // 只把完整的 UTF-8 字符送出去，残缺字节留到下一轮
                let (piece, consumed) = split_valid_utf8(&bytes);
                bytes.drain(..consumed);
                if !piece.is_empty() {
                    sink(&piece);
                    text.push_str(&piece);
                }

                // 把刚采样的 token 送回模型，供下一轮采样
                (api.llama_batch_ext_clear)(batch);
                let idx = (api.llama_batch_ext_add_token)(batch, 0, token);
                if idx < 0 {
                    (api.llama_batch_ext_free)(batch);
                    (api.llama_sampler_free)(smpl);
                    return Err(format!("加入批处理失败：{idx}"));
                }
                let pos = n_past;
                (api.llama_batch_ext_set_pos)(batch, idx, &pos);
                (api.llama_batch_ext_set_output_logits)(batch, idx, true);
                n_past += 1;
                let res = (api.llama_process)(self.ctx, 1, batch);
                if res != 0 {
                    (api.llama_batch_ext_free)(batch);
                    (api.llama_sampler_free)(smpl);
                    return Err(format!("解码 token 失败：{res}"));
                }
                n_generated += 1;
            }
            (api.llama_batch_ext_free)(batch);
            (api.llama_sampler_free)(smpl);
            // 结尾可能还有残缺的 UTF-8 字节，按替换字符处理
            if !bytes.is_empty() {
                let tail = String::from_utf8_lossy(&bytes).into_owned();
                sink(&tail);
                text.push_str(&tail);
            }
            eprintln!(
                "[vlm] 推理结束，生成 {n_generated} 个 token，输出 {} 字节",
                text.len()
            );
            Ok(text)
        }
    }
}

/// 切出字节缓冲里最长的完整 UTF-8 前缀，返回文本与消耗的字节数。
fn split_valid_utf8(bytes: &[u8]) -> (String, usize) {
    match std::str::from_utf8(bytes) {
        Ok(text) => (text.to_string(), bytes.len()),
        Err(err) => {
            let valid = err.valid_up_to();
            let text = String::from_utf8_lossy(&bytes[..valid]).into_owned();
            (text, valid)
        }
    }
}

/// 渲染聊天模板：{text} 换成用户文本，其余占位符（图像占位符）换成 mtmd 的 marker。
///
/// marker 会被 mtmd 整段替换成图像 embedding，不进入最终 token 序列。
fn render_prompt(pattern: &str, marker: &str, text: &str) -> String {
    let mut out = String::with_capacity(pattern.len() + text.len());
    let mut rest = pattern;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        let Some(end) = rest[start..].find('}') else {
            out.push_str(&rest[start..]);
            return out;
        };
        let name = &rest[start + 1..start + end];
        if name == "text" {
            out.push_str(text);
        } else {
            out.push_str(marker);
        }
        rest = &rest[start + end + 1..];
    }
    out.push_str(rest);
    out
}

/// 把 token 还原成文本片段（可选择渲染特殊 token）。
unsafe fn token_to_piece_ex(vocab: *const c_void, token: i32, special: bool) -> String {
    let api = api::get().expect("动态库已加载");
    unsafe {
        let mut buf = [0i8; 64];
        let len =
            (api.llama_token_to_piece)(vocab, token, buf.as_mut_ptr(), buf.len() as i32, 0, special);
        if len <= 0 {
            return String::new();
        }
        let bytes = std::slice::from_raw_parts(buf.as_ptr() as *const u8, len as usize);
        String::from_utf8_lossy(bytes).into_owned()
    }
}

/// 把 token 还原成文本片段（原始字节）。
///
/// SPM 的一个 token 可能只是半个 UTF-8 字符，必须按字节拼接后再整体解码。
unsafe fn token_to_piece_bytes(vocab: *const c_void, token: i32) -> Vec<u8> {
    let api = api::get().expect("动态库已加载");
    unsafe {
        let mut buf = [0i8; 64];
        let len =
            (api.llama_token_to_piece)(vocab, token, buf.as_mut_ptr(), buf.len() as i32, 0, false);
        if len <= 0 {
            return Vec::new();
        }
        if len < buf.len() as i32 {
            return buf[..len as usize].iter().map(|c| *c as u8).collect();
        }
        // 片段超长：按返回的长度重新分配
        let mut big = vec![0i8; len as usize + 1];
        let len2 =
            (api.llama_token_to_piece)(vocab, token, big.as_mut_ptr(), big.len() as i32, 0, false);
        if len2 <= 0 {
            return Vec::new();
        }
        big[..len2 as usize].iter().map(|c| *c as u8).collect()
    }
}

/// 路径转 C 字符串。
fn path_to_cstring(path: &Path) -> Result<CString, String> {
    CString::new(path.to_string_lossy().as_bytes())
        .map_err(|_| format!("路径含空字符：{}", path.display()))
}

/// C 字符串转 Rust 字符串。
unsafe fn cstr_to_string(ptr: *const c_char) -> String {
    unsafe {
        if ptr.is_null() {
            return String::new();
        }
        CStr::from_ptr(ptr).to_string_lossy().into_owned()
    }
}

/// 运行时加载的 llama.cpp / libmtmd 函数表。
mod api {
    use super::dll::Modules;
    use std::ffi::{c_char, c_void};
    use std::sync::OnceLock;

    /// 声明 llama.cpp 的 C 接口（llama.cpp v1.1.1）。
    macro_rules! llama_api {
        (
            $( $field:ident : unsafe extern "C" fn( $($arg:ty),* ) $( -> $ret:ty )? ),* $(,)?
        ) => {
            /// llama.cpp / libmtmd 的运行时函数表（声明完整接口，部分符号暂未调用）。
            #[allow(dead_code)]
            pub struct Api {
                modules: Modules,
                $( pub $field: unsafe extern "C" fn( $($arg),* ) $( -> $ret )? ),*
            }

            impl Api {
                /// 从已加载的模块中解析全部符号。
                unsafe fn load(modules: Modules) -> Result<Self, String> {
                    $(
                        let $field = unsafe {
                            std::mem::transmute::<usize, unsafe extern "C" fn($($arg),*) $( -> $ret)?>(
                                modules.sym_addr(stringify!($field))?,
                            )
                        };
                    )*
                    Ok(Api {
                        modules,
                        $( $field, )*
                    })
                }
            }

            // 函数表本身只含函数指针与模块句柄，多线程共享是安全的。
            unsafe impl Send for Api {}
            unsafe impl Sync for Api {}
        };
    }

    llama_api! {
        // llama
        llama_backend_init: unsafe extern "C" fn(),
        llama_model_default_params: unsafe extern "C" fn() -> LlamaModelParams,
        llama_model_load_from_file: unsafe extern "C" fn(*const c_char, LlamaModelParams) -> *mut c_void,
        llama_model_free: unsafe extern "C" fn(*mut c_void),
        llama_model_get_vocab: unsafe extern "C" fn(*mut c_void) -> *const c_void,
        llama_model_n_embd_inp: unsafe extern "C" fn(*mut c_void) -> i32,
        llama_context_default_params: unsafe extern "C" fn() -> LlamaContextParams,
        llama_init_from_model: unsafe extern "C" fn(*mut c_void, LlamaContextParams) -> *mut c_void,
        llama_free: unsafe extern "C" fn(*mut c_void),
        llama_n_ctx: unsafe extern "C" fn(*const c_void) -> u32,
        llama_get_memory: unsafe extern "C" fn(*const c_void) -> *mut c_void,
        llama_memory_clear: unsafe extern "C" fn(*mut c_void, bool),
        llama_vocab_is_eog: unsafe extern "C" fn(*const c_void, i32) -> bool,
        llama_vocab_bos: unsafe extern "C" fn(*const c_void) -> i32,
        llama_tokenize: unsafe extern "C" fn(*const c_void, *const c_char, i32, *mut i32, i32, bool, bool) -> i32,
        llama_token_to_piece: unsafe extern "C" fn(*const c_void, i32, *mut c_char, i32, i32, bool) -> i32,
        llama_batch_ext_init: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
        llama_batch_ext_free: unsafe extern "C" fn(*mut c_void),
        llama_batch_ext_clear: unsafe extern "C" fn(*mut c_void),
        llama_batch_ext_add_token: unsafe extern "C" fn(*mut c_void, i32, i32) -> i32,
        llama_batch_ext_add_embd: unsafe extern "C" fn(*mut c_void, i32, LlamaEmbd) -> i32,
        llama_batch_ext_set_pos: unsafe extern "C" fn(*mut c_void, i32, *const i32) -> bool,
        llama_batch_ext_set_output_logits: unsafe extern "C" fn(*mut c_void, i32, bool) -> bool,
        llama_process: unsafe extern "C" fn(*mut c_void, i32, *mut c_void) -> i32,
        llama_sampler_chain_default_params: unsafe extern "C" fn() -> LlamaSamplerChainParams,
        llama_sampler_chain_init: unsafe extern "C" fn(LlamaSamplerChainParams) -> *mut c_void,
        llama_sampler_chain_add: unsafe extern "C" fn(*mut c_void, *mut c_void),
        llama_sampler_init_greedy: unsafe extern "C" fn() -> *mut c_void,
        llama_sampler_sample: unsafe extern "C" fn(*mut c_void, *mut c_void, i32) -> i32,
        llama_sampler_accept: unsafe extern "C" fn(*mut c_void, i32),
        llama_sampler_free: unsafe extern "C" fn(*mut c_void),
        llama_get_logits_ith: unsafe extern "C" fn(*const c_void, i32) -> *const f32,
        llama_vocab_n_tokens: unsafe extern "C" fn(*const c_void) -> i32,        // ggml 后端设备
        ggml_backend_load_all_from_path: unsafe extern "C" fn(*const c_char),
        ggml_backend_dev_count: unsafe extern "C" fn() -> usize,
        ggml_backend_dev_get: unsafe extern "C" fn(usize) -> *mut c_void,
        ggml_backend_dev_type: unsafe extern "C" fn(*mut c_void) -> i32,
        ggml_backend_dev_name: unsafe extern "C" fn(*mut c_void) -> *const c_char,
        ggml_backend_dev_init: unsafe extern "C" fn(*mut c_void, *const c_void) -> *mut c_void,
        ggml_backend_free: unsafe extern "C" fn(*mut c_void),
        // libmtmd
        mtmd_context_params_default: unsafe extern "C" fn() -> MtmdContextParams,
        mtmd_init_from_file: unsafe extern "C" fn(*const c_char, *mut c_void, MtmdContextParams) -> *mut c_void,
        mtmd_free: unsafe extern "C" fn(*mut c_void),
        mtmd_get_marker: unsafe extern "C" fn(*const c_void) -> *const c_char,
        mtmd_helper_init_opt_default: unsafe extern "C" fn() -> MtmdHelperInitOpt,
        mtmd_helper_bitmap_init_from_file: unsafe extern "C" fn(*const c_void, *const c_char, bool, MtmdHelperInitOpt) -> MtmdHelperBitmapWrapper,
        mtmd_bitmap_free: unsafe extern "C" fn(*mut c_void),
        mtmd_input_chunks_init: unsafe extern "C" fn() -> *mut c_void,
        mtmd_input_chunks_size: unsafe extern "C" fn(*const c_void) -> usize,
        mtmd_input_chunks_get: unsafe extern "C" fn(*const c_void, usize) -> *const c_void,
        mtmd_input_chunks_free: unsafe extern "C" fn(*mut c_void),
        mtmd_input_chunk_get_type: unsafe extern "C" fn(*const c_void) -> i32,
        mtmd_input_chunk_get_n_tokens: unsafe extern "C" fn(*const c_void) -> usize,
        mtmd_input_chunk_get_n_pos: unsafe extern "C" fn(*const c_void) -> i32,
        mtmd_input_chunk_get_tokens_text: unsafe extern "C" fn(*const c_void, *mut usize) -> *const i32,
        mtmd_tokenize_from_parts: unsafe extern "C" fn(*const c_void, *mut c_void, *const *const MtmdInputPart, usize, bool) -> i32,
        mtmd_batch_init: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
        mtmd_batch_free: unsafe extern "C" fn(*mut c_void),
        mtmd_batch_add_chunk: unsafe extern "C" fn(*mut c_void, *const c_void) -> i32,
        mtmd_batch_encode: unsafe extern "C" fn(*mut c_void) -> i32,
        mtmd_batch_get_output_embd: unsafe extern "C" fn(*mut c_void, *const c_void) -> *mut f32,
        mtmd_helper_eval_chunk_single: unsafe extern "C" fn(*mut c_void, *mut c_void, *const c_void, i32, i32, i32, bool, *mut i32) -> i32,
        mtmd_helper_decode_image_chunk: unsafe extern "C" fn(*mut c_void, *mut c_void, *const c_void, *mut f32, i32, i32, i32, *mut i32, Option<MtmdPostDecodeCallback>, *mut c_void) -> i32,
    }

    #[repr(C)]
    pub struct LlamaModelParams {
        pub devices: *mut c_void,
        pub tensor_buft_overrides: *const c_void,
        pub n_gpu_layers: i32,
        pub split_mode: i32,
        pub load_mode: i32,
        pub lazy_mode: i32,
        pub main_gpu: i32,
        pub tensor_split: *const f32,
        pub progress_callback: Option<unsafe extern "C" fn(f32, *mut c_void) -> bool>,
        pub progress_callback_user_data: *mut c_void,
        pub kv_overrides: *const c_void,
        pub vocab_only: bool,
        pub check_tensors: bool,
        pub use_extra_bufts: bool,
        pub no_host: bool,
        pub no_alloc: bool,
        pub load_mtp: bool,
    }

    #[repr(C)]
    pub struct LlamaContextParams {
        pub n_ctx: u32,
        pub n_batch: u32,
        pub n_ubatch: u32,
        pub n_seq_max: u32,
        pub n_rs_seq: u32,
        pub n_outputs_max: u32,
        pub n_outputs_max_per_seq: u32,
        pub n_threads: i32,
        pub n_threads_batch: i32,
        pub ctx_type: i32,
        pub rope_scaling_type: i32,
        pub pooling_type: i32,
        pub attention_type: i32,
        pub flash_attn_type: i32,
        pub rope_freq_base: f32,
        pub rope_freq_scale: f32,
        pub yarn_ext_factor: f32,
        pub yarn_attn_factor: f32,
        pub yarn_beta_fast: f32,
        pub yarn_beta_slow: f32,
        pub yarn_orig_ctx: u32,
        pub cb_eval: Option<unsafe extern "C" fn(*mut c_void, bool, *mut c_void) -> bool>,
        pub cb_eval_user_data: *mut c_void,
        pub type_k: i32,
        pub type_v: i32,
        pub moe_cache_size: usize,
        pub moe_cache_cpu_share: f32,
        pub abort_callback: Option<unsafe extern "C" fn(*mut c_void) -> bool>,
        pub abort_callback_data: *mut c_void,
        pub embeddings: bool,
        pub offload_kqv: bool,
        pub no_perf: bool,
        pub op_offload: bool,
        pub swa_full: bool,
        pub kv_unified: bool,
        pub samplers: *mut c_void,
        pub n_samplers: usize,
        pub ctx_other: *mut c_void,
    }

    #[repr(C)]
    pub struct LlamaSamplerChainParams {
        pub no_perf: bool,
    }

    /// 一段 embedding 输入。
    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct LlamaEmbd {
        pub data: *const f32,
        pub n_rows: usize,
        pub n_embd: usize,
    }

    #[repr(C)]
    pub struct MtmdContextParams {
        pub use_gpu: bool,
        pub device: *mut c_void,
        pub print_timings: bool,
        pub n_threads: i32,
        pub image_marker: *const c_char,
        pub media_marker: *const c_char,
        pub flash_attn_type: i32,
        pub warmup: bool,
        pub image_min_tokens: i32,
        pub image_max_tokens: i32,
        pub cb_eval: Option<unsafe extern "C" fn(*mut c_void, bool, *mut c_void) -> bool>,
        pub cb_eval_user_data: *mut c_void,
        pub batch_max_tokens: i32,
        pub progress_callback: Option<unsafe extern "C" fn(f32, *mut c_void) -> bool>,
        pub progress_callback_user_data: *mut c_void,
    }

    #[repr(C)]
    pub struct MtmdInputText {
        pub text: *const c_char,
        pub text_len: usize,
        pub add_special: bool,
        pub parse_special: bool,
    }

    #[repr(C)]
    pub struct MtmdInputPart {
        pub text: *const MtmdInputText,
        pub bitmap: *const c_void,
    }

    #[repr(C)]
    pub struct MtmdHelperVideoInitParams {
        pub fps_target: f32,
        pub ffmpeg_bin_dir: *const c_char,
        pub timestamp_interval_ms: i64,
        pub no_soundtrack: bool,
        pub decoder: *const c_void,
    }

    #[repr(C)]
    pub struct MtmdHelperInitOpt {
        pub video_params: MtmdHelperVideoInitParams,
    }

    #[repr(C)]
    pub struct MtmdHelperBitmapWrapper {
        pub bitmap: *mut c_void,
        pub video_ctx: *mut c_void,
    }

    /// mtmd 的解码后回调（本项目不用）。
    pub type MtmdPostDecodeCallback =
        unsafe extern "C" fn(batch: *const c_void, user_data: *mut c_void) -> i32;

    static API: OnceLock<Result<Api, String>> = OnceLock::new();

    /// 首次调用时加载动态库、解析符号并注册 ggml 后端。
    pub fn get() -> Result<&'static Api, String> {
        API.get_or_init(|| unsafe {
            let dirs = dll_dirs();
            let modules = Modules::load(
                &dirs,
                &["llama.dll", "mtmd.dll", "ggml.dll", "ggml-base.dll"],
            )?;
            let api = Api::load(modules)?;
            // Vulkan/CPU 后端是独立 DLL，不显式注册时设备枚举为空，probe 会误判成 CPU。
            if let Some(dir) = dirs.iter().find(|dir| dir.join("llama.dll").exists())
                && let Ok(c_dir) = super::path_to_cstring(dir)
            {
                (api.ggml_backend_load_all_from_path)(c_dir.as_ptr());
                eprintln!(
                    "[vlm] 已从 {} 注册 ggml 后端，设备数 {}",
                    dir.display(),
                    (api.ggml_backend_dev_count)()
                );
            }
            Ok(api)
        })
        .as_ref()
        .map_err(|err| err.clone())
    }

    /// 动态库查找目录：exe 同级优先，开发期回退仓库内目录。
    fn dll_dirs() -> Vec<std::path::PathBuf> {
        let mut dirs = Vec::new();
        if let Ok(exe) = std::env::current_exe()
            && let Some(dir) = exe.parent()
        {
            dirs.push(dir.to_path_buf());
        }
        dirs.push(
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("target")
                .join("llama")
                .join("prebuilt"),
        );
        dirs
    }
}

/// 运行时加载 Windows 动态库并按名取符号。
mod dll {
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Path, PathBuf};

    use windows_sys::Win32::Foundation::{GetLastError, HMODULE};
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW,
    };

    /// 已加载的模块集合，符号按加载顺序查找。
    pub struct Modules {
        handles: Vec<HMODULE>,
    }

    impl Modules {
        /// 从候选目录里依次加载同名 DLL。
        pub fn load(dirs: &[PathBuf], names: &[&str]) -> Result<Self, String> {
            let mut handles = Vec::new();
            for name in names {
                let mut last = String::new();
                let mut ok = false;
                for dir in dirs {
                    match load_one(&dir.join(name)) {
                        Ok(handle) => {
                            eprintln!("[vlm] 已加载动态库 {}", dir.join(name).display());
                            handles.push(handle);
                            ok = true;
                            break;
                        }
                        Err(err) => last = err,
                    }
                }
                if !ok {
                    return Err(format!("加载 {name} 失败：{last}"));
                }
            }
            Ok(Self { handles })
        }

        /// 按名查找符号的地址，找不到时返回错误。
        pub fn sym_addr(&self, name: &str) -> Result<usize, String> {
            // 显式补 NUL，避免依赖字面量的结尾零字节
            let mut buf = name.as_bytes().to_vec();
            buf.push(0);
            for handle in &self.handles {
                let addr = unsafe { GetProcAddress(*handle, buf.as_ptr()) };
                let raw = addr.map(|func| func as usize).unwrap_or(0);
                if raw != 0 {
                    return Ok(raw);
                }
            }
            let err = unsafe { GetLastError() };
            Err(format!("动态库中找不到符号 {name}（GetLastError={err}）"))
        }
    }

    /// 加载单个 DLL；用 ALTERED_SEARCH_PATH 让依赖从同目录解析。
    fn load_one(path: &Path) -> Result<HMODULE, String> {
        let wide: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let handle = unsafe {
            LoadLibraryExW(
                wide.as_ptr(),
                std::ptr::null_mut(),
                LOAD_WITH_ALTERED_SEARCH_PATH,
            )
        };
        if handle.is_null() {
            return Err(format!("找不到 {}", path.display()));
        }
        Ok(handle)
    }
}
