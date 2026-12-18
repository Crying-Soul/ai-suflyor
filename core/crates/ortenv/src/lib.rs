//! One process-wide ONNX Runtime environment shared by VAD and end-of-turn sessions.
//! ort 2.0 permits a single environment per process; VAD and EOT load on different threads.

use std::sync::OnceLock;

use anyhow::{Result, anyhow};
use ort::environment::Environment;

pub fn env() -> Result<&'static Environment> {
    static ENV: OnceLock<Result<Environment, String>> = OnceLock::new();
    ENV.get_or_init(|| ort::init().with_name("suflyor-core").build().map_err(|e| e.to_string())).as_ref().map_err(|e| anyhow!("ort init: {e}"))
}
