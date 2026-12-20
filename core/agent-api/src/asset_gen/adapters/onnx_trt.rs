//! ONNX Runtime / TensorRT asset-generation adapter supporting CLI runner and local HTTP modes.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use crate::asset_gen::provider::AssetGenProvider;
use crate::asset_gen::types::{
    AssetGenArtifact, AssetGenArtifactKind, AssetGenCapabilities, AssetGenError,
    AssetGenErrorKind, AssetGenHealth, AssetGenHealthState, AssetGenJobId, AssetGenJobState,
    AssetGenJobStatus, AssetGenOperation, AssetGenProviderInfo, AssetGenResponse, EditImageRequest,
    GenerateImageRequest, ImageTo3dRequest, RemoveBgRequest,
};
use crate::json::{JsonValue, parse_json, to_json_canonical};

use super::http::{
    DEFAULT_HEALTH_TIMEOUT_MS, DEFAULT_OP_TIMEOUT_MS, HttpClient, MAX_RESPONSE_BYTES,
    base64_decode, base64_encode, join_url, map_io_error, percent_encode_query,
};

const MAX_STDERR_BYTES: usize = 64 * 1024;
const MAX_ARTIFACTS_PER_RESPONSE: usize = 16;
const MAX_TOTAL_ARTIFACT_BYTES: usize = 32 * 1024 * 1024;
const ERROR_SNIPPET_BYTES: usize = 512;
const POLL_INTERVAL: Duration = Duration::from_millis(5);
const READ_CHUNK_BYTES: usize = 8192;

#[derive(Clone, Copy)]
enum ArtifactFilePolicy<'a> {
    DisabledHttp,
    CliWorkDir(Option<&'a Path>),
}

/// Transport configuration for [`OnnxTrtAdapter`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OnnxTrtTransport {
    /// Invoke a local CLI executable exchanging single-line JSON over stdin/stdout.
    Cli {
        binary: String,
        base_args: Vec<String>,
        work_dir: Option<PathBuf>,
        timeout_ms: u64,
    },
    /// Talk to a local HTTP inference service.
    Http { base_url: String, timeout_ms: u64 },
}

/// Configuration for [`OnnxTrtAdapter`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OnnxTrtConfig {
    pub id: String,
    pub display_name: String,
    pub transport: OnnxTrtTransport,
    pub capabilities: AssetGenCapabilities,
}

impl OnnxTrtConfig {
    /// Creates a CLI-transport configuration with default capabilities and timeout.
    pub fn cli(
        id: impl Into<String>,
        binary: impl Into<String>,
        base_args: Vec<String>,
    ) -> Self {
        Self {
            id: id.into(),
            display_name: "ONNX/TensorRT (CLI)".to_string(),
            transport: OnnxTrtTransport::Cli {
                binary: binary.into(),
                base_args,
                work_dir: None,
                timeout_ms: DEFAULT_OP_TIMEOUT_MS,
            },
            capabilities: default_capabilities(),
        }
    }

    /// Creates an HTTP-transport configuration with default capabilities and timeout.
    pub fn http(id: impl Into<String>, base_url: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            display_name: "ONNX/TensorRT (HTTP)".to_string(),
            transport: OnnxTrtTransport::Http {
                base_url: base_url.into(),
                timeout_ms: DEFAULT_OP_TIMEOUT_MS,
            },
            capabilities: default_capabilities(),
        }
    }
}

fn default_capabilities() -> AssetGenCapabilities {
    AssetGenCapabilities {
        generate_image: true,
        edit_image: true,
        image_to_3d: true,
        remove_bg: true,
        async_jobs: true,
        cancellation: true,
        max_resolution: [2048, 2048],
        supported_image_formats: vec!["png".to_string(), "webp".to_string()],
        supported_mesh_formats: vec!["glb".to_string(), "obj".to_string()],
    }
}

/// External adapter for ONNX Runtime / TensorRT inference backends.
#[derive(Debug, Clone)]
pub struct OnnxTrtAdapter {
    config: OnnxTrtConfig,
}

impl OnnxTrtAdapter {
    /// Creates a new adapter from `config`.
    #[must_use]
    pub fn new(config: OnnxTrtConfig) -> Self {
        Self { config }
    }

    /// Returns the adapter configuration.
    #[must_use]
    pub fn config(&self) -> &OnnxTrtConfig {
        &self.config
    }

    fn provider_id(&self) -> &str {
        &self.config.id
    }

    fn ensure_supported(&self, op: AssetGenOperation) -> Result<(), AssetGenError> {
        if !self.config.capabilities.supports(op) {
            return Err(AssetGenError::unsupported(Some(self.provider_id()), op));
        }
        Ok(())
    }

    fn execute_infer(
        &self,
        op: AssetGenOperation,
        payload: &JsonValue,
    ) -> Result<AssetGenResponse, AssetGenError> {
        let pid = self.provider_id();
        let (value, file_policy) = match &self.config.transport {
            OnnxTrtTransport::Cli {
                binary,
                base_args,
                work_dir,
                timeout_ms,
            } => {
                let value =
                    run_cli_json(pid, binary, base_args, work_dir.as_deref(), *timeout_ms, payload)?;
                (value, ArtifactFilePolicy::CliWorkDir(work_dir.as_deref()))
            }
            OnnxTrtTransport::Http {
                base_url,
                timeout_ms,
            } => {
                let url = join_url(base_url, "/v1/infer");
                let client = HttpClient::with_timeout_ms(*timeout_ms);
                let value = client.post_json_expect_ok(&url, payload, Some(pid))?;
                (value, ArtifactFilePolicy::DisabledHttp)
            }
        };
        parse_infer_response(pid, op, &value, file_policy)
    }

    fn health_check_cli(
        &self,
        binary: &str,
        base_args: &[String],
        work_dir: Option<&Path>,
        timeout_ms: u64,
    ) -> AssetGenHealth {
        let pid = self.provider_id();
        let start = Instant::now();
        let mut req = BTreeMap::new();
        req.insert("op".to_string(), JsonValue::String("health".to_string()));
        let probe_timeout_ms = timeout_ms.clamp(1, DEFAULT_HEALTH_TIMEOUT_MS);
        match run_cli_json(
            pid,
            binary,
            base_args,
            work_dir,
            probe_timeout_ms,
            &JsonValue::Object(req),
        ) {
            Ok(value) => parse_health_value(pid, &value, elapsed_ms(start)),
            Err(err) => {
                let state = match err.kind {
                    AssetGenErrorKind::Offline
                    | AssetGenErrorKind::Timeout
                    | AssetGenErrorKind::Transport => AssetGenHealthState::Offline,
                    _ => AssetGenHealthState::Degraded,
                };
                AssetGenHealth {
                    provider_id: pid.to_string(),
                    state,
                    latency_ms: Some(elapsed_ms(start)),
                    message: err.message,
                    active_jobs: 0,
                }
            }
        }
    }

    fn health_check_http(&self, base_url: &str, timeout_ms: u64) -> AssetGenHealth {
        let pid = self.provider_id();
        let start = Instant::now();
        let url = join_url(base_url, "/health");
        let probe_timeout_ms = timeout_ms.clamp(1, DEFAULT_HEALTH_TIMEOUT_MS);
        let client = HttpClient::with_timeout_ms(probe_timeout_ms);
        match client.get(&url, Some(pid)) {
            Ok(resp) => {
                let ms = elapsed_ms(start);
                if (200..300).contains(&resp.status_code) {
                    if let Ok(value) = resp.json(Some(pid)) {
                        parse_health_value(pid, &value, ms)
                    } else {
                        AssetGenHealth {
                            provider_id: pid.to_string(),
                            state: AssetGenHealthState::Healthy,
                            latency_ms: Some(ms),
                            message: format!(
                                "onnx_trt HTTP service responded with HTTP {}",
                                resp.status_code
                            ),
                            active_jobs: 0,
                        }
                    }
                } else {
                    let snippet = truncate_utf8_snippet(&resp.body, ERROR_SNIPPET_BYTES);
                    let message = if snippet.is_empty() {
                        format!("onnx_trt health check returned HTTP {}", resp.status_code)
                    } else {
                        format!(
                            "onnx_trt health check returned HTTP {}: {snippet}",
                            resp.status_code
                        )
                    };
                    AssetGenHealth {
                        provider_id: pid.to_string(),
                        state: AssetGenHealthState::Degraded,
                        latency_ms: Some(ms),
                        message,
                        active_jobs: 0,
                    }
                }
            }
            Err(err) => AssetGenHealth {
                provider_id: pid.to_string(),
                state: AssetGenHealthState::Offline,
                latency_ms: Some(elapsed_ms(start)),
                message: err.message,
                active_jobs: 0,
            },
        }
    }
}

impl AssetGenProvider for OnnxTrtAdapter {
    fn info(&self) -> AssetGenProviderInfo {
        let endpoint = match &self.config.transport {
            OnnxTrtTransport::Cli { binary, .. } => Some(binary.clone()),
            OnnxTrtTransport::Http { base_url, .. } => Some(base_url.clone()),
        };
        AssetGenProviderInfo {
            id: self.config.id.clone(),
            display_name: self.config.display_name.clone(),
            kind: "onnx_trt".to_string(),
            endpoint,
            capabilities: self.config.capabilities.clone(),
        }
    }

    fn health_check(&self) -> AssetGenHealth {
        match &self.config.transport {
            OnnxTrtTransport::Cli {
                binary,
                base_args,
                work_dir,
                timeout_ms,
            } => self.health_check_cli(binary, base_args, work_dir.as_deref(), *timeout_ms),
            OnnxTrtTransport::Http {
                base_url,
                timeout_ms,
            } => self.health_check_http(base_url, *timeout_ms),
        }
    }

    fn generate_image(
        &self,
        req: &GenerateImageRequest,
    ) -> Result<AssetGenResponse, AssetGenError> {
        req.validate()?;
        let op = AssetGenOperation::GenerateImage;
        self.ensure_supported(op)?;
        let payload = build_generate_image_payload(req);
        self.execute_infer(op, &payload)
    }

    fn edit_image(&self, req: &EditImageRequest) -> Result<AssetGenResponse, AssetGenError> {
        req.validate()?;
        let op = AssetGenOperation::EditImage;
        self.ensure_supported(op)?;
        let payload = build_edit_image_payload(req);
        self.execute_infer(op, &payload)
    }

    fn image_to_3d(&self, req: &ImageTo3dRequest) -> Result<AssetGenResponse, AssetGenError> {
        req.validate()?;
        let op = AssetGenOperation::ImageTo3d;
        self.ensure_supported(op)?;
        let payload = build_image_to_3d_payload(req);
        self.execute_infer(op, &payload)
    }

    fn remove_bg(&self, req: &RemoveBgRequest) -> Result<AssetGenResponse, AssetGenError> {
        req.validate()?;
        let op = AssetGenOperation::RemoveBg;
        self.ensure_supported(op)?;
        let payload = build_remove_bg_payload(req);
        self.execute_infer(op, &payload)
    }

    fn job_status(&self, job_id: &AssetGenJobId) -> Result<AssetGenJobStatus, AssetGenError> {
        if job_id.as_ref().trim().is_empty() {
            return Err(AssetGenError::invalid_request("job_id must not be blank"));
        }
        let pid = self.provider_id();
        let (value, file_policy) = match &self.config.transport {
            OnnxTrtTransport::Cli {
                binary,
                base_args,
                work_dir,
                timeout_ms,
            } => {
                let mut map = BTreeMap::new();
                map.insert("op".to_string(), JsonValue::String("job_status".to_string()));
                map.insert(
                    "job_id".to_string(),
                    JsonValue::String(job_id.as_ref().to_string()),
                );
                let value = run_cli_json(
                    pid,
                    binary,
                    base_args,
                    work_dir.as_deref(),
                    *timeout_ms,
                    &JsonValue::Object(map),
                )?;
                (value, ArtifactFilePolicy::CliWorkDir(work_dir.as_deref()))
            }
            OnnxTrtTransport::Http {
                base_url,
                timeout_ms,
            } => {
                let path = format!("/v1/jobs/{}", percent_encode_query(job_id.as_ref()));
                let url = join_url(base_url, &path);
                let client = HttpClient::with_timeout_ms(*timeout_ms);
                let resp = client.get(&url, Some(pid))?;
                let value = parse_job_http_response(pid, job_id, &resp)?;
                (value, ArtifactFilePolicy::DisabledHttp)
            }
        };
        parse_job_status(pid, job_id, &value, None, file_policy)
    }

    fn cancel_job(&self, job_id: &AssetGenJobId) -> Result<AssetGenJobStatus, AssetGenError> {
        if job_id.as_ref().trim().is_empty() {
            return Err(AssetGenError::invalid_request("job_id must not be blank"));
        }
        let pid = self.provider_id();
        let (value, file_policy) = match &self.config.transport {
            OnnxTrtTransport::Cli {
                binary,
                base_args,
                work_dir,
                timeout_ms,
            } => {
                let mut map = BTreeMap::new();
                map.insert("op".to_string(), JsonValue::String("cancel_job".to_string()));
                map.insert(
                    "job_id".to_string(),
                    JsonValue::String(job_id.as_ref().to_string()),
                );
                let value = run_cli_json(
                    pid,
                    binary,
                    base_args,
                    work_dir.as_deref(),
                    *timeout_ms,
                    &JsonValue::Object(map),
                )?;
                (value, ArtifactFilePolicy::CliWorkDir(work_dir.as_deref()))
            }
            OnnxTrtTransport::Http {
                base_url,
                timeout_ms,
            } => {
                let path = format!("/v1/jobs/{}", percent_encode_query(job_id.as_ref()));
                let url = join_url(base_url, &path);
                let client = HttpClient::with_timeout_ms(*timeout_ms);
                let resp = client.delete(&url, Some(pid))?;
                let value = parse_job_http_response(pid, job_id, &resp)?;
                (value, ArtifactFilePolicy::DisabledHttp)
            }
        };
        parse_job_status(
            pid,
            job_id,
            &value,
            Some(AssetGenJobState::Cancelled),
            file_policy,
        )
    }
}

fn elapsed_ms(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn u64_to_json(value: u64) -> JsonValue {
    i64::try_from(value)
        .map(JsonValue::Int)
        .unwrap_or_else(|_| JsonValue::String(value.to_string()))
}

fn opt_u64_to_json(value: Option<u64>) -> JsonValue {
    value.map_or(JsonValue::Null, u64_to_json)
}

fn opt_u32_to_json(value: Option<u32>) -> JsonValue {
    value.map_or(JsonValue::Null, |v| JsonValue::Int(i64::from(v)))
}

fn opt_str_to_json(value: Option<&str>) -> JsonValue {
    value.map_or(JsonValue::Null, |s| JsonValue::String(s.to_owned()))
}

fn str_map_to_json(map: &BTreeMap<String, String>) -> JsonValue {
    let mut obj = BTreeMap::new();
    for (k, v) in map {
        obj.insert(k.clone(), JsonValue::String(v.clone()));
    }
    JsonValue::Object(obj)
}

fn build_generate_image_payload(req: &GenerateImageRequest) -> JsonValue {
    let mut map = BTreeMap::new();
    map.insert(
        "op".to_string(),
        JsonValue::String(AssetGenOperation::GenerateImage.as_str().to_string()),
    );
    map.insert("prompt".to_string(), JsonValue::String(req.prompt.clone()));
    map.insert(
        "negative_prompt".to_string(),
        opt_str_to_json(req.negative_prompt.as_deref()),
    );
    map.insert("width".to_string(), JsonValue::Int(i64::from(req.width)));
    map.insert("height".to_string(), JsonValue::Int(i64::from(req.height)));
    map.insert("seed".to_string(), opt_u64_to_json(req.seed));
    map.insert("steps".to_string(), opt_u32_to_json(req.steps));
    map.insert(
        "guidance_scale".to_string(),
        req.guidance_scale
            .map_or(JsonValue::Null, |g| JsonValue::Float(f64::from(g))),
    );
    map.insert("format".to_string(), JsonValue::String(req.format.clone()));
    map.insert("extra".to_string(), str_map_to_json(&req.extra));
    JsonValue::Object(map)
}

fn build_edit_image_payload(req: &EditImageRequest) -> JsonValue {
    let mut map = BTreeMap::new();
    map.insert(
        "op".to_string(),
        JsonValue::String(AssetGenOperation::EditImage.as_str().to_string()),
    );
    map.insert(
        "source_image_base64".to_string(),
        JsonValue::String(base64_encode(&req.source_image)),
    );
    map.insert(
        "mask_image_base64".to_string(),
        req.mask_image
            .as_deref()
            .map_or(JsonValue::Null, |m| JsonValue::String(base64_encode(m))),
    );
    map.insert("prompt".to_string(), JsonValue::String(req.prompt.clone()));
    map.insert(
        "strength".to_string(),
        JsonValue::Float(f64::from(req.strength)),
    );
    map.insert("seed".to_string(), opt_u64_to_json(req.seed));
    map.insert("steps".to_string(), opt_u32_to_json(req.steps));
    map.insert("format".to_string(), JsonValue::String(req.format.clone()));
    map.insert("extra".to_string(), str_map_to_json(&req.extra));
    JsonValue::Object(map)
}

fn build_image_to_3d_payload(req: &ImageTo3dRequest) -> JsonValue {
    let mut map = BTreeMap::new();
    map.insert(
        "op".to_string(),
        JsonValue::String(AssetGenOperation::ImageTo3d.as_str().to_string()),
    );
    map.insert(
        "source_image_base64".to_string(),
        JsonValue::String(base64_encode(&req.source_image)),
    );
    map.insert(
        "prompt".to_string(),
        opt_str_to_json(req.prompt.as_deref()),
    );
    map.insert(
        "target_polycount".to_string(),
        opt_u32_to_json(req.target_polycount),
    );
    map.insert("seed".to_string(), opt_u64_to_json(req.seed));
    map.insert(
        "mesh_format".to_string(),
        JsonValue::String(req.mesh_format.clone()),
    );
    map.insert(
        "generate_textures".to_string(),
        JsonValue::Bool(req.generate_textures),
    );
    map.insert("extra".to_string(), str_map_to_json(&req.extra));
    JsonValue::Object(map)
}

fn build_remove_bg_payload(req: &RemoveBgRequest) -> JsonValue {
    let mut map = BTreeMap::new();
    map.insert(
        "op".to_string(),
        JsonValue::String(AssetGenOperation::RemoveBg.as_str().to_string()),
    );
    map.insert(
        "source_image_base64".to_string(),
        JsonValue::String(base64_encode(&req.source_image)),
    );
    map.insert(
        "alpha_matting".to_string(),
        JsonValue::Bool(req.alpha_matting),
    );
    map.insert("format".to_string(), JsonValue::String(req.format.clone()));
    map.insert("extra".to_string(), str_map_to_json(&req.extra));
    JsonValue::Object(map)
}

enum ReadBoundedError {
    TooLarge(usize),
    Io(io::Error),
}

fn read_bounded<R: Read>(mut reader: R, limit: usize) -> Result<Vec<u8>, ReadBoundedError> {
    let mut buf = Vec::new();
    let mut chunk = [0_u8; READ_CHUNK_BYTES];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => return Ok(buf),
            Ok(n) => {
                if buf.len().saturating_add(n) > limit {
                    return Err(ReadBoundedError::TooLarge(limit));
                }
                buf.extend_from_slice(&chunk[..n]);
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(ReadBoundedError::Io(err)),
        }
    }
}

fn read_bounded_lossy<R: Read>(mut reader: R, limit: usize) -> io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    let mut chunk = [0_u8; READ_CHUNK_BYTES];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => return Ok(buf),
            Ok(n) => {
                if buf.len() < limit {
                    let remaining = limit - buf.len();
                    let take = n.min(remaining);
                    buf.extend_from_slice(&chunk[..take]);
                }
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
}

fn recv_before_deadline<T>(
    rx: &mpsc::Receiver<T>,
    deadline: Instant,
    provider_id: &str,
    timeout_ms: u128,
    binary: &str,
    stream_name: &str,
) -> Result<T, AssetGenError> {
    match rx.try_recv() {
        Ok(val) => return Ok(val),
        Err(mpsc::TryRecvError::Disconnected) => {
            return Err(AssetGenError::transport(
                Some(provider_id),
                format!("CLI {stream_name} worker thread terminated unexpectedly"),
            ));
        }
        Err(mpsc::TryRecvError::Empty) => {}
    }

    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(AssetGenError::timeout(
            Some(provider_id),
            format!(
                "onnx_trt CLI binary '{binary}' timed out after {timeout_ms}ms waiting for {stream_name}"
            ),
        ));
    }

    match rx.recv_timeout(remaining) {
        Ok(val) => Ok(val),
        Err(mpsc::RecvTimeoutError::Timeout) => Err(AssetGenError::timeout(
            Some(provider_id),
            format!(
                "onnx_trt CLI binary '{binary}' timed out after {timeout_ms}ms waiting for {stream_name}"
            ),
        )),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(AssetGenError::transport(
            Some(provider_id),
            format!("CLI {stream_name} worker thread terminated unexpectedly"),
        )),
    }
}

fn run_cli_json(
    provider_id: &str,
    binary: &str,
    base_args: &[String],
    work_dir: Option<&Path>,
    timeout_ms: u64,
    payload: &JsonValue,
) -> Result<JsonValue, AssetGenError> {
    if binary.trim().is_empty() {
        return Err(AssetGenError::invalid_request(
            "onnx_trt CLI binary must not be blank",
        ));
    }
    let mut request_line = to_json_canonical(payload)
        .map_err(|err| AssetGenError::invalid_request(format!("failed to serialize JSON: {err}")))?;
    request_line.push('\n');

    let mut cmd = Command::new(binary);
    cmd.args(base_args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(dir) = work_dir {
        cmd.current_dir(dir);
    }

    let mut child = cmd.spawn().map_err(|err| {
        if err.kind() == io::ErrorKind::NotFound {
            AssetGenError::offline(
                Some(provider_id),
                format!("onnx_trt binary '{binary}' not found: {err}"),
            )
        } else {
            map_io_error(
                &err,
                Some(provider_id),
                &format!("failed to spawn onnx_trt binary '{binary}'"),
            )
        }
    })?;

    let (mut stdin, stdout, stderr) = match (
        child.stdin.take(),
        child.stdout.take(),
        child.stderr.take(),
    ) {
        (Some(stdin), Some(stdout), Some(stderr)) => (stdin, stdout, stderr),
        (None, _, _) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(AssetGenError::transport(
                Some(provider_id),
                "failed to open CLI process stdin",
            ));
        }
        (_, None, _) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(AssetGenError::transport(
                Some(provider_id),
                "failed to open CLI process stdout",
            ));
        }
        (_, _, None) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(AssetGenError::transport(
                Some(provider_id),
                "failed to open CLI process stderr",
            ));
        }
    };

    let (stdout_tx, stdout_rx) = mpsc::channel();
    thread::spawn(move || {
        let res = read_bounded(stdout, MAX_RESPONSE_BYTES);
        let _ = stdout_tx.send(res);
    });

    let (stderr_tx, stderr_rx) = mpsc::channel();
    thread::spawn(move || {
        let res = read_bounded_lossy(stderr, MAX_STDERR_BYTES);
        let _ = stderr_tx.send(res);
    });

    let (stdin_tx, stdin_rx) = mpsc::channel();
    let stdin_bytes = request_line.into_bytes();
    thread::spawn(move || {
        let res = stdin.write_all(&stdin_bytes);
        drop(stdin);
        let _ = stdin_tx.send(res);
    });

    let timeout = Duration::from_millis(timeout_ms.max(1));
    let timeout_ms_actual = timeout.as_millis();
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    // Detach I/O helper threads by dropping channel receivers instead of joining.
                    return Err(AssetGenError::timeout(
                        Some(provider_id),
                        format!(
                            "onnx_trt CLI binary '{binary}' timed out after {timeout_ms_actual}ms"
                        ),
                    ));
                }
                let remaining = deadline.saturating_duration_since(Instant::now());
                thread::sleep(remaining.min(POLL_INTERVAL));
            }
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(map_io_error(
                    &err,
                    Some(provider_id),
                    &format!("waiting for onnx_trt CLI binary '{binary}'"),
                ));
            }
        }
    };

    let stdout_res = recv_before_deadline(
        &stdout_rx,
        deadline,
        provider_id,
        timeout_ms_actual,
        binary,
        "stdout",
    )?;
    let stderr_bytes = recv_before_deadline(
        &stderr_rx,
        deadline,
        provider_id,
        timeout_ms_actual,
        binary,
        "stderr",
    )?
    .unwrap_or_default();

    let stdout_bytes = match stdout_res {
        Ok(bytes) => bytes,
        Err(ReadBoundedError::TooLarge(limit)) => {
            return Err(AssetGenError::backend_failure(
                Some(provider_id),
                "response_too_large",
                format!("onnx_trt CLI stdout exceeded {limit} bytes"),
                false,
            ));
        }
        Err(ReadBoundedError::Io(err)) => {
            return Err(map_io_error(
                &err,
                Some(provider_id),
                "reading onnx_trt CLI stdout",
            ));
        }
    };

    if !status.success() {
        let stderr_snippet = truncate_utf8_snippet(&stderr_bytes, ERROR_SNIPPET_BYTES);
        let stdout_snippet = truncate_utf8_snippet(&stdout_bytes, ERROR_SNIPPET_BYTES);
        let detail = if !stderr_snippet.is_empty() {
            stderr_snippet
        } else {
            stdout_snippet
        };
        let code_str = status
            .code()
            .map_or_else(|| "signal".to_string(), |c| c.to_string());
        let message = if detail.is_empty() {
            format!("onnx_trt CLI binary '{binary}' exited with status {code_str}")
        } else {
            format!("onnx_trt CLI binary '{binary}' exited with status {code_str}: {detail}")
        };
        return Err(AssetGenError::backend_failure(
            Some(provider_id),
            "cli_exit_error",
            message,
            false,
        ));
    }

    let stdin_res = recv_before_deadline(
        &stdin_rx,
        deadline,
        provider_id,
        timeout_ms_actual,
        binary,
        "stdin",
    )?;
    if let Err(err) = stdin_res
        && err.kind() != io::ErrorKind::BrokenPipe
    {
        return Err(map_io_error(
            &err,
            Some(provider_id),
            "writing request to onnx_trt CLI stdin",
        ));
    }

    let stdout_text = std::str::from_utf8(&stdout_bytes).map_err(|err| {
        AssetGenError::backend_failure(
            Some(provider_id),
            "invalid_utf8",
            format!("onnx_trt CLI stdout is not valid UTF-8: {err}"),
            false,
        )
    })?;
    let trimmed = stdout_text.trim();
    if trimmed.is_empty() {
        return Err(AssetGenError::backend_failure(
            Some(provider_id),
            "empty_response",
            format!("onnx_trt CLI binary '{binary}' produced empty stdout"),
            false,
        ));
    }

    parse_json(trimmed).map_err(|err| {
        AssetGenError::backend_failure(
            Some(provider_id),
            "invalid_json",
            format!(
                "onnx_trt CLI binary '{binary}' produced invalid JSON: {err} (output: {})",
                truncate_utf8_snippet(trimmed.as_bytes(), ERROR_SNIPPET_BYTES)
            ),
            false,
        )
    })
}

fn parse_job_http_response(
    provider_id: &str,
    job_id: &AssetGenJobId,
    resp: &super::http::HttpResponse,
) -> Result<JsonValue, AssetGenError> {
    if resp.status_code == 404 {
        return Err(AssetGenError::job_not_found(Some(provider_id), job_id));
    }
    if !(200..300).contains(&resp.status_code) {
        let snippet = truncate_utf8_snippet(&resp.body, ERROR_SNIPPET_BYTES);
        let message = if snippet.is_empty() {
            format!("onnx_trt HTTP request returned status {}", resp.status_code)
        } else {
            format!(
                "onnx_trt HTTP request returned status {}: {snippet}",
                resp.status_code
            )
        };
        return Err(AssetGenError::backend_failure(
            Some(provider_id),
            format!("http_{}", resp.status_code),
            message,
            resp.status_code >= 500,
        ));
    }
    resp.json(Some(provider_id))
}

fn parse_health_value(provider_id: &str, value: &JsonValue, latency_ms: u64) -> AssetGenHealth {
    let Some(map) = value.as_object() else {
        return AssetGenHealth {
            provider_id: provider_id.to_string(),
            state: AssetGenHealthState::Degraded,
            latency_ms: Some(latency_ms),
            message: "health response is not a JSON object".to_string(),
            active_jobs: 0,
        };
    };

    let state_str = map
        .get("state")
        .or_else(|| map.get("status"))
        .and_then(JsonValue::as_str)
        .map(str::trim)
        .map(str::to_ascii_lowercase);
    let ok_flag = map.get("ok").and_then(JsonValue::as_bool);

    let state = match state_str.as_deref() {
        Some("degraded") => AssetGenHealthState::Degraded,
        Some("offline" | "unhealthy" | "error") => AssetGenHealthState::Offline,
        Some("healthy" | "ok" | "ready") => AssetGenHealthState::Healthy,
        Some(_) => AssetGenHealthState::Degraded,
        None => match ok_flag {
            Some(false) => AssetGenHealthState::Offline,
            Some(true) | None => AssetGenHealthState::Healthy,
        },
    };

    let message = map
        .get("message")
        .and_then(JsonValue::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| format!("onnx_trt provider is {}", state.as_str()));

    let active_jobs = map
        .get("active_jobs")
        .and_then(JsonValue::as_i64)
        .and_then(|v| usize::try_from(v).ok())
        .unwrap_or(0);

    AssetGenHealth {
        provider_id: provider_id.to_string(),
        state,
        latency_ms: Some(latency_ms),
        message,
        active_jobs,
    }
}

fn parse_infer_response(
    provider_id: &str,
    op: AssetGenOperation,
    value: &JsonValue,
    file_policy: ArtifactFilePolicy<'_>,
) -> Result<AssetGenResponse, AssetGenError> {
    let map = value.as_object().ok_or_else(|| {
        AssetGenError::backend_failure(
            Some(provider_id),
            "invalid_response",
            "onnx_trt response must be a JSON object",
            false,
        )
    })?;

    if map.get("ok").and_then(JsonValue::as_bool) == Some(false) {
        return Err(parse_error_field(provider_id, map.get("error")));
    }

    let state = match map.get("state").or_else(|| map.get("status")) {
        Some(JsonValue::Null) | None => AssetGenJobState::Succeeded,
        Some(v) => parse_job_state(provider_id, v)?,
    };

    if let Some(err_val) = map.get("error")
        && !matches!(err_val, JsonValue::Null)
        && matches!(state, AssetGenJobState::Failed | AssetGenJobState::Cancelled)
    {
        return Err(parse_error_field(provider_id, Some(err_val)));
    }
    if let Some(err_val) = map.get("error")
        && !matches!(err_val, JsonValue::Null)
        && !map.contains_key("artifacts")
        && !map.contains_key("job_id")
    {
        return Err(parse_error_field(provider_id, Some(err_val)));
    }

    let job_id = match map.get("job_id") {
        Some(JsonValue::String(s)) if !s.trim().is_empty() => AssetGenJobId(s.clone()),
        Some(JsonValue::String(_)) => {
            return Err(AssetGenError::backend_failure(
                Some(provider_id),
                "invalid_response",
                "response job_id must not be blank",
                false,
            ));
        }
        Some(JsonValue::Null) | None => {
            AssetGenJobId(format!("{provider_id}-{}-sync", op.as_str()))
        }
        Some(_) => {
            return Err(AssetGenError::backend_failure(
                Some(provider_id),
                "invalid_response",
                "response job_id must be a string",
                false,
            ));
        }
    };

    let artifacts = match map.get("artifacts") {
        Some(JsonValue::Null) | None => Vec::new(),
        Some(v) => parse_artifacts(provider_id, op, v, file_policy)?,
    };

    let seed_used = map
        .get("seed_used")
        .or_else(|| map.get("seed"))
        .map(parse_opt_u64)
        .transpose()
        .map_err(|msg| {
            AssetGenError::backend_failure(Some(provider_id), "invalid_response", msg, false)
        })?
        .flatten();

    let warnings = match map.get("warnings") {
        Some(JsonValue::Null) | None => Vec::new(),
        Some(v) => {
            let arr = v.as_array().ok_or_else(|| {
                AssetGenError::backend_failure(
                    Some(provider_id),
                    "invalid_response",
                    "response warnings must be an array of strings",
                    false,
                )
            })?;
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                let s = item.as_str().ok_or_else(|| {
                    AssetGenError::backend_failure(
                        Some(provider_id),
                        "invalid_response",
                        "response warning entry must be a string",
                        false,
                    )
                })?;
                out.push(s.to_owned());
            }
            out
        }
    };

    Ok(AssetGenResponse {
        job_id,
        provider_id: provider_id.to_string(),
        operation: op,
        state,
        artifacts,
        seed_used,
        warnings,
    })
}

fn parse_job_status(
    provider_id: &str,
    requested_job_id: &AssetGenJobId,
    value: &JsonValue,
    default_state: Option<AssetGenJobState>,
    file_policy: ArtifactFilePolicy<'_>,
) -> Result<AssetGenJobStatus, AssetGenError> {
    let map = value.as_object().ok_or_else(|| {
        AssetGenError::backend_failure(
            Some(provider_id),
            "invalid_response",
            "onnx_trt job status response must be a JSON object",
            false,
        )
    })?;

    if map.get("ok").and_then(JsonValue::as_bool) == Some(false)
        && !map.contains_key("state")
        && !map.contains_key("status")
    {
        return Err(parse_error_field(provider_id, map.get("error")));
    }

    let state_val = map.get("state").or_else(|| map.get("status"));
    if state_val.is_none()
        && let Some(err_val) = map.get("error")
        && !matches!(err_val, JsonValue::Null)
    {
        return Err(parse_error_field(provider_id, Some(err_val)));
    }

    let state = match state_val {
        Some(v) => parse_job_state(provider_id, v)?,
        None => default_state.ok_or_else(|| {
            AssetGenError::backend_failure(
                Some(provider_id),
                "invalid_response",
                "job status response missing state/status",
                false,
            )
        })?,
    };

    let job_id = match map.get("job_id") {
        Some(JsonValue::String(s)) if !s.trim().is_empty() => AssetGenJobId(s.clone()),
        Some(JsonValue::Null) | None => requested_job_id.clone(),
        Some(_) => {
            return Err(AssetGenError::backend_failure(
                Some(provider_id),
                "invalid_response",
                "job status job_id must be a non-blank string",
                false,
            ));
        }
    };

    let operation = match map.get("operation").or_else(|| map.get("op")) {
        Some(JsonValue::Null) | None => AssetGenOperation::GenerateImage,
        Some(v) => parse_operation(provider_id, v)?,
    };

    let default_progress = if state == AssetGenJobState::Succeeded {
        1.0
    } else {
        0.0
    };
    let progress = match map.get("progress") {
        Some(JsonValue::Null) | None => default_progress,
        Some(v) => {
            let p = v.as_f64().ok_or_else(|| {
                AssetGenError::backend_failure(
                    Some(provider_id),
                    "invalid_response",
                    "job status progress must be a finite number",
                    false,
                )
            })?;
            p as f32
        }
    };

    let message = map
        .get("message")
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .to_string();

    let artifacts = match map.get("artifacts") {
        Some(JsonValue::Null) | None => Vec::new(),
        Some(v) => parse_artifacts(provider_id, operation, v, file_policy)?,
    };

    let error = match map.get("error") {
        Some(JsonValue::Null) | None => None,
        Some(err_val) => Some(parse_error_field(provider_id, Some(err_val))),
    };

    Ok(AssetGenJobStatus::new(
        job_id,
        provider_id,
        operation,
        state,
        progress,
        message,
        artifacts,
        error,
    ))
}

fn parse_operation(provider_id: &str, value: &JsonValue) -> Result<AssetGenOperation, AssetGenError> {
    let raw = value.as_str().ok_or_else(|| {
        AssetGenError::backend_failure(
            Some(provider_id),
            "invalid_response",
            "operation must be a string",
            false,
        )
    })?;
    match raw.trim().to_ascii_lowercase().as_str() {
        "generate_image" => Ok(AssetGenOperation::GenerateImage),
        "edit_image" => Ok(AssetGenOperation::EditImage),
        "image_to_3d" => Ok(AssetGenOperation::ImageTo3d),
        "remove_bg" => Ok(AssetGenOperation::RemoveBg),
        other => Err(AssetGenError::backend_failure(
            Some(provider_id),
            "invalid_response",
            format!("unknown operation '{other}'"),
            false,
        )),
    }
}

fn parse_job_state(provider_id: &str, value: &JsonValue) -> Result<AssetGenJobState, AssetGenError> {
    let raw = value.as_str().ok_or_else(|| {
        AssetGenError::backend_failure(
            Some(provider_id),
            "invalid_response",
            "job state/status must be a string",
            false,
        )
    })?;
    match raw.trim().to_ascii_lowercase().as_str() {
        "queued" | "pending" => Ok(AssetGenJobState::Queued),
        "running" | "in_progress" | "processing" => Ok(AssetGenJobState::Running),
        "succeeded" | "completed" | "complete" | "ok" | "done" => Ok(AssetGenJobState::Succeeded),
        "failed" | "error" => Ok(AssetGenJobState::Failed),
        "cancelled" | "canceled" => Ok(AssetGenJobState::Cancelled),
        other => Err(AssetGenError::backend_failure(
            Some(provider_id),
            "invalid_response",
            format!("unknown job state '{other}'"),
            false,
        )),
    }
}

fn parse_error_field(provider_id: &str, value: Option<&JsonValue>) -> AssetGenError {
    match value {
        Some(JsonValue::String(msg)) => {
            if msg.to_ascii_lowercase().contains("not found") {
                AssetGenError::new(
                    AssetGenErrorKind::JobNotFound,
                    Some(provider_id),
                    "job_not_found",
                    msg.clone(),
                    false,
                )
            } else {
                AssetGenError::backend_failure(Some(provider_id), "backend_error", msg.clone(), false)
            }
        }
        Some(JsonValue::Object(map)) => {
            let code = map
                .get("code")
                .and_then(JsonValue::as_str)
                .unwrap_or("backend_error");
            let message = map
                .get("message")
                .and_then(JsonValue::as_str)
                .unwrap_or("onnx_trt backend returned an error");
            let retryable = map
                .get("retryable")
                .and_then(JsonValue::as_bool)
                .unwrap_or(false);
            let kind_str = map.get("kind").and_then(JsonValue::as_str);
            let kind = match kind_str {
                Some("offline") => AssetGenErrorKind::Offline,
                Some("invalid_request") => AssetGenErrorKind::InvalidRequest,
                Some("unsupported_operation") => AssetGenErrorKind::UnsupportedOperation,
                Some("job_not_found") => AssetGenErrorKind::JobNotFound,
                Some("cancelled") => AssetGenErrorKind::Cancelled,
                Some("timeout") => AssetGenErrorKind::Timeout,
                Some("transport") => AssetGenErrorKind::Transport,
                Some("provider_not_found") => AssetGenErrorKind::ProviderNotFound,
                _ if code == "job_not_found" => AssetGenErrorKind::JobNotFound,
                _ => AssetGenErrorKind::BackendFailure,
            };
            AssetGenError::new(kind, Some(provider_id), code, message, retryable)
        }
        _ => AssetGenError::backend_failure(
            Some(provider_id),
            "backend_error",
            "onnx_trt backend returned an error",
            false,
        ),
    }
}

fn parse_artifacts(
    provider_id: &str,
    op: AssetGenOperation,
    value: &JsonValue,
    file_policy: ArtifactFilePolicy<'_>,
) -> Result<Vec<AssetGenArtifact>, AssetGenError> {
    let arr = value.as_array().ok_or_else(|| {
        AssetGenError::backend_failure(
            Some(provider_id),
            "invalid_response",
            "artifacts must be a JSON array",
            false,
        )
    })?;
    if arr.len() > MAX_ARTIFACTS_PER_RESPONSE {
        return Err(AssetGenError::backend_failure(
            Some(provider_id),
            "too_many_artifacts",
            format!(
                "response contains {} artifacts, exceeding limit of {MAX_ARTIFACTS_PER_RESPONSE}",
                arr.len()
            ),
            false,
        ));
    }
    let mut total_bytes = 0_usize;
    let mut out = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        let remaining = MAX_TOTAL_ARTIFACT_BYTES.saturating_sub(total_bytes);
        let artifact = parse_artifact(provider_id, op, idx, item, file_policy, remaining)?;
        let new_total = total_bytes
            .checked_add(artifact.bytes.len())
            .ok_or_else(|| {
                AssetGenError::backend_failure(
                    Some(provider_id),
                    "artifact_too_large",
                    format!("total artifact size exceeded {MAX_TOTAL_ARTIFACT_BYTES} bytes"),
                    false,
                )
            })?;
        if new_total > MAX_TOTAL_ARTIFACT_BYTES {
            return Err(AssetGenError::backend_failure(
                Some(provider_id),
                "artifact_too_large",
                format!(
                    "total artifact size ({new_total} bytes) exceeded {MAX_TOTAL_ARTIFACT_BYTES} bytes"
                ),
                false,
            ));
        }
        total_bytes = new_total;
        out.push(artifact);
    }
    Ok(out)
}

fn parse_artifact(
    provider_id: &str,
    op: AssetGenOperation,
    idx: usize,
    value: &JsonValue,
    file_policy: ArtifactFilePolicy<'_>,
    remaining_bytes: usize,
) -> Result<AssetGenArtifact, AssetGenError> {
    let map = value.as_object().ok_or_else(|| {
        AssetGenError::backend_failure(
            Some(provider_id),
            "invalid_artifact",
            format!("artifact[{idx}] must be a JSON object"),
            false,
        )
    })?;

    let id = map
        .get("id")
        .and_then(JsonValue::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("{provider_id}-artifact-{idx}"));

    let file_path = map
        .get("path")
        .or_else(|| map.get("file_path"))
        .and_then(JsonValue::as_str)
        .filter(|s| !s.trim().is_empty());

    if matches!(file_policy, ArtifactFilePolicy::DisabledHttp) && file_path.is_some() {
        return Err(AssetGenError::backend_failure(
            Some(provider_id),
            "invalid_artifact",
            format!(
                "artifact[{idx}] path/file_path is not allowed in HTTP mode; return inline base64 bytes"
            ),
            false,
        ));
    }

    let inline_b64 = map
        .get("data_base64")
        .or_else(|| map.get("bytes_base64"))
        .and_then(JsonValue::as_str);

    let bytes = if let Some(b64) = inline_b64 {
        let mut non_ws = 0_usize;
        let mut trailing_eq = 0_usize;
        for b in b64.bytes() {
            if !b.is_ascii_whitespace() {
                non_ws = non_ws.saturating_add(1);
                if b == b'=' {
                    trailing_eq = trailing_eq.saturating_add(1);
                } else {
                    trailing_eq = 0;
                }
            }
        }
        let est_decoded = (non_ws / 4)
            .saturating_mul(3)
            .saturating_sub(trailing_eq.min(2));
        if est_decoded > remaining_bytes {
            return Err(AssetGenError::backend_failure(
                Some(provider_id),
                "artifact_too_large",
                format!(
                    "artifact[{idx}] inline base64 payload exceeds remaining artifact byte budget ({remaining_bytes} bytes; total limit {MAX_TOTAL_ARTIFACT_BYTES} bytes)"
                ),
                false,
            ));
        }
        let decoded = base64_decode(b64).map_err(|err| {
            AssetGenError::backend_failure(
                Some(provider_id),
                "invalid_artifact",
                format!("artifact[{idx}] has invalid base64 payload: {err}"),
                false,
            )
        })?;
        if decoded.len() > remaining_bytes {
            return Err(AssetGenError::backend_failure(
                Some(provider_id),
                "artifact_too_large",
                format!(
                    "artifact[{idx}] decoded payload ({} bytes) exceeds remaining artifact byte budget ({remaining_bytes} bytes; total limit {MAX_TOTAL_ARTIFACT_BYTES} bytes)",
                    decoded.len()
                ),
                false,
            ));
        }
        decoded
    } else if let Some(raw_path) = file_path {
        let work_dir = match file_policy {
            ArtifactFilePolicy::DisabledHttp => {
                return Err(AssetGenError::backend_failure(
                    Some(provider_id),
                    "invalid_artifact",
                    format!(
                        "artifact[{idx}] path/file_path is not allowed in HTTP mode; return inline base64 bytes"
                    ),
                    false,
                ));
            }
            ArtifactFilePolicy::CliWorkDir(None) => {
                return Err(AssetGenError::backend_failure(
                    Some(provider_id),
                    "invalid_artifact",
                    format!(
                        "artifact[{idx}] path/file_path requires work_dir to be configured in CLI mode"
                    ),
                    false,
                ));
            }
            ArtifactFilePolicy::CliWorkDir(Some(dir)) => dir,
        };
        read_artifact_file(provider_id, idx, raw_path, work_dir, remaining_bytes)?
    } else {
        return Err(AssetGenError::backend_failure(
            Some(provider_id),
            "invalid_artifact",
            format!("artifact[{idx}] missing data_base64/bytes_base64 or path/file_path"),
            false,
        ));
    };

    let raw_mime = map.get("mime_type").and_then(JsonValue::as_str);
    let raw_filename = map
        .get("filename")
        .and_then(JsonValue::as_str)
        .filter(|s| !s.trim().is_empty());
    let raw_kind = map.get("kind").and_then(JsonValue::as_str);

    let kind = infer_artifact_kind(raw_kind, raw_mime, raw_filename.or(file_path), op);
    let mime_type = raw_mime
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| default_mime_for_kind(kind))
        .to_string();
    let filename = raw_filename
        .map(str::to_owned)
        .or_else(|| {
            file_path
                .and_then(|p| Path::new(p).file_name())
                .map(|n| n.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| format!("{id}.{}", default_ext_for_kind(kind)));

    let width = map
        .get("width")
        .map(parse_opt_u32)
        .transpose()
        .map_err(|msg| {
            AssetGenError::backend_failure(Some(provider_id), "invalid_artifact", msg, false)
        })?
        .flatten();
    let height = map
        .get("height")
        .map(parse_opt_u32)
        .transpose()
        .map_err(|msg| {
            AssetGenError::backend_failure(Some(provider_id), "invalid_artifact", msg, false)
        })?
        .flatten();

    let mut metadata = BTreeMap::new();
    if let Some(meta_obj) = map.get("metadata").and_then(JsonValue::as_object) {
        for (k, v) in meta_obj {
            match v {
                JsonValue::String(s) => {
                    metadata.insert(k.clone(), s.clone());
                }
                JsonValue::Bool(b) => {
                    metadata.insert(k.clone(), b.to_string());
                }
                JsonValue::Int(i) => {
                    metadata.insert(k.clone(), i.to_string());
                }
                JsonValue::Float(f) => {
                    metadata.insert(k.clone(), f.to_string());
                }
                JsonValue::Null | JsonValue::Array(_) | JsonValue::Object(_) => {}
            }
        }
    }

    let artifact = AssetGenArtifact::new(id, kind, mime_type, filename, bytes, width, height, metadata);

    if let Some(expected_sha) = map
        .get("sha256_hex")
        .or_else(|| map.get("sha256"))
        .and_then(JsonValue::as_str)
        .filter(|s| !s.trim().is_empty())
        && !artifact.sha256_hex.eq_ignore_ascii_case(expected_sha.trim())
    {
        return Err(AssetGenError::backend_failure(
            Some(provider_id),
            "sha256_mismatch",
            format!(
                "artifact[{idx}] sha256 mismatch: expected {}, computed {}",
                expected_sha.trim(),
                artifact.sha256_hex
            ),
            false,
        ));
    }

    Ok(artifact)
}

fn read_artifact_file(
    provider_id: &str,
    idx: usize,
    raw_path: &str,
    work_dir: &Path,
    remaining_bytes: usize,
) -> Result<Vec<u8>, AssetGenError> {
    if raw_path.contains('\0') {
        return Err(AssetGenError::backend_failure(
            Some(provider_id),
            "invalid_artifact",
            format!("artifact[{idx}] path must not contain NUL bytes"),
            false,
        ));
    }

    let path = Path::new(raw_path);
    let mut has_normal = false;
    for component in path.components() {
        match component {
            Component::Normal(_) => has_normal = true,
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(AssetGenError::backend_failure(
                    Some(provider_id),
                    "invalid_artifact",
                    format!(
                        "artifact[{idx}] path '{raw_path}' must be a relative path within work_dir without '..' or root components"
                    ),
                    false,
                ));
            }
        }
    }
    if !has_normal {
        return Err(AssetGenError::backend_failure(
            Some(provider_id),
            "invalid_artifact",
            format!("artifact[{idx}] path '{raw_path}' must name a file within work_dir"),
            false,
        ));
    }

    let canonical_work_dir = std::fs::canonicalize(work_dir).map_err(|err| {
        AssetGenError::backend_failure(
            Some(provider_id),
            "artifact_read_error",
            format!(
                "artifact[{idx}] failed to canonicalize work_dir '{}': {err}",
                work_dir.display()
            ),
            false,
        )
    })?;

    let resolved = canonical_work_dir.join(path);
    let canonical_file = std::fs::canonicalize(&resolved).map_err(|err| {
        AssetGenError::backend_failure(
            Some(provider_id),
            "artifact_read_error",
            format!(
                "artifact[{idx}] failed to resolve '{}': {err}",
                resolved.display()
            ),
            false,
        )
    })?;
    if !canonical_file.starts_with(&canonical_work_dir) {
        return Err(AssetGenError::backend_failure(
            Some(provider_id),
            "invalid_artifact",
            format!("artifact[{idx}] path '{raw_path}' escapes work_dir"),
            false,
        ));
    }

    let pre_meta = std::fs::metadata(&canonical_file).map_err(|err| {
        AssetGenError::backend_failure(
            Some(provider_id),
            "artifact_read_error",
            format!(
                "artifact[{idx}] failed to stat '{}': {err}",
                canonical_file.display()
            ),
            false,
        )
    })?;
    if !pre_meta.is_file() {
        return Err(AssetGenError::backend_failure(
            Some(provider_id),
            "artifact_read_error",
            format!(
                "artifact[{idx}] path '{}' is not a regular file",
                canonical_file.display()
            ),
            false,
        ));
    }
    if pre_meta.len() > remaining_bytes as u64 {
        return Err(AssetGenError::backend_failure(
            Some(provider_id),
            "artifact_too_large",
            format!(
                "artifact[{idx}] file '{}' exceeds remaining artifact byte budget ({remaining_bytes} bytes; total limit {MAX_TOTAL_ARTIFACT_BYTES} bytes)",
                canonical_file.display()
            ),
            false,
        ));
    }

    let file = File::open(&canonical_file).map_err(|err| {
        AssetGenError::backend_failure(
            Some(provider_id),
            "artifact_read_error",
            format!(
                "artifact[{idx}] failed to open '{}': {err}",
                canonical_file.display()
            ),
            false,
        )
    })?;
    let meta = file.metadata().map_err(|err| {
        AssetGenError::backend_failure(
            Some(provider_id),
            "artifact_read_error",
            format!(
                "artifact[{idx}] failed to stat '{}': {err}",
                canonical_file.display()
            ),
            false,
        )
    })?;
    if !meta.is_file() {
        return Err(AssetGenError::backend_failure(
            Some(provider_id),
            "artifact_read_error",
            format!(
                "artifact[{idx}] path '{}' is not a regular file",
                canonical_file.display()
            ),
            false,
        ));
    }
    if meta.len() > remaining_bytes as u64 {
        return Err(AssetGenError::backend_failure(
            Some(provider_id),
            "artifact_too_large",
            format!(
                "artifact[{idx}] file '{}' exceeds remaining artifact byte budget ({remaining_bytes} bytes; total limit {MAX_TOTAL_ARTIFACT_BYTES} bytes)",
                canonical_file.display()
            ),
            false,
        ));
    }

    let cap_u64 = (remaining_bytes as u64).saturating_add(1);
    let mut bytes = Vec::new();
    file.take(cap_u64)
        .read_to_end(&mut bytes)
        .map_err(|err| {
            AssetGenError::backend_failure(
                Some(provider_id),
                "artifact_read_error",
                format!(
                    "artifact[{idx}] failed to read '{}': {err}",
                    canonical_file.display()
                ),
                false,
            )
        })?;
    if bytes.len() > remaining_bytes {
        return Err(AssetGenError::backend_failure(
            Some(provider_id),
            "artifact_too_large",
            format!(
                "artifact[{idx}] file '{}' exceeded remaining artifact byte budget ({remaining_bytes} bytes; total limit {MAX_TOTAL_ARTIFACT_BYTES} bytes) while reading",
                canonical_file.display()
            ),
            false,
        ));
    }
    Ok(bytes)
}

fn infer_artifact_kind(
    raw_kind: Option<&str>,
    raw_mime: Option<&str>,
    path_hint: Option<&str>,
    op: AssetGenOperation,
) -> AssetGenArtifactKind {
    if let Some(kind) = raw_kind {
        match kind.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "image_png" | "png" => return AssetGenArtifactKind::ImagePng,
            "image_rgba" | "rgba" => return AssetGenArtifactKind::ImageRgba,
            "mesh_glb" | "glb" | "gltf" => return AssetGenArtifactKind::MeshGlb,
            "mesh_obj" | "obj" => return AssetGenArtifactKind::MeshObj,
            "mask_png" | "mask" => return AssetGenArtifactKind::MaskPng,
            "metadata_json" | "metadata" | "json" => return AssetGenArtifactKind::MetadataJson,
            "image" => {
                if raw_mime.is_some_and(|m| m.eq_ignore_ascii_case("application/octet-stream"))
                    || has_ext(path_hint, "rgba")
                {
                    return AssetGenArtifactKind::ImageRgba;
                }
                return AssetGenArtifactKind::ImagePng;
            }
            "mesh" => {
                if raw_mime.is_some_and(|m| m.to_ascii_lowercase().contains("obj"))
                    || has_ext(path_hint, "obj")
                {
                    return AssetGenArtifactKind::MeshObj;
                }
                return AssetGenArtifactKind::MeshGlb;
            }
            _ => {}
        }
    }

    if has_ext(path_hint, "obj") {
        return AssetGenArtifactKind::MeshObj;
    }
    if has_ext(path_hint, "glb") || has_ext(path_hint, "gltf") {
        return AssetGenArtifactKind::MeshGlb;
    }
    if has_ext(path_hint, "rgba") {
        return AssetGenArtifactKind::ImageRgba;
    }
    if has_ext(path_hint, "json") {
        return AssetGenArtifactKind::MetadataJson;
    }
    if has_ext(path_hint, "png") || has_ext(path_hint, "webp") {
        return AssetGenArtifactKind::ImagePng;
    }

    match op {
        AssetGenOperation::ImageTo3d => AssetGenArtifactKind::MeshGlb,
        AssetGenOperation::GenerateImage
        | AssetGenOperation::EditImage
        | AssetGenOperation::RemoveBg => AssetGenArtifactKind::ImagePng,
    }
}

fn has_ext(path_hint: Option<&str>, expected: &str) -> bool {
    path_hint
        .and_then(|p| Path::new(p).extension())
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case(expected))
}

const fn default_mime_for_kind(kind: AssetGenArtifactKind) -> &'static str {
    match kind {
        AssetGenArtifactKind::ImagePng | AssetGenArtifactKind::MaskPng => "image/png",
        AssetGenArtifactKind::ImageRgba => "application/octet-stream",
        AssetGenArtifactKind::MeshGlb => "model/gltf-binary",
        AssetGenArtifactKind::MeshObj => "text/plain",
        AssetGenArtifactKind::MetadataJson => "application/json",
    }
}

const fn default_ext_for_kind(kind: AssetGenArtifactKind) -> &'static str {
    match kind {
        AssetGenArtifactKind::ImagePng | AssetGenArtifactKind::MaskPng => "png",
        AssetGenArtifactKind::ImageRgba => "rgba",
        AssetGenArtifactKind::MeshGlb => "glb",
        AssetGenArtifactKind::MeshObj => "obj",
        AssetGenArtifactKind::MetadataJson => "json",
    }
}

fn parse_opt_u64(value: &JsonValue) -> Result<Option<u64>, String> {
    match value {
        JsonValue::Null => Ok(None),
        JsonValue::Int(i) => u64::try_from(*i)
            .map(Some)
            .map_err(|_| format!("expected unsigned integer, got {i}")),
        JsonValue::String(s) => s
            .trim()
            .parse::<u64>()
            .map(Some)
            .map_err(|_| format!("expected unsigned integer string, got '{s}'")),
        _ => Err("expected unsigned integer".to_string()),
    }
}

fn parse_opt_u32(value: &JsonValue) -> Result<Option<u32>, String> {
    match value {
        JsonValue::Null => Ok(None),
        JsonValue::Int(i) => u32::try_from(*i)
            .map(Some)
            .map_err(|_| format!("expected u32 integer, got {i}")),
        _ => Err("expected u32 integer".to_string()),
    }
}

fn truncate_utf8_snippet(bytes: &[u8], max_bytes: usize) -> String {
    let slice = if bytes.len() > max_bytes {
        &bytes[..max_bytes]
    } else {
        bytes
    };
    let text = String::from_utf8_lossy(slice);
    let trimmed = text.trim();
    if bytes.len() > max_bytes {
        format!("{trimmed}...")
    } else {
        trimmed.to_string()
    }
}
