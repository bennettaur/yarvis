//! Verbose tracing for the memory subsystem (embedder selection, provider
//! calls, store operations, health), off unless `YARVIS_DEBUG_MEMORY` is set.
//! The flag is read at call time, so toggling it takes effect without a
//! restart.

use std::future::Future;
use std::time::Instant;

use yarvis_llm::error::{LlmError, describe_error};

use super::{is_js_space, utf16_len, utf16_prefix};

pub fn memory_debug_enabled() -> bool {
    // `var_os`, so a value that isn't UTF-8 still counts as set.
    let value = std::env::var_os("YARVIS_DEBUG_MEMORY");
    debug_flag_enabled(value.as_deref().map(|v| v.to_str().unwrap_or("1")))
}

/// Whether a value of `YARVIS_DEBUG_MEMORY` turns tracing on: anything but
/// unset, empty, `0` or `false`.
pub fn debug_flag_enabled(value: Option<&str>) -> bool {
    value.is_some_and(|v| !v.is_empty() && v != "0" && v != "false")
}

/// The subsystem a debug line is about: the embedder or the store around it.
#[derive(Debug, Clone, Copy)]
pub enum DebugScope {
    Memory,
    Embedder,
}

impl DebugScope {
    fn as_str(self) -> &'static str {
        match self {
            Self::Memory => "memory",
            Self::Embedder => "embedder",
        }
    }
}

/// Logs a line when tracing is on. `message` is only built then.
pub fn memory_debug(scope: DebugScope, message: impl FnOnce() -> String) {
    if memory_debug_enabled() {
        tracing::info!("[{}] {}", scope.as_str(), message());
    }
}

/// Times an embedding provider call and logs its shape (from `summarize`) and
/// latency, or the redacted error, then returns the result untouched. With
/// tracing off the call runs with no added work.
pub async fn trace_embed_call<T>(
    label: impl FnOnce() -> String,
    run: impl Future<Output = Result<T, LlmError>>,
    summarize: impl FnOnce(&T) -> String,
) -> Result<T, LlmError> {
    if !memory_debug_enabled() {
        return run.await;
    }
    let label = label();
    let start = Instant::now();
    let result = run.await;
    let ms = start.elapsed().as_millis();
    match &result {
        Ok(value) => memory_debug(DebugScope::Embedder, || {
            format!("{label} -> {} ({ms}ms)", summarize(value))
        }),
        // `describe_error` keeps the message but strips URLs and response
        // bodies, which can carry the API key.
        Err(e) => memory_debug(DebugScope::Embedder, || {
            format!("{label} FAILED ({ms}ms): {}", describe_error(e))
        }),
    }
    result
}

/// A vector's dimension and L2 norm.
pub fn vector_summary(vector: &[f32]) -> String {
    let norm = vector
        .iter()
        .map(|v| f64::from(*v) * f64::from(*v))
        .sum::<f64>()
        .sqrt();
    format!("dim={} norm={norm:.2}", vector.len())
}

/// A short, single-line preview of user text. `max` counts UTF-16 units, as
/// the sidecar's `slice` did.
pub fn preview(text: &str, max: usize) -> String {
    let one_line = text
        .split(is_js_space)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if utf16_len(&one_line) > max {
        format!("{}…", utf16_prefix(&one_line, max))
    } else {
        one_line
    }
}
