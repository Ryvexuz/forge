//! Diffusers asset-generation adapter supporting HTTP and subprocess JSON-line transports.

use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use crate::asset_gen::provider::AssetGenProvider;
use crate::asset_gen::types::{
    AssetGenArtifact, AssetGenArtifactKind, AssetGenCapabilities, AssetGenError,
    AssetGenErrorKind, AssetGenHealth, AssetGenHealthState, AssetGenJobId, AssetGenJobState,
    AssetGenJobStatus, AssetGenOperation, AssetGenProviderInfo, AssetGenResponse,
    EditImageRequest, GenerateImageRequest, ImageTo3dRequest, RemoveBgRequest, sha256_hex,
};
use crate::json::{JsonValue, parse_json, to_json_canonical};

use super::http::{
    DEFAULT_HEALTH_TIMEOUT_MS, DEFAULT_OP_TIMEOUT_MS, HttpClient, MAX_RESPONSE_BYTES,
    base64_decode, base64_encode, join_url, map_io_error, percent_encode_query,
};

const MAX_STDERR_BYTES: usize = 64 * 1024;
const MAX_SNIPPET_CHARS: usize = 512;
const SUBPROCESS_POLL_INTERVAL_MS: u64 = 5;
const MAX_ARTIFACTS_PER_RESPONSE: usize = 16;
const MAX_TOTAL_ARTIFACT_BYTES: usize = 32 * 1024 * 1024;

/// Transport backend configuration for [`DiffusersAdapter`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffusersTransport {
    /// Connects to a local or remote HTTP JSON server implementing the diffusers endpoints.
    Http {
        /// Base URL of the diffusers HTTP service (e.g. `http://127.0.0.1:8000`).
        base_url: String,
        /// Per-operation request timeout in milliseconds.
        timeout_ms: u64,
    },
    /// Spawns a subprocess speaking single-line JSON requests/responses over stdio.
    Subprocess {
        /// Executable name or path to invoke.
        program: String,
        /// Arguments passed to `program`.
        args: Vec<String>,
        /// Per-operation execution timeout in milliseconds.
        timeout_ms: u64,
    },
}

/// Configuration for [`DiffusersAdapter`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffusersConfig {
    /// Unique provider ID registered with the asset-generation registry.
    pub id: String,
    /// Human-readable display name reported in [`AssetGenProviderInfo`].
    pub display_name: String,
    /// Transport used to communicate with the diffusers backend.
    pub transport: DiffusersTransport,
    /// Advertised backend capabilities.
    pub capabilities: AssetGenCapabilities,
}

impl DiffusersConfig {
    /// Builds a default HTTP configuration using [`DEFAULT_OP_TIMEOUT_MS`].
    #[must_use]
    pub fn http(id: impl Into<String>, base_url: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            display_name: "Diffusers (HTTP)".to_owned(),
            transport: DiffusersTransport::Http {
                base_url: base_url.into(),
                timeout_ms: DEFAULT_OP_TIMEOUT_MS,
            },
            capabilities: default_diffusers_capabilities(),
        }
    }

    /// Builds a default subprocess configuration using [`DEFAULT_OP_TIMEOUT_MS`].
    #[must_use]
    pub fn subprocess(
        id: impl Into<String>,
        program: impl Into<String>,
        args: Vec<String>,
    ) -> Self {
        Self {
            id: id.into(),
            display_name: "Diffusers (Subprocess)".to_owned(),
            transport: DiffusersTransport::Subprocess {
                program: program.into(),
                args,
                timeout_ms: DEFAULT_OP_TIMEOUT_MS,
            },
            capabilities: default_diffusers_capabilities(),
        }
    }
}

fn default_diffusers_capabilities() -> AssetGenCapabilities {
    AssetGenCapabilities {
        generate_image: true,
        edit_image: true,
        image_to_3d: true,
        remove_bg: true,
        async_jobs: true,
        cancellation: true,
        max_resolution: [2048, 2048],
        supported_image_formats: vec!["png".to_owned(), "webp".to_owned(), "jpg".to_owned()],
        supported_mesh_formats: vec!["glb".to_owned(), "obj".to_owned()],
    }
}

/// Asset-generation provider adapter for external Diffusers HTTP or subprocess workers.
#[derive(Debug, Clone)]
pub struct DiffusersAdapter {
    config: DiffusersConfig,
}

impl DiffusersAdapter {
    /// Creates a new adapter from `config`.
    #[must_use]
    pub fn new(config: DiffusersConfig) -> Self {
        Self { config }
    }

    /// Returns a reference to the adapter configuration.
    #[must_use]
    pub fn config(&self) -> &DiffusersConfig {
        &self.config
    }

    fn pid(&self) -> &str {
        &self.config.id
    }

    fn check_supported(&self, op: AssetGenOperation) -> Result<(), AssetGenError> {
        if !self.config.capabilities.supports(op) {
            return Err(AssetGenError::unsupported(Some(self.pid()), op));
        }
        Ok(())
    }

    fn execute_op(
        &self,
        op: AssetGenOperation,
        http_path: &str,
        mut payload: BTreeMap<String, JsonValue>,
    ) -> Result<AssetGenResponse, AssetGenError> {
        let json = match &self.config.transport {
            DiffusersTransport::Http {
                base_url,
                timeout_ms,
            } => {
                let url = join_url(base_url, http_path);
                let client = HttpClient::with_timeout_ms(*timeout_ms);
                let body = JsonValue::Object(payload);
                client.post_json_expect_ok(&url, &body, Some(self.pid()))?
            }
            DiffusersTransport::Subprocess {
                program,
                args,
                timeout_ms,
            } => {
                payload.insert("op".to_owned(), JsonValue::String(op.as_str().to_owned()));
                let body = JsonValue::Object(payload);
                let (json, stderr_snippet) =
                    run_subprocess_json(program, args, *timeout_ms, &body, self.pid())?;
                check_top_level_error(&json, self.pid(), &stderr_snippet, false)?;
                json
            }
        };

        parse_generation_response(&json, self.pid(), op)
    }

    fn http_health_check(&self, base_url: &str, timeout_ms: u64) -> AssetGenHealth {
        let effective_timeout = timeout_ms.clamp(1, DEFAULT_HEALTH_TIMEOUT_MS);
        let url = join_url(base_url, "/health");
        let client = HttpClient::with_timeout_ms(effective_timeout);
        let start = Instant::now();
        let result = client.get(&url, Some(self.pid()));
        let latency_ms = elapsed_ms(start);

        match result {
            Ok(resp) if (200..300).contains(&resp.status_code) => {
                if resp.body.iter().all(u8::is_ascii_whitespace) {
                    return AssetGenHealth {
                        provider_id: self.pid().to_owned(),
                        state: AssetGenHealthState::Healthy,
                        latency_ms: Some(latency_ms),
                        message: format!(
                            "diffusers HTTP backend ready (HTTP {})",
                            resp.status_code
                        ),
                        active_jobs: 0,
                    };
                }
                match resp.json(Some(self.pid())) {
                    Ok(val) => parse_health_json(
                        &val,
                        self.pid(),
                        latency_ms,
                        &format!("diffusers HTTP backend ready (HTTP {})", resp.status_code),
                    ),
                    Err(_) => AssetGenHealth {
                        provider_id: self.pid().to_owned(),
                        state: AssetGenHealthState::Healthy,
                        latency_ms: Some(latency_ms),
                        message: format!(
                            "diffusers HTTP backend returned HTTP {}",
                            resp.status_code
                        ),
                        active_jobs: 0,
                    },
                }
            }
            Ok(resp) => {
                let snippet = truncate_utf8(&resp.body, MAX_SNIPPET_CHARS);
                let message = if snippet.is_empty() {
                    format!("health check returned HTTP {}", resp.status_code)
                } else {
                    format!("health check returned HTTP {}: {snippet}", resp.status_code)
                };
                AssetGenHealth {
                    provider_id: self.pid().to_owned(),
                    state: AssetGenHealthState::Degraded,
                    latency_ms: Some(latency_ms),
                    message,
                    active_jobs: 0,
                }
            }
            Err(err) => AssetGenHealth {
                provider_id: self.pid().to_owned(),
                state: AssetGenHealthState::Offline,
                latency_ms: Some(latency_ms),
                message: err.message,
                active_jobs: 0,
            },
        }
    }

    fn subprocess_health_check(
        &self,
        program: &str,
        args: &[String],
        timeout_ms: u64,
    ) -> AssetGenHealth {
        let effective_timeout = timeout_ms.clamp(1, DEFAULT_HEALTH_TIMEOUT_MS);
        let mut payload = BTreeMap::new();
        payload.insert("op".to_owned(), JsonValue::String("health".to_owned()));
        let body = JsonValue::Object(payload);
        let start = Instant::now();
        let result = run_subprocess_json(program, args, effective_timeout, &body, self.pid());
        let latency_ms = elapsed_ms(start);

        match result {
            Ok((val, _stderr)) => {
                parse_health_json(&val, self.pid(), latency_ms, "diffusers subprocess ready")
            }
            Err(err) => AssetGenHealth {
                provider_id: self.pid().to_owned(),
                state: AssetGenHealthState::Offline,
                latency_ms: Some(latency_ms),
                message: err.message,
                active_jobs: 0,
            },
        }
    }

    fn http_job_get(
        &self,
        base_url: &str,
        timeout_ms: u64,
        job_id: &AssetGenJobId,
    ) -> Result<AssetGenJobStatus, AssetGenError> {
        let encoded_id = percent_encode_query(&job_id.0);
        let url = join_url(base_url, &format!("/v1/jobs/{encoded_id}"));
        let client = HttpClient::with_timeout_ms(timeout_ms);
        let resp = client.get(&url, Some(self.pid()))?;
        if resp.status_code == 404 {
            return Err(AssetGenError::job_not_found(Some(self.pid()), job_id));
        }
        if !(200..300).contains(&resp.status_code) {
            return Err(http_status_error(self.pid(), resp.status_code, &resp.body));
        }
        let val = resp.json(Some(self.pid()))?;
        parse_job_status(&val, self.pid(), Some(job_id), false)
    }

    fn http_job_cancel(
        &self,
        base_url: &str,
        timeout_ms: u64,
        job_id: &AssetGenJobId,
    ) -> Result<AssetGenJobStatus, AssetGenError> {
        let encoded_id = percent_encode_query(&job_id.0);
        let url = join_url(base_url, &format!("/v1/jobs/{encoded_id}/cancel"));
        let client = HttpClient::with_timeout_ms(timeout_ms);
        let body = JsonValue::Object(BTreeMap::new());
        let resp = client.post_json(&url, &body, Some(self.pid()))?;
        if resp.status_code == 404 {
            return Err(AssetGenError::job_not_found(Some(self.pid()), job_id));
        }
        if !(200..300).contains(&resp.status_code) {
            return Err(http_status_error(self.pid(), resp.status_code, &resp.body));
        }
        let val = resp.json(Some(self.pid()))?;
        parse_job_status(&val, self.pid(), Some(job_id), true)
    }
}

impl AssetGenProvider for DiffusersAdapter {
    fn info(&self) -> AssetGenProviderInfo {
        let endpoint = match &self.config.transport {
            DiffusersTransport::Http { base_url, .. } => Some(base_url.clone()),
            DiffusersTransport::Subprocess { program, .. } => Some(program.clone()),
        };
        AssetGenProviderInfo {
            id: self.config.id.clone(),
            display_name: self.config.display_name.clone(),
            kind: "diffusers".to_owned(),
            endpoint,
            capabilities: self.config.capabilities.clone(),
        }
    }

    fn health_check(&self) -> AssetGenHealth {
        match &self.config.transport {
            DiffusersTransport::Http {
                base_url,
                timeout_ms,
            } => self.http_health_check(base_url, *timeout_ms),
            DiffusersTransport::Subprocess {
                program,
                args,
                timeout_ms,
            } => self.subprocess_health_check(program, args, *timeout_ms),
        }
    }

    fn generate_image(
        &self,
        req: &GenerateImageRequest,
    ) -> Result<AssetGenResponse, AssetGenError> {
        let op = AssetGenOperation::GenerateImage;
        self.check_supported(op)?;
        req.validate()?;

        let mut payload = BTreeMap::new();
        payload.insert("prompt".to_owned(), JsonValue::String(req.prompt.clone()));
        if let Some(neg) = &req.negative_prompt {
            payload.insert("negative_prompt".to_owned(), JsonValue::String(neg.clone()));
        }
        payload.insert("width".to_owned(), JsonValue::Int(i64::from(req.width)));
        payload.insert("height".to_owned(), JsonValue::Int(i64::from(req.height)));
        if let Some(seed) = req.seed {
            payload.insert("seed".to_owned(), u64_to_json(seed));
        }
        if let Some(steps) = req.steps {
            payload.insert("steps".to_owned(), JsonValue::Int(i64::from(steps)));
        }
        if let Some(guidance) = req.guidance_scale {
            payload.insert(
                "guidance_scale".to_owned(),
                JsonValue::Float(f64::from(guidance)),
            );
        }
        payload.insert("format".to_owned(), JsonValue::String(req.format.clone()));
        payload.insert("extra".to_owned(), str_map_to_json(&req.extra));

        self.execute_op(op, "/v1/generate_image", payload)
    }

    fn edit_image(&self, req: &EditImageRequest) -> Result<AssetGenResponse, AssetGenError> {
        let op = AssetGenOperation::EditImage;
        self.check_supported(op)?;
        req.validate()?;

        let mut payload = BTreeMap::new();
        payload.insert(
            "source_image_base64".to_owned(),
            JsonValue::String(base64_encode(&req.source_image)),
        );
        if let Some(mask) = &req.mask_image {
            payload.insert(
                "mask_image_base64".to_owned(),
                JsonValue::String(base64_encode(mask)),
            );
        }
        payload.insert("prompt".to_owned(), JsonValue::String(req.prompt.clone()));
        payload.insert(
            "strength".to_owned(),
            JsonValue::Float(f64::from(req.strength)),
        );
        if let Some(seed) = req.seed {
            payload.insert("seed".to_owned(), u64_to_json(seed));
        }
        if let Some(steps) = req.steps {
            payload.insert("steps".to_owned(), JsonValue::Int(i64::from(steps)));
        }
        payload.insert("format".to_owned(), JsonValue::String(req.format.clone()));
        payload.insert("extra".to_owned(), str_map_to_json(&req.extra));

        self.execute_op(op, "/v1/edit_image", payload)
    }

    fn image_to_3d(&self, req: &ImageTo3dRequest) -> Result<AssetGenResponse, AssetGenError> {
        let op = AssetGenOperation::ImageTo3d;
        self.check_supported(op)?;
        req.validate()?;

        let mut payload = BTreeMap::new();
        payload.insert(
            "source_image_base64".to_owned(),
            JsonValue::String(base64_encode(&req.source_image)),
        );
        if let Some(prompt) = &req.prompt {
            payload.insert("prompt".to_owned(), JsonValue::String(prompt.clone()));
        }
        if let Some(polycount) = req.target_polycount {
            payload.insert(
                "target_polycount".to_owned(),
                JsonValue::Int(i64::from(polycount)),
            );
        }
        if let Some(seed) = req.seed {
            payload.insert("seed".to_owned(), u64_to_json(seed));
        }
        payload.insert(
            "mesh_format".to_owned(),
            JsonValue::String(req.mesh_format.clone()),
        );
        payload.insert(
            "generate_textures".to_owned(),
            JsonValue::Bool(req.generate_textures),
        );
        payload.insert("extra".to_owned(), str_map_to_json(&req.extra));

        self.execute_op(op, "/v1/image_to_3d", payload)
    }

    fn remove_bg(&self, req: &RemoveBgRequest) -> Result<AssetGenResponse, AssetGenError> {
        let op = AssetGenOperation::RemoveBg;
        self.check_supported(op)?;
        req.validate()?;

        let mut payload = BTreeMap::new();
        payload.insert(
            "source_image_base64".to_owned(),
            JsonValue::String(base64_encode(&req.source_image)),
        );
        payload.insert(
            "alpha_matting".to_owned(),
            JsonValue::Bool(req.alpha_matting),
        );
        payload.insert("format".to_owned(), JsonValue::String(req.format.clone()));
        payload.insert("extra".to_owned(), str_map_to_json(&req.extra));

        self.execute_op(op, "/v1/remove_bg", payload)
    }

    fn job_status(&self, job_id: &AssetGenJobId) -> Result<AssetGenJobStatus, AssetGenError> {
        match &self.config.transport {
            DiffusersTransport::Http {
                base_url,
                timeout_ms,
            } => self.http_job_get(base_url, *timeout_ms, job_id),
            DiffusersTransport::Subprocess {
                program,
                args,
                timeout_ms,
            } => {
                let mut payload = BTreeMap::new();
                payload.insert("op".to_owned(), JsonValue::String("job_status".to_owned()));
                payload.insert("job_id".to_owned(), JsonValue::String(job_id.0.clone()));
                let body = JsonValue::Object(payload);
                let (json, stderr_snippet) =
                    run_subprocess_json(program, args, *timeout_ms, &body, self.pid())?;
                check_top_level_error(&json, self.pid(), &stderr_snippet, true)?;
                parse_job_status(&json, self.pid(), Some(job_id), false)
            }
        }
    }

    fn cancel_job(&self, job_id: &AssetGenJobId) -> Result<AssetGenJobStatus, AssetGenError> {
        if !self.config.capabilities.cancellation {
            return Err(AssetGenError::new(
                AssetGenErrorKind::UnsupportedOperation,
                Some(self.pid()),
                "unsupported_operation",
                format!("provider '{}' does not support job cancellation", self.pid()),
                false,
            ));
        }
        match &self.config.transport {
            DiffusersTransport::Http {
                base_url,
                timeout_ms,
            } => self.http_job_cancel(base_url, *timeout_ms, job_id),
            DiffusersTransport::Subprocess {
                program,
                args,
                timeout_ms,
            } => {
                let mut payload = BTreeMap::new();
                payload.insert("op".to_owned(), JsonValue::String("cancel_job".to_owned()));
                payload.insert("job_id".to_owned(), JsonValue::String(job_id.0.clone()));
                let body = JsonValue::Object(payload);
                let (json, stderr_snippet) =
                    run_subprocess_json(program, args, *timeout_ms, &body, self.pid())?;
                check_top_level_error(&json, self.pid(), &stderr_snippet, true)?;
                parse_job_status(&json, self.pid(), Some(job_id), true)
            }
        }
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

fn str_map_to_json(map: &BTreeMap<String, String>) -> JsonValue {
    let mut obj = BTreeMap::new();
    for (k, v) in map {
        obj.insert(k.clone(), JsonValue::String(v.clone()));
    }
    JsonValue::Object(obj)
}

fn truncate_utf8(bytes: &[u8], max_chars: usize) -> String {
    let text = String::from_utf8_lossy(bytes);
    let trimmed = text.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_owned();
    }
    let mut out: String = trimmed.chars().take(max_chars).collect();
    out.push_str("...");
    out
}

fn format_stderr_suffix(stderr_snippet: &str) -> String {
    if stderr_snippet.is_empty() {
        String::new()
    } else {
        format!(" (stderr: {stderr_snippet})")
    }
}

fn http_status_error(provider_id: &str, status_code: u16, body: &[u8]) -> AssetGenError {
    let snippet = truncate_utf8(body, MAX_SNIPPET_CHARS);
    let message = if snippet.is_empty() {
        format!("diffusers HTTP request failed with status {status_code}")
    } else {
        format!("diffusers HTTP request failed with status {status_code}: {snippet}")
    };
    let retryable = status_code == 429 || status_code >= 500;
    AssetGenError::backend_failure(
        Some(provider_id),
        format!("http_{status_code}"),
        message,
        retryable,
    )
}

enum BoundedReadOutcome {
    Ok(Vec<u8>),
    TooLarge,
    Io(io::Error),
}

fn read_stream_bounded<R: Read>(mut reader: R, max_bytes: usize, drain_excess: bool) -> BoundedReadOutcome {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    let mut too_large = false;
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                if !too_large {
                    let remaining = max_bytes.saturating_sub(buf.len());
                    if n <= remaining {
                        buf.extend_from_slice(&chunk[..n]);
                    } else if drain_excess {
                        buf.extend_from_slice(&chunk[..remaining]);
                        too_large = true;
                    } else {
                        return BoundedReadOutcome::TooLarge;
                    }
                }
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return BoundedReadOutcome::Io(err),
        }
    }
    BoundedReadOutcome::Ok(buf)
}

fn kill_and_wait(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

fn poll_channel<T>(rx: &mpsc::Receiver<T>, slot: &mut Option<T>, default: impl FnOnce() -> T) {
    if slot.is_none() {
        match rx.try_recv() {
            Ok(val) => *slot = Some(val),
            Err(mpsc::TryRecvError::Empty) => {}
            Err(mpsc::TryRecvError::Disconnected) => *slot = Some(default()),
        }
    }
}

fn wait_one_channel<T>(
    rx: &mpsc::Receiver<T>,
    timeout: Duration,
    default: impl FnOnce() -> T,
) -> Option<T> {
    match rx.recv_timeout(timeout) {
        Ok(val) => Some(val),
        Err(mpsc::RecvTimeoutError::Timeout) => None,
        Err(mpsc::RecvTimeoutError::Disconnected) => Some(default()),
    }
}

fn wait_channel_with_deadline<T>(
    rx: &mpsc::Receiver<T>,
    slot: Option<T>,
    deadline: Instant,
    default: impl FnOnce() -> T,
) -> Option<T> {
    if slot.is_some() {
        return slot;
    }
    let remaining = deadline.saturating_duration_since(Instant::now());
    wait_one_channel(rx, remaining, default)
}

fn format_stderr_outcome(outcome: &BoundedReadOutcome) -> String {
    match outcome {
        BoundedReadOutcome::Ok(bytes) => truncate_utf8(bytes, MAX_SNIPPET_CHARS),
        BoundedReadOutcome::TooLarge => "[stderr truncated]".to_owned(),
        BoundedReadOutcome::Io(_) => String::new(),
    }
}

fn stdout_too_large_error(provider_id: &str, program: &str, stderr_suffix: &str) -> AssetGenError {
    AssetGenError::transport(
        Some(provider_id),
        format!(
            "diffusers subprocess '{program}' stdout exceeded {MAX_RESPONSE_BYTES} bytes{stderr_suffix}"
        ),
    )
}

fn run_subprocess_json(
    program: &str,
    args: &[String],
    timeout_ms: u64,
    payload: &JsonValue,
    provider_id: &str,
) -> Result<(JsonValue, String), AssetGenError> {
    let mut request_line = to_json_canonical(payload)
        .map_err(|e| AssetGenError::invalid_request(format!("failed to serialize JSON: {e}")))?;
    request_line.push('\n');

    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| {
            if err.kind() == io::ErrorKind::NotFound {
                AssetGenError::offline(
                    Some(provider_id),
                    format!("diffusers subprocess binary '{program}' not found: {err}"),
                )
            } else {
                map_io_error(&err, Some(provider_id), "spawning diffusers subprocess")
            }
        })?;

    let stdin = child.stdin.take();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let (write_tx, write_rx) = mpsc::channel::<Result<(), io::Error>>();
    let (stdout_tx, stdout_rx) = mpsc::channel::<BoundedReadOutcome>();
    let (stderr_tx, stderr_rx) = mpsc::channel::<BoundedReadOutcome>();

    // Detach I/O threads by dropping their JoinHandles so a grandchild holding pipes open
    // can never block timeout enforcement or normal-exit completion past `deadline`.
    drop(thread::spawn(move || {
        let res = match stdin {
            Some(mut input) => input
                .write_all(request_line.as_bytes())
                .and_then(|()| input.flush()),
            None => Ok(()),
        };
        let _ = write_tx.send(res);
    }));

    drop(thread::spawn(move || {
        let outcome = match stdout {
            Some(out) => read_stream_bounded(out, MAX_RESPONSE_BYTES, false),
            None => BoundedReadOutcome::Ok(Vec::new()),
        };
        let _ = stdout_tx.send(outcome);
    }));

    drop(thread::spawn(move || {
        let outcome = match stderr {
            Some(err_pipe) => read_stream_bounded(err_pipe, MAX_STDERR_BYTES, true),
            None => BoundedReadOutcome::Ok(Vec::new()),
        };
        let _ = stderr_tx.send(outcome);
    }));

    let mut write_res: Option<Result<(), io::Error>> = None;
    let mut stdout_outcome: Option<BoundedReadOutcome> = None;
    let mut stderr_outcome: Option<BoundedReadOutcome> = None;

    let deadline = Instant::now() + Duration::from_millis(timeout_ms.max(1));
    let timeout_err = || {
        AssetGenError::timeout(
            Some(provider_id),
            format!("diffusers subprocess '{program}' timed out after {timeout_ms}ms"),
        )
    };

    let exit_status = loop {
        poll_channel(&write_rx, &mut write_res, || Ok(()));
        poll_channel(&stdout_rx, &mut stdout_outcome, || {
            BoundedReadOutcome::Ok(Vec::new())
        });
        poll_channel(&stderr_rx, &mut stderr_outcome, || {
            BoundedReadOutcome::Ok(Vec::new())
        });

        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if matches!(stdout_outcome, Some(BoundedReadOutcome::TooLarge)) {
                    kill_and_wait(&mut child);
                    poll_channel(&stderr_rx, &mut stderr_outcome, || {
                        BoundedReadOutcome::Ok(Vec::new())
                    });
                    let stderr_snippet = stderr_outcome
                        .as_ref()
                        .map(format_stderr_outcome)
                        .unwrap_or_default();
                    return Err(stdout_too_large_error(
                        provider_id,
                        program,
                        &format_stderr_suffix(&stderr_snippet),
                    ));
                }
                if Instant::now() >= deadline {
                    kill_and_wait(&mut child);
                    return Err(timeout_err());
                }
                let remaining = deadline.saturating_duration_since(Instant::now());
                let wait = remaining.min(Duration::from_millis(SUBPROCESS_POLL_INTERVAL_MS));
                if stdout_outcome.is_none() {
                    stdout_outcome =
                        wait_one_channel(&stdout_rx, wait, || BoundedReadOutcome::Ok(Vec::new()));
                } else if stderr_outcome.is_none() {
                    stderr_outcome =
                        wait_one_channel(&stderr_rx, wait, || BoundedReadOutcome::Ok(Vec::new()));
                } else if write_res.is_none() {
                    write_res = wait_one_channel(&write_rx, wait, || Ok(()));
                } else {
                    thread::sleep(wait);
                }
            }
            Err(err) => {
                kill_and_wait(&mut child);
                return Err(map_io_error(
                    &err,
                    Some(provider_id),
                    "waiting for diffusers subprocess",
                ));
            }
        }
    };

    let stdout_outcome = wait_channel_with_deadline(&stdout_rx, stdout_outcome, deadline, || {
        BoundedReadOutcome::Ok(Vec::new())
    })
    .ok_or_else(timeout_err)?;
    if matches!(stdout_outcome, BoundedReadOutcome::TooLarge) {
        poll_channel(&stderr_rx, &mut stderr_outcome, || {
            BoundedReadOutcome::Ok(Vec::new())
        });
        let stderr_snippet = stderr_outcome
            .as_ref()
            .map(format_stderr_outcome)
            .unwrap_or_default();
        return Err(stdout_too_large_error(
            provider_id,
            program,
            &format_stderr_suffix(&stderr_snippet),
        ));
    }
    let stderr_outcome = wait_channel_with_deadline(&stderr_rx, stderr_outcome, deadline, || {
        BoundedReadOutcome::Ok(Vec::new())
    })
    .ok_or_else(timeout_err)?;
    let write_res =
        wait_channel_with_deadline(&write_rx, write_res, deadline, || Ok(())).ok_or_else(timeout_err)?;

    let stderr_snippet = format_stderr_outcome(&stderr_outcome);
    let stderr_suffix = format_stderr_suffix(&stderr_snippet);

    let stdout_bytes = match stdout_outcome {
        BoundedReadOutcome::Ok(bytes) => bytes,
        BoundedReadOutcome::TooLarge => {
            return Err(stdout_too_large_error(provider_id, program, &stderr_suffix));
        }
        BoundedReadOutcome::Io(err) => {
            return Err(map_io_error(
                &err,
                Some(provider_id),
                "reading diffusers subprocess stdout",
            ));
        }
    };

    if !exit_status.success() {
        return Err(AssetGenError::backend_failure(
            Some(provider_id),
            "subprocess_failed",
            format!(
                "diffusers subprocess '{program}' exited with status {exit_status}{stderr_suffix}"
            ),
            false,
        ));
    }

    if let Err(err) = write_res
        && err.kind() != io::ErrorKind::BrokenPipe
    {
        return Err(map_io_error(
            &err,
            Some(provider_id),
            "writing diffusers subprocess stdin",
        ));
    }

    let stdout_text = std::str::from_utf8(&stdout_bytes).map_err(|err| {
        AssetGenError::backend_failure(
            Some(provider_id),
            "invalid_utf8",
            format!("diffusers subprocess produced invalid UTF-8: {err}{stderr_suffix}"),
            false,
        )
    })?;
    if stdout_text.trim().is_empty() {
        return Err(AssetGenError::backend_failure(
            Some(provider_id),
            "empty_response",
            format!("diffusers subprocess '{program}' produced empty stdout{stderr_suffix}"),
            false,
        ));
    }

    let parsed = parse_json(stdout_text).map_err(|err| {
        AssetGenError::backend_failure(
            Some(provider_id),
            "invalid_json",
            format!("diffusers subprocess returned invalid JSON: {err}{stderr_suffix}"),
            false,
        )
    })?;

    Ok((parsed, stderr_snippet))
}

fn check_top_level_error(
    val: &JsonValue,
    provider_id: &str,
    stderr_snippet: &str,
    allow_failed_job_error: bool,
) -> Result<(), AssetGenError> {
    let Some(map) = val.as_object() else {
        return Ok(());
    };
    let ok_false = matches!(map.get("ok"), Some(JsonValue::Bool(false)));
    let error_val = match map.get("error") {
        Some(JsonValue::Null) | None => None,
        Some(v) => Some(v),
    };
    if !ok_false && error_val.is_none() {
        return Ok(());
    }
    if allow_failed_job_error
        && !ok_false
        && let Some(state_str) = map
            .get("status")
            .or_else(|| map.get("state"))
            .and_then(JsonValue::as_str)
        && matches!(
            state_str.trim().to_ascii_lowercase().as_str(),
            "failed" | "error"
        )
    {
        return Ok(());
    }

    let message = match error_val {
        Some(JsonValue::String(s)) => s.clone(),
        Some(JsonValue::Object(obj)) => obj
            .get("message")
            .and_then(JsonValue::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| {
                to_json_canonical(&JsonValue::Object(obj.clone()))
                    .unwrap_or_else(|_| "backend returned error".to_owned())
            }),
        Some(other) => {
            to_json_canonical(other).unwrap_or_else(|_| "backend returned error".to_owned())
        }
        None => "backend returned ok=false".to_owned(),
    };
    let suffix = format_stderr_suffix(stderr_snippet);
    Err(AssetGenError::backend_failure(
        Some(provider_id),
        "backend_error",
        format!("{message}{suffix}"),
        false,
    ))
}

fn parse_health_json(
    val: &JsonValue,
    provider_id: &str,
    latency_ms: u64,
    default_message: &str,
) -> AssetGenHealth {
    let Some(map) = val.as_object() else {
        return AssetGenHealth {
            provider_id: provider_id.to_owned(),
            state: AssetGenHealthState::Healthy,
            latency_ms: Some(latency_ms),
            message: default_message.to_owned(),
            active_jobs: 0,
        };
    };

    let active_jobs = map
        .get("active_jobs")
        .and_then(parse_opt_u64)
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(0);

    let ok_flag = map.get("ok").and_then(JsonValue::as_bool);
    let raw_state = map
        .get("status")
        .or_else(|| map.get("state"))
        .and_then(JsonValue::as_str)
        .map(|s| s.trim().to_ascii_lowercase());

    let state = match raw_state.as_deref() {
        Some("degraded") => AssetGenHealthState::Degraded,
        Some("offline" | "unhealthy" | "down" | "error") => AssetGenHealthState::Offline,
        Some("healthy" | "ok" | "ready") => AssetGenHealthState::Healthy,
        _ => {
            if ok_flag == Some(false) {
                AssetGenHealthState::Degraded
            } else {
                AssetGenHealthState::Healthy
            }
        }
    };

    let message = map
        .get("message")
        .or_else(|| map.get("error"))
        .and_then(JsonValue::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| default_message.to_owned());

    AssetGenHealth {
        provider_id: provider_id.to_owned(),
        state,
        latency_ms: Some(latency_ms),
        message,
        active_jobs,
    }
}

fn parse_job_state(raw: &str, provider_id: &str) -> Result<AssetGenJobState, AssetGenError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "queued" | "pending" => Ok(AssetGenJobState::Queued),
        "running" | "in_progress" | "processing" => Ok(AssetGenJobState::Running),
        "succeeded" | "completed" | "done" | "ok" => Ok(AssetGenJobState::Succeeded),
        "failed" | "error" => Ok(AssetGenJobState::Failed),
        "cancelled" | "canceled" => Ok(AssetGenJobState::Cancelled),
        other => Err(AssetGenError::backend_failure(
            Some(provider_id),
            "invalid_state",
            format!("unrecognized job state '{other}'"),
            false,
        )),
    }
}

fn parse_operation(raw: &str) -> Option<AssetGenOperation> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "generate_image" => Some(AssetGenOperation::GenerateImage),
        "edit_image" => Some(AssetGenOperation::EditImage),
        "image_to_3d" => Some(AssetGenOperation::ImageTo3d),
        "remove_bg" => Some(AssetGenOperation::RemoveBg),
        _ => None,
    }
}

fn parse_opt_u64(val: &JsonValue) -> Option<u64> {
    match val {
        JsonValue::Int(i) => u64::try_from(*i).ok(),
        JsonValue::String(s) => s.trim().parse::<u64>().ok(),
        _ => None,
    }
}

fn parse_opt_u32(val: &JsonValue) -> Option<u32> {
    parse_opt_u64(val).and_then(|n| u32::try_from(n).ok())
}

fn parse_metadata(
    val: Option<&JsonValue>,
    provider_id: &str,
) -> Result<BTreeMap<String, String>, AssetGenError> {
    let mut out = BTreeMap::new();
    let Some(meta_val) = val else {
        return Ok(out);
    };
    if matches!(meta_val, JsonValue::Null) {
        return Ok(out);
    }
    let map = meta_val.as_object().ok_or_else(|| {
        AssetGenError::backend_failure(
            Some(provider_id),
            "invalid_response",
            "artifact metadata must be a JSON object",
            false,
        )
    })?;
    for (k, v) in map {
        let s = match v {
            JsonValue::String(text) => text.clone(),
            JsonValue::Bool(b) => b.to_string(),
            JsonValue::Int(i) => i.to_string(),
            JsonValue::Float(f) => f.to_string(),
            JsonValue::Null => "null".to_owned(),
            other => to_json_canonical(other).unwrap_or_default(),
        };
        out.insert(k.clone(), s);
    }
    Ok(out)
}

fn infer_artifact_kind(
    raw_kind: Option<&str>,
    mime_type: Option<&str>,
    filename: Option<&str>,
    provider_id: &str,
) -> Result<AssetGenArtifactKind, AssetGenError> {
    let mime_lc = mime_type.map(str::to_ascii_lowercase).unwrap_or_default();
    let file_lc = filename.map(str::to_ascii_lowercase).unwrap_or_default();

    let kind = match raw_kind.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("image_png" | "png") => AssetGenArtifactKind::ImagePng,
        Some("image_rgba" | "rgba") => AssetGenArtifactKind::ImageRgba,
        Some("image" | "texture") => {
            if mime_lc.contains("rgba") || file_lc.ends_with(".rgba") {
                AssetGenArtifactKind::ImageRgba
            } else {
                AssetGenArtifactKind::ImagePng
            }
        }
        Some("mesh_glb" | "glb") => AssetGenArtifactKind::MeshGlb,
        Some("mesh_obj" | "obj") => AssetGenArtifactKind::MeshObj,
        Some("mesh") => {
            if mime_lc.contains("obj") || file_lc.ends_with(".obj") {
                AssetGenArtifactKind::MeshObj
            } else {
                AssetGenArtifactKind::MeshGlb
            }
        }
        Some("mask_png" | "mask") => AssetGenArtifactKind::MaskPng,
        Some("metadata_json" | "metadata" | "json") => AssetGenArtifactKind::MetadataJson,
        Some(other) => {
            return Err(AssetGenError::backend_failure(
                Some(provider_id),
                "invalid_artifact_kind",
                format!("unrecognized artifact kind '{other}'"),
                false,
            ));
        }
        None => {
            if mime_lc.contains("gltf") || file_lc.ends_with(".glb") {
                AssetGenArtifactKind::MeshGlb
            } else if mime_lc.contains("obj") || file_lc.ends_with(".obj") {
                AssetGenArtifactKind::MeshObj
            } else if mime_lc.contains("json") || file_lc.ends_with(".json") {
                AssetGenArtifactKind::MetadataJson
            } else if mime_lc.contains("rgba") || file_lc.ends_with(".rgba") {
                AssetGenArtifactKind::ImageRgba
            } else {
                AssetGenArtifactKind::ImagePng
            }
        }
    };
    Ok(kind)
}

fn default_mime_and_ext(kind: AssetGenArtifactKind) -> (&'static str, &'static str) {
    match kind {
        AssetGenArtifactKind::ImagePng | AssetGenArtifactKind::MaskPng => ("image/png", "png"),
        AssetGenArtifactKind::ImageRgba => ("application/octet-stream", "rgba"),
        AssetGenArtifactKind::MeshGlb => ("model/gltf-binary", "glb"),
        AssetGenArtifactKind::MeshObj => ("text/plain", "obj"),
        AssetGenArtifactKind::MetadataJson => ("application/json", "json"),
    }
}

fn parse_artifacts(
    val: Option<&JsonValue>,
    provider_id: &str,
    job_id: &AssetGenJobId,
) -> Result<Vec<AssetGenArtifact>, AssetGenError> {
    let Some(arr_val) = val else {
        return Ok(Vec::new());
    };
    if matches!(arr_val, JsonValue::Null) {
        return Ok(Vec::new());
    }
    let items = arr_val.as_array().ok_or_else(|| {
        AssetGenError::backend_failure(
            Some(provider_id),
            "invalid_response",
            "expected 'artifacts' to be a JSON array",
            false,
        )
    })?;

    if items.len() > MAX_ARTIFACTS_PER_RESPONSE {
        return Err(AssetGenError::backend_failure(
            Some(provider_id),
            "too_many_artifacts",
            format!(
                "diffusers response contained {} artifacts, exceeding limit of {MAX_ARTIFACTS_PER_RESPONSE}",
                items.len()
            ),
            false,
        ));
    }

    let mut artifacts = Vec::with_capacity(items.len());
    let mut total_artifact_bytes = 0usize;
    for (idx, item) in items.iter().enumerate() {
        let map = item.as_object().ok_or_else(|| {
            AssetGenError::backend_failure(
                Some(provider_id),
                "invalid_response",
                format!("artifact[{idx}] must be a JSON object"),
                false,
            )
        })?;

        let raw_kind = map.get("kind").and_then(JsonValue::as_str);
        let raw_mime = map.get("mime_type").and_then(JsonValue::as_str);
        let raw_filename = map.get("filename").and_then(JsonValue::as_str);
        let kind = infer_artifact_kind(raw_kind, raw_mime, raw_filename, provider_id)?;
        let (default_mime, default_ext) = default_mime_and_ext(kind);

        let id = map
            .get("id")
            .and_then(JsonValue::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| format!("{}-artifact-{idx}", job_id.0));
        let mime_type = raw_mime.unwrap_or(default_mime).to_owned();
        let filename = raw_filename
            .map(str::to_owned)
            .unwrap_or_else(|| format!("{id}.{default_ext}"));

        let b64_opt = map
            .get("data_base64")
            .or_else(|| map.get("bytes_base64"))
            .and_then(JsonValue::as_str);
        let declared_sha = map
            .get("sha256")
            .or_else(|| map.get("sha256_hex"))
            .and_then(JsonValue::as_str);

        let bytes = match b64_opt {
            Some(b64) => {
                let decoded = base64_decode(b64).map_err(|err| {
                    AssetGenError::backend_failure(
                        Some(provider_id),
                        "invalid_artifact_data",
                        format!("artifact[{idx}] has invalid base64 payload: {err}"),
                        false,
                    )
                })?;
                if decoded.len() > MAX_RESPONSE_BYTES {
                    return Err(AssetGenError::backend_failure(
                        Some(provider_id),
                        "artifact_too_large",
                        format!(
                            "artifact[{idx}] decoded payload exceeds {MAX_RESPONSE_BYTES} bytes"
                        ),
                        false,
                    ));
                }
                total_artifact_bytes = total_artifact_bytes
                    .checked_add(decoded.len())
                    .filter(|&total| total <= MAX_TOTAL_ARTIFACT_BYTES)
                    .ok_or_else(|| {
                        AssetGenError::backend_failure(
                            Some(provider_id),
                            "artifact_too_large",
                            format!(
                                "total artifact bytes exceed {MAX_TOTAL_ARTIFACT_BYTES} bytes"
                            ),
                            false,
                        )
                    })?;
                if let Some(expected_hex) = declared_sha {
                    let actual_hex = sha256_hex(&decoded);
                    if !actual_hex.eq_ignore_ascii_case(expected_hex.trim()) {
                        return Err(AssetGenError::backend_failure(
                            Some(provider_id),
                            "sha256_mismatch",
                            format!(
                                "artifact[{idx}] sha256 mismatch: expected {}, got {actual_hex}",
                                expected_hex.trim()
                            ),
                            false,
                        ));
                    }
                }
                decoded
            }
            None => Vec::new(),
        };

        let width = map.get("width").and_then(parse_opt_u32);
        let height = map.get("height").and_then(parse_opt_u32);
        let metadata = parse_metadata(map.get("metadata"), provider_id)?;

        let mut artifact =
            AssetGenArtifact::new(id, kind, mime_type, filename, bytes, width, height, metadata);
        if b64_opt.is_none()
            && let Some(expected_hex) = declared_sha
        {
            artifact.sha256_hex = expected_hex.trim().to_ascii_lowercase();
        }
        artifacts.push(artifact);
    }

    Ok(artifacts)
}

fn parse_embedded_error(val: Option<&JsonValue>, provider_id: &str) -> Option<AssetGenError> {
    let err_val = val?;
    match err_val {
        JsonValue::Null => None,
        JsonValue::String(s) => Some(AssetGenError::backend_failure(
            Some(provider_id),
            "backend_error",
            s.clone(),
            false,
        )),
        JsonValue::Object(map) => {
            let code = map
                .get("code")
                .and_then(JsonValue::as_str)
                .unwrap_or("backend_error");
            let message = map
                .get("message")
                .and_then(JsonValue::as_str)
                .unwrap_or("backend reported job failure");
            let retryable = map
                .get("retryable")
                .and_then(JsonValue::as_bool)
                .unwrap_or(false);
            let kind = match map
                .get("kind")
                .and_then(JsonValue::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .as_deref()
            {
                Some("offline") => AssetGenErrorKind::Offline,
                Some("invalid_request") => AssetGenErrorKind::InvalidRequest,
                Some("unsupported_operation") => AssetGenErrorKind::UnsupportedOperation,
                Some("job_not_found") => AssetGenErrorKind::JobNotFound,
                Some("cancelled") => AssetGenErrorKind::Cancelled,
                Some("timeout") => AssetGenErrorKind::Timeout,
                Some("transport") => AssetGenErrorKind::Transport,
                Some("provider_not_found") => AssetGenErrorKind::ProviderNotFound,
                _ => AssetGenErrorKind::BackendFailure,
            };
            Some(AssetGenError::new(
                kind,
                Some(provider_id),
                code,
                message,
                retryable,
            ))
        }
        other => Some(AssetGenError::backend_failure(
            Some(provider_id),
            "backend_error",
            to_json_canonical(other).unwrap_or_else(|_| "backend reported job failure".to_owned()),
            false,
        )),
    }
}

fn parse_generation_response(
    val: &JsonValue,
    provider_id: &str,
    operation: AssetGenOperation,
) -> Result<AssetGenResponse, AssetGenError> {
    let map = val.as_object().ok_or_else(|| {
        AssetGenError::backend_failure(
            Some(provider_id),
            "invalid_response",
            "expected JSON object in diffusers response",
            false,
        )
    })?;

    check_top_level_error(val, provider_id, "", false)?;

    let job_id_str = map
        .get("job_id")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| {
            AssetGenError::backend_failure(
                Some(provider_id),
                "invalid_response",
                "missing 'job_id' in diffusers response",
                false,
            )
        })?;
    let job_id = AssetGenJobId(job_id_str.to_owned());

    let artifacts = parse_artifacts(map.get("artifacts"), provider_id, &job_id)?;

    let state = match map
        .get("status")
        .or_else(|| map.get("state"))
        .and_then(JsonValue::as_str)
    {
        Some(raw) => parse_job_state(raw, provider_id)?,
        None => {
            if artifacts.is_empty() {
                AssetGenJobState::Queued
            } else {
                AssetGenJobState::Succeeded
            }
        }
    };

    let seed_used = map.get("seed_used").and_then(parse_opt_u64);

    let mut warnings = Vec::new();
    if let Some(arr) = map.get("warnings").and_then(JsonValue::as_array) {
        for item in arr {
            if let Some(s) = item.as_str() {
                warnings.push(s.to_owned());
            }
        }
    }

    Ok(AssetGenResponse {
        job_id,
        provider_id: provider_id.to_owned(),
        operation,
        state,
        artifacts,
        seed_used,
        warnings,
    })
}

fn parse_job_status(
    val: &JsonValue,
    provider_id: &str,
    expected_job_id: Option<&AssetGenJobId>,
    default_cancelled: bool,
) -> Result<AssetGenJobStatus, AssetGenError> {
    let map = val.as_object().ok_or_else(|| {
        AssetGenError::backend_failure(
            Some(provider_id),
            "invalid_response",
            "expected JSON object in diffusers job status response",
            false,
        )
    })?;

    check_top_level_error(val, provider_id, "", true)?;

    let job_id = match map.get("job_id").and_then(JsonValue::as_str) {
        Some(s) => AssetGenJobId(s.to_owned()),
        None => match expected_job_id {
            Some(id) => id.clone(),
            None => {
                return Err(AssetGenError::backend_failure(
                    Some(provider_id),
                    "invalid_response",
                    "missing 'job_id' in diffusers job status response",
                    false,
                ));
            }
        },
    };

    let state = match map
        .get("status")
        .or_else(|| map.get("state"))
        .and_then(JsonValue::as_str)
    {
        Some(raw) => parse_job_state(raw, provider_id)?,
        None if default_cancelled => AssetGenJobState::Cancelled,
        None => {
            return Err(AssetGenError::backend_failure(
                Some(provider_id),
                "invalid_response",
                "missing 'status'/'state' in diffusers job status response",
                false,
            ));
        }
    };

    let operation = map
        .get("operation")
        .and_then(JsonValue::as_str)
        .and_then(parse_operation)
        .unwrap_or(AssetGenOperation::GenerateImage);

    let default_progress = if state == AssetGenJobState::Succeeded {
        1.0
    } else {
        0.0
    };
    let progress = map
        .get("progress")
        .and_then(JsonValue::as_f64)
        .map(|f| f as f32)
        .unwrap_or(default_progress);

    let message = map
        .get("message")
        .and_then(JsonValue::as_str)
        .map(str::to_owned)
        .unwrap_or_default();

    let artifacts = parse_artifacts(map.get("artifacts"), provider_id, &job_id)?;
    let error = parse_embedded_error(map.get("error"), provider_id);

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
