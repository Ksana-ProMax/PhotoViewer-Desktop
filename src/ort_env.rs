//! 进程级共享的 ONNX Runtime 环境。
//!
//! ort 每进程只允许一个 Environment（内部 OnceLock 写入后无法清空），
//! 重复 build 必然失败，所以 OCR 的多个会话必须共用同一个环境。

use std::sync::{Mutex, OnceLock};

use ort::environment::Environment;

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
