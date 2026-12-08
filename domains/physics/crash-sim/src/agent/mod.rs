//! Agent-facing session: describe a scenario, run it headless, read the CSV evidence,
//! and compare a run with reference data.
//!
//! `crash-sim agent` is JSON-RPC 2.0, one object per line. `crash-sim agent --mcp` is
//! the same operations as MCP tools. The text contract is `docs/AGENT.md`.
//!
//! This module calls the existing solvers and the existing pulse metrics. It does not
//! define crash margins and it does not score the Stage 6 pulse report. A comparison
//! is `unjudged` until the caller sends margins.

mod compare;
mod rpc;
mod run;
mod scenario;

pub use rpc::{reply, run_cli, Mode, Session};

use serde_json::{Map, Value};
use std::path::{Component, Path, PathBuf};

/// Longest request line, in bytes. A longer line is refused and discarded.
pub const MAX_LINE_BYTES: usize = 4 * 1024 * 1024;
/// Most output steps one `sim_run` will take. The sample at t = 0 is extra.
pub const MAX_OUTPUT_STEPS: u64 = 20_000;
/// Largest `.bsn` text accepted inline or from a path.
pub const MAX_BSN_BYTES: usize = 2 * 1024 * 1024;
/// Largest other file (CSV, pulse) accepted from a path.
pub const MAX_FILE_BYTES: usize = 8 * 1024 * 1024;
/// Largest CSV or canonical body inlined in a JSON result. Larger text is hashed and omitted.
pub const MAX_CSV_INLINE: usize = 64 * 1024;
/// Most acceleration samples accepted in one comparison.
pub const MAX_PULSE_SAMPLES: usize = 50_000;
/// Most nodes a JSON scenario spec may list. A `.bsn` path is not under this cap.
pub const MAX_SPEC_NODES: usize = 512;
/// Most beams a JSON scenario spec may list.
pub const MAX_SPEC_BEAMS: usize = 2_048;

pub const PARSE_ERROR: i64 = -32700;
pub const INVALID_REQUEST: i64 = -32600;
pub const METHOD_NOT_FOUND: i64 = -32601;
pub const INVALID_PARAMS: i64 = -32602;
/// A well-formed request the simulation refused, or a run that did not finish.
pub const RUN_REFUSED: i64 = -32000;

/// A failure an agent can read. `data` is optional evidence (a partial run).
#[derive(Debug)]
pub struct AgentError {
    pub code: i64,
    pub message: String,
    pub data: Option<Value>,
}

impl AgentError {
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        AgentError {
            code,
            message: message.into(),
            data: None,
        }
    }

    pub fn params(message: impl Into<String>) -> Self {
        Self::new(INVALID_PARAMS, message)
    }

    pub fn refused(message: impl Into<String>) -> Self {
        Self::new(RUN_REFUSED, message)
    }
}

impl std::fmt::Display for AgentError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for AgentError {}

/// Run one agent method. `params` is a JSON object, or null for an empty object.
pub fn call(method: &str, params: &Value, root: &Path) -> Result<Value, AgentError> {
    let params = match params {
        Value::Null => Value::Object(Map::new()),
        Value::Object(_) => params.clone(),
        _ => return Err(AgentError::params("params must be a JSON object")),
    };
    match method {
        "scenario_describe" => scenario::describe(&params, root),
        "sim_run" => run::sim_run(&params, root),
        "results_read" => run::results_read(&params, root),
        "compare_reference" => compare::reference(&params, root),
        "compare_runs" => compare::runs(&params, root),
        other => Err(AgentError::new(
            METHOD_NOT_FOUND,
            format!("unknown method {other}"),
        )),
    }
}

pub(crate) fn object(params: &Value) -> Result<Map<String, Value>, AgentError> {
    match params {
        Value::Object(map) => Ok(map.clone()),
        _ => Err(AgentError::params("params must be a JSON object")),
    }
}

pub(crate) fn take_bool(
    map: &mut Map<String, Value>,
    key: &str,
) -> Result<Option<bool>, AgentError> {
    match map.remove(key) {
        None => Ok(None),
        Some(Value::Bool(v)) => Ok(Some(v)),
        Some(_) => Err(AgentError::params(format!("{key} must be a boolean"))),
    }
}

pub(crate) fn take_f64(map: &mut Map<String, Value>, key: &str) -> Result<Option<f64>, AgentError> {
    match map.remove(key) {
        None => Ok(None),
        Some(Value::Number(n)) => n
            .as_f64()
            .filter(|v| v.is_finite())
            .map(Some)
            .ok_or_else(|| AgentError::params(format!("{key} must be a finite number"))),
        Some(_) => Err(AgentError::params(format!("{key} must be a number"))),
    }
}

pub(crate) fn take_u32(map: &mut Map<String, Value>, key: &str) -> Result<Option<u32>, AgentError> {
    match map.remove(key) {
        None => Ok(None),
        Some(Value::Number(n)) => {
            let v = n
                .as_u64()
                .filter(|v| *v <= u32::MAX as u64)
                .ok_or_else(|| {
                    AgentError::params(format!("{key} must be an integer from 0 to {}", u32::MAX))
                })?;
            Ok(Some(v as u32))
        }
        Some(_) => Err(AgentError::params(format!("{key} must be a number"))),
    }
}

pub(crate) fn take_string(
    map: &mut Map<String, Value>,
    key: &str,
) -> Result<Option<String>, AgentError> {
    match map.remove(key) {
        None => Ok(None),
        Some(Value::String(s)) => Ok(Some(s)),
        Some(_) => Err(AgentError::params(format!("{key} must be a string"))),
    }
}

pub(crate) fn finish_params(map: &Map<String, Value>) -> Result<(), AgentError> {
    if let Some(key) = map.keys().next() {
        return Err(AgentError::params(format!("unknown parameter {key}")));
    }
    Ok(())
}

pub(crate) fn json_f64(value: f64) -> Result<Value, AgentError> {
    let number = serde_json::Number::from_f64(value)
        .ok_or_else(|| AgentError::refused(format!("result is not a finite number ({value})")))?;
    Ok(Value::Number(number))
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(bytes);
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

fn secret_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower == ".env"
        || lower == ".envrc"
        || lower.starts_with(".env.")
        || lower.starts_with(".env-")
        || lower.starts_with(".env_")
}

/// Resolve `rel` inside `root`. Absolute paths, `..`, drive prefixes and secret file names are refused.
pub(crate) fn resolve(root: &Path, rel: &str) -> Result<PathBuf, AgentError> {
    if rel.is_empty() {
        return Err(AgentError::params("path is empty"));
    }
    if rel.chars().any(|c| c.is_control()) {
        return Err(AgentError::params("path contains a control character"));
    }
    if rel.contains('\\') || rel.contains(':') {
        return Err(AgentError::params(
            "path must use '/' separators and must not include a drive prefix",
        ));
    }
    let path = Path::new(rel);
    if path.is_absolute() {
        return Err(AgentError::params(
            "path must be relative to the working directory",
        ));
    }
    for component in path.components() {
        match component {
            Component::Normal(part) => {
                let name = part.to_string_lossy();
                if secret_name(&name) {
                    return Err(AgentError::params(
                        "path names a secret file and is not read",
                    ));
                }
            }
            Component::CurDir => {}
            Component::ParentDir => {
                return Err(AgentError::params("path must not contain '..'"));
            }
            _ => {
                return Err(AgentError::params(
                    "path must be relative to the working directory",
                ));
            }
        }
    }
    Ok(root.join(path))
}

pub(crate) fn read_bytes(root: &Path, rel: &str, max: usize) -> Result<Vec<u8>, AgentError> {
    let path = resolve(root, rel)?;
    let root_abs = root
        .canonicalize()
        .map_err(|e| AgentError::refused(format!("working directory cannot be resolved: {e}")))?;
    if !path.exists() {
        return Err(AgentError::params(format!("cannot read {rel}: not found")));
    }
    let file_abs = path
        .canonicalize()
        .map_err(|e| AgentError::params(format!("cannot read {rel}: {e}")))?;
    if !file_abs.starts_with(&root_abs) {
        return Err(AgentError::params("path escapes the working directory"));
    }
    let meta = std::fs::metadata(&file_abs)
        .map_err(|e| AgentError::params(format!("cannot read {rel}: {e}")))?;
    if !meta.is_file() {
        return Err(AgentError::params(format!("{rel} is not a file")));
    }
    if meta.len() > max as u64 {
        return Err(AgentError::params(format!(
            "{rel} is {} bytes; the limit is {max}",
            meta.len()
        )));
    }
    std::fs::read(&file_abs).map_err(|e| AgentError::params(format!("cannot read {rel}: {e}")))
}

pub(crate) fn read_text(root: &Path, rel: &str, max: usize) -> Result<String, AgentError> {
    let bytes = read_bytes(root, rel, max)?;
    String::from_utf8(bytes).map_err(|_| AgentError::params(format!("{rel} is not UTF-8")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_of_abc_matches_the_known_digest() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
