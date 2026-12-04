//! 进程级共享的 ONNX Runtime 环境。
//!
//! ort 每进程只允许一个 Environment（内部 OnceLock 写入后无法清空），
//! 重复 build 必然失败，所以 OCR 的多个会话必须共用同一个环境。

use std::sync::{Mutex, OnceLock};

use ndarray::Array1;
use ort::environment::Environment;
use ort::session::Session;
use ort::value::TensorRef;

/// DirectML 探测用最小 ONNX 模型：单个 Identity 节点（73 字节）。
const PROBE_MODEL: &[u8] = &[
    0x08, 0x08, 0x3a, 0x3f, 0x0a, 0x14, 0x0a, 0x01, 0x78, 0x12, 0x01, 0x79, 0x1a, 0x02, 0x69, 0x64,
    0x22, 0x08, 0x49, 0x64, 0x65, 0x6e, 0x74, 0x69, 0x74, 0x79, 0x12, 0x05, 0x70, 0x72, 0x6f, 0x62,
    0x65, 0x5a, 0x0f, 0x0a, 0x01, 0x78, 0x12, 0x0a, 0x0a, 0x08, 0x08, 0x01, 0x12, 0x04, 0x0a, 0x02,
    0x08, 0x01, 0x62, 0x0f, 0x0a, 0x01, 0x79, 0x12, 0x0a, 0x0a, 0x08, 0x08, 0x01, 0x12, 0x04, 0x0a,
    0x02, 0x08, 0x01, 0x42, 0x04, 0x0a, 0x00, 0x10, 0x11
];

/// 进程内唯一的 ONNX Runtime 环境。
static ENV: OnceLock<Environment> = OnceLock::new();

/// 首次初始化的串行锁：拿到锁后复查一次，避免并发重复 build 被 ort 拒绝。
static BUILD_LOCK: Mutex<()> = Mutex::new(());

/// 取进程内共享的 ONNX Runtime 环境；首次调用时创建。
pub fn shared() -> Result<&'static Environment, String> {
    if let Some(env) = ENV.get() {
        return Ok(env);
    }
    let _guard = BUILD_LOCK.lock().unwrap_or_else(|err| err.into_inner());
    if let Some(env) = ENV.get() {
        return Ok(env);
    }
    let env = ort::init()
        .with_name("photo-viewer")
        .build()
        .map_err(|e| format!("初始化 ONNX Runtime 失败：{e}"))?;
    let _ = ENV.set(env);
    ENV.get()
        .ok_or_else(|| "初始化 ONNX Runtime 失败：环境写入异常".to_string())
}

/// DirectML 是否可用：用微型模型建会话并跑一次，进程内只探测一次。
pub fn directml_available() -> bool {
    static CACHE: OnceLock<bool> = OnceLock::new();
    *CACHE.get_or_init(|| {
        let Ok(env) = shared() else {
            return false;
        };
        let Ok(builder) = Session::builder(&env) else {
            return false;
        };
        let Ok(mut builder) =
            builder.with_execution_providers([ort::ep::DirectML::default().build()])
        else {
            eprintln!("[ort] DirectML 执行提供程序不可用");
            return false;
        };
        let mut session = match builder.commit_from_memory(PROBE_MODEL) {
            Ok(session) => session,
            Err(err) => {
                eprintln!("[ort] DirectML 探测会话创建失败：{err}");
                return false;
            }
        };
        let input = Array1::<f32>::zeros(1);
        let ok = match session.run(ort::inputs!["x" => TensorRef::from_array_view(&input).unwrap()]) {
            Ok(_) => true,
            Err(err) => {
                eprintln!("[ort] DirectML 探测推理失败：{err}");
                false
            }
        };
        if ok {
            eprintln!("[ort] DirectML 探测成功");
        }
        ok
    })
}
