//! ComfyUI HTTP API adapter implementing [`AssetGenProvider`].

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use crate::asset_gen::provider::AssetGenProvider;
use crate::asset_gen::types::{
    AssetGenArtifact, AssetGenArtifactKind, AssetGenCapabilities, AssetGenError,
    AssetGenErrorKind, AssetGenHealth, AssetGenHealthState, AssetGenJobId, AssetGenJobState,
    AssetGenJobStatus, AssetGenOperation, AssetGenProviderInfo, AssetGenResponse, EditImageRequest,
    GenerateImageRequest, ImageTo3dRequest, RemoveBgRequest,
};
use crate::json::{JsonValue, parse_json, to_json_canonical};

use super::http::{
    DEFAULT_HEALTH_TIMEOUT_MS, DEFAULT_OP_TIMEOUT_MS, HttpClient, HttpClientConfig, base64_encode,
    join_url, percent_encode_query,
};

const COMFYUI_MAX_RES: [u32; 2] = [4096, 4096];
const DEFAULT_STEPS: u32 = 20;
const DEFAULT_GUIDANCE_SCALE: f32 = 7.5;
const OUTPUT_KEYS: [&str; 4] = ["images", "gifs", "meshes", "files"];
const MAX_ERROR_SNIPPET_CHARS: usize = 256;
const MAX_ARTIFACTS_PER_RESPONSE: usize = 16;
const MAX_TOTAL_ARTIFACT_BYTES: usize = 32 * 1024 * 1024;

/// Configuration for [`ComfyUiAdapter`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComfyUiConfig {
    /// Stable provider identifier.
    pub id: String,
    /// Human-readable display name.
    pub display_name: String,
    /// Base HTTP URL of the ComfyUI server (for example `http://127.0.0.1:8188`).
    pub base_url: String,
    /// Per-request timeout in milliseconds.
    pub timeout_ms: u64,
    /// Workflow JSON templates keyed by supported operation.
    pub workflow_templates: BTreeMap<AssetGenOperation, String>,
}

impl ComfyUiConfig {
    /// Creates a new configuration with default display name, timeout, and no templates.
    #[must_use]
    pub fn new(id: impl Into<String>, base_url: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            display_name: "ComfyUI".to_owned(),
            base_url: base_url.into(),
            timeout_ms: DEFAULT_OP_TIMEOUT_MS,
            workflow_templates: BTreeMap::new(),
        }
    }
}

/// Asset-generation adapter backed by a ComfyUI HTTP server.
#[derive(Debug, Clone)]
pub struct ComfyUiAdapter {
    config: ComfyUiConfig,
    job_ops: Arc<Mutex<BTreeMap<AssetGenJobId, AssetGenOperation>>>,
}

impl ComfyUiAdapter {
    /// Creates a new ComfyUI adapter from `config`.
    #[must_use]
    pub fn new(config: ComfyUiConfig) -> Self {
        Self {
            config,
            job_ops: Arc::new(Mutex::new(BTreeMap::new())),
        }
    }

    /// Returns a reference to this adapter's configuration.
    #[must_use]
    pub fn config(&self) -> &ComfyUiConfig {
        &self.config
    }

    fn client(&self, timeout_ms: u64) -> HttpClient {
        HttpClient::with_timeout_ms(timeout_ms)
    }

    fn client_with_max_bytes(&self, timeout_ms: u64, max_response_bytes: usize) -> HttpClient {
        let mut config = HttpClientConfig::with_timeout_ms(timeout_ms);
        config.max_response_bytes = max_response_bytes;
        HttpClient::new(config)
    }

    fn pid(&self) -> &str {
        self.config.id.as_str()
    }

    fn remember_job_op(&self, job_id: &AssetGenJobId, op: AssetGenOperation) {
        let mut guard = self.job_ops.lock().unwrap_or_else(PoisonError::into_inner);
        guard.insert(job_id.clone(), op);
    }

    fn lookup_job_op(&self, job_id: &AssetGenJobId) -> AssetGenOperation {
        let guard = self.job_ops.lock().unwrap_or_else(PoisonError::into_inner);
        guard
            .get(job_id)
            .copied()
            .unwrap_or(AssetGenOperation::GenerateImage)
    }

    fn render_workflow(
        &self,
        op: AssetGenOperation,
        vars: &BTreeMap<String, String>,
    ) -> Result<JsonValue, AssetGenError> {
        let template = self
            .config
            .workflow_templates
            .get(&op)
            .ok_or_else(|| AssetGenError::unsupported(Some(self.pid()), op))?;
        let rendered = render_template(template, vars);
        parse_json(&rendered).map_err(|err| {
            AssetGenError::invalid_request(format!(
                "rendered workflow template for '{}' is invalid JSON: {err}",
                op.as_str()
            ))
        })
    }

    fn submit_workflow(
        &self,
        op: AssetGenOperation,
        vars: &BTreeMap<String, String>,
        seed_used: Option<u64>,
    ) -> Result<AssetGenResponse, AssetGenError> {
        let workflow = self.render_workflow(op, vars)?;
        let mut payload = BTreeMap::new();
        payload.insert("prompt".to_owned(), workflow);
        payload.insert("client_id".to_owned(), JsonValue::String(self.config.id.clone()));

        let client = self.client(self.config.timeout_ms);
        let prompt_url = join_url(&self.config.base_url, "/prompt");
        let response_json = client.post_json_expect_ok(
            &prompt_url,
            &JsonValue::Object(payload),
            Some(self.pid()),
        )?;

        let prompt_id = extract_prompt_id(&response_json, self.pid())?;
        let job_id = AssetGenJobId(prompt_id);
        self.remember_job_op(&job_id, op);

        let history_entry = self.fetch_history_entry(&client, &job_id)?;
        let Some(entry) = history_entry else {
            return Ok(AssetGenResponse {
                job_id,
                provider_id: self.config.id.clone(),
                operation: op,
                state: AssetGenJobState::Queued,
                artifacts: Vec::new(),
                seed_used,
                warnings: Vec::new(),
            });
        };

        match self.parse_history_entry(&job_id, &entry)? {
            HistoryOutcome::Completed(artifacts) => Ok(AssetGenResponse {
                job_id,
                provider_id: self.config.id.clone(),
                operation: op,
                state: AssetGenJobState::Succeeded,
                artifacts,
                seed_used,
                warnings: Vec::new(),
            }),
            HistoryOutcome::Running => Ok(AssetGenResponse {
                job_id,
                provider_id: self.config.id.clone(),
                operation: op,
                state: AssetGenJobState::Running,
                artifacts: Vec::new(),
                seed_used,
                warnings: Vec::new(),
            }),
            HistoryOutcome::Failed(err) => Err(err),
        }
    }

    fn fetch_history_entry(
        &self,
        client: &HttpClient,
        job_id: &AssetGenJobId,
    ) -> Result<Option<BTreeMap<String, JsonValue>>, AssetGenError> {
        let encoded_id = percent_encode_query(job_id.as_ref());
        let url = join_url(&self.config.base_url, &format!("/history/{encoded_id}"));
        let resp = client.get(&url, Some(self.pid()))?;
        if resp.status_code == 404 {
            return Ok(None);
        }
        if !(200..300).contains(&resp.status_code) {
            let snippet = body_snippet(&resp.body);
            return Err(AssetGenError::backend_failure(
                Some(self.pid()),
                format!("http_{}", resp.status_code),
                format!("GET /history failed with status {}: {snippet}", resp.status_code),
                (500..=599).contains(&resp.status_code),
            ));
        }
        let json = resp.json(Some(self.pid()))?;
        let Some(root) = json.as_object() else {
            return Err(AssetGenError::backend_failure(
                Some(self.pid()),
                "invalid_history_response",
                "ComfyUI /history response must be a JSON object",
                false,
            ));
        };
        let Some(entry) = root.get(job_id.as_ref()) else {
            return Ok(None);
        };
        let Some(entry_obj) = entry.as_object() else {
            return Err(AssetGenError::backend_failure(
                Some(self.pid()),
                "invalid_history_entry",
                "ComfyUI /history entry must be a JSON object",
                false,
            ));
        };
        Ok(Some(entry_obj.clone()))
    }

    fn parse_history_entry(
        &self,
        job_id: &AssetGenJobId,
        entry: &BTreeMap<String, JsonValue>,
    ) -> Result<HistoryOutcome, AssetGenError> {
        if let Some(status_obj) = entry.get("status").and_then(JsonValue::as_object) {
            let status_str = status_obj
                .get("status_str")
                .and_then(JsonValue::as_str)
                .unwrap_or("");
            if status_str.eq_ignore_ascii_case("error") {
                let message = extract_status_error_message(status_obj);
                return Ok(HistoryOutcome::Failed(AssetGenError::backend_failure(
                    Some(self.pid()),
                    "workflow_error",
                    message,
                    false,
                )));
            }
            let completed = status_obj.get("completed").and_then(JsonValue::as_bool);
            if completed == Some(false) && !status_str.eq_ignore_ascii_case("success") {
                return Ok(HistoryOutcome::Running);
            }
        }

        let artifacts = self.fetch_outputs(job_id, entry)?;
        Ok(HistoryOutcome::Completed(artifacts))
    }

    fn fetch_outputs(
        &self,
        job_id: &AssetGenJobId,
        entry: &BTreeMap<String, JsonValue>,
    ) -> Result<Vec<AssetGenArtifact>, AssetGenError> {
        let Some(outputs) = entry.get("outputs").and_then(JsonValue::as_object) else {
            return Ok(Vec::new());
        };
        let mut artifacts = Vec::new();
        let mut total_bytes: usize = 0;
        for (node_id, node_val) in outputs {
            let Some(node_obj) = node_val.as_object() else {
                continue;
            };
            for output_key in OUTPUT_KEYS {
                let Some(items) = node_obj.get(output_key).and_then(JsonValue::as_array) else {
                    continue;
                };
                for (index, item) in items.iter().enumerate() {
                    let Some(item_obj) = item.as_object() else {
                        continue;
                    };
                    let Some(filename) = item_obj.get("filename").and_then(JsonValue::as_str)
                    else {
                        continue;
                    };
                    if filename.is_empty() {
                        continue;
                    }
                    if artifacts.len() >= MAX_ARTIFACTS_PER_RESPONSE {
                        return Err(AssetGenError::backend_failure(
                            Some(self.pid()),
                            "too_many_artifacts",
                            format!(
                                "ComfyUI job '{job_id}' returned more than {MAX_ARTIFACTS_PER_RESPONSE} artifacts"
                            ),
                            false,
                        ));
                    }
                    let remaining_bytes = MAX_TOTAL_ARTIFACT_BYTES.saturating_sub(total_bytes);
                    let subfolder = item_obj
                        .get("subfolder")
                        .and_then(JsonValue::as_str)
                        .unwrap_or("");
                    let file_type = item_obj
                        .get("type")
                        .and_then(JsonValue::as_str)
                        .unwrap_or("output");

                    let view_path = format!(
                        "/view?filename={}&subfolder={}&type={}",
                        percent_encode_query(filename),
                        percent_encode_query(subfolder),
                        percent_encode_query(file_type),
                    );
                    let view_url = join_url(&self.config.base_url, &view_path);
                    let view_client =
                        self.client_with_max_bytes(self.config.timeout_ms, remaining_bytes);
                    let resp = view_client.get(&view_url, Some(self.pid())).map_err(|err| {
                        if is_response_size_exceeded(&err) {
                            AssetGenError::backend_failure(
                                Some(self.pid()),
                                "artifact_size_limit_exceeded",
                                format!(
                                    "ComfyUI job '{job_id}' artifact '{filename}' exceeded remaining byte budget ({remaining_bytes} bytes; total limit {MAX_TOTAL_ARTIFACT_BYTES} bytes)"
                                ),
                                false,
                            )
                        } else {
                            err
                        }
                    })?;
                    if !(200..300).contains(&resp.status_code) {
                        let snippet = body_snippet(&resp.body);
                        return Err(AssetGenError::backend_failure(
                            Some(self.pid()),
                            format!("http_{}", resp.status_code),
                            format!(
                                "GET /view for '{filename}' failed with status {}: {snippet}",
                                resp.status_code
                            ),
                            (500..=599).contains(&resp.status_code),
                        ));
                    }
                    let next_total = total_bytes.checked_add(resp.body.len()).ok_or_else(|| {
                        AssetGenError::backend_failure(
                            Some(self.pid()),
                            "artifact_size_limit_exceeded",
                            format!(
                                "ComfyUI job '{job_id}' total artifact size overflowed usize"
                            ),
                            false,
                        )
                    })?;
                    if next_total > MAX_TOTAL_ARTIFACT_BYTES {
                        return Err(AssetGenError::backend_failure(
                            Some(self.pid()),
                            "artifact_size_limit_exceeded",
                            format!(
                                "ComfyUI job '{job_id}' total artifact size ({next_total} bytes) exceeds limit ({MAX_TOTAL_ARTIFACT_BYTES} bytes)"
                            ),
                            false,
                        ));
                    }
                    total_bytes = next_total;

                    let (kind, mime_type) = classify_artifact(
                        output_key,
                        filename,
                        resp.headers.get("content-type").map(String::as_str),
                    );
                    let mut metadata = BTreeMap::new();
                    metadata.insert("provider".to_owned(), self.config.id.clone());
                    metadata.insert("node_id".to_owned(), node_id.clone());
                    metadata.insert("output_key".to_owned(), output_key.to_owned());
                    if !subfolder.is_empty() {
                        metadata.insert("subfolder".to_owned(), subfolder.to_owned());
                    }
                    metadata.insert("type".to_owned(), file_type.to_owned());

                    let artifact_id = format!("{}-{}-{node_id}-{index}", self.pid(), job_id.as_ref());
                    artifacts.push(AssetGenArtifact::new(
                        artifact_id,
                        kind,
                        mime_type,
                        filename,
                        resp.body,
                        None,
                        None,
                        metadata,
                    ));
                }
            }
        }
        Ok(artifacts)
    }
}

impl AssetGenProvider for ComfyUiAdapter {
    fn info(&self) -> AssetGenProviderInfo {
        AssetGenProviderInfo {
            id: self.config.id.clone(),
            display_name: self.config.display_name.clone(),
            kind: "comfyui".to_owned(),
            endpoint: Some(self.config.base_url.clone()),
            capabilities: AssetGenCapabilities {
                generate_image: self
                    .config
                    .workflow_templates
                    .contains_key(&AssetGenOperation::GenerateImage),
                edit_image: self
                    .config
                    .workflow_templates
                    .contains_key(&AssetGenOperation::EditImage),
                image_to_3d: self
                    .config
                    .workflow_templates
                    .contains_key(&AssetGenOperation::ImageTo3d),
                remove_bg: self
                    .config
                    .workflow_templates
                    .contains_key(&AssetGenOperation::RemoveBg),
                async_jobs: true,
                cancellation: true,
                max_resolution: COMFYUI_MAX_RES,
                supported_image_formats: vec![
                    "png".to_owned(),
                    "webp".to_owned(),
                    "jpg".to_owned(),
                ],
                supported_mesh_formats: vec!["glb".to_owned(), "obj".to_owned()],
            },
        }
    }

    fn health_check(&self) -> AssetGenHealth {
        let timeout_ms = self.config.timeout_ms.clamp(1, DEFAULT_HEALTH_TIMEOUT_MS);
        let client = self.client(timeout_ms);
        let url = join_url(&self.config.base_url, "/system_stats");
        let started = Instant::now();

        match client.get(&url, Some(self.pid())) {
            Ok(resp) => {
                let latency_ms = elapsed_ms(started);
                if (200..300).contains(&resp.status_code) {
                    let parsed = resp.json(Some(self.pid())).ok();
                    let message = format_system_stats_message(parsed.as_ref());
                    AssetGenHealth {
                        provider_id: self.config.id.clone(),
                        state: AssetGenHealthState::Healthy,
                        latency_ms: Some(latency_ms),
                        message,
                        active_jobs: 0,
                    }
                } else {
                    let snippet = body_snippet(&resp.body);
                    let message = if snippet.is_empty() {
                        format!("comfyui /system_stats returned HTTP {}", resp.status_code)
                    } else {
                        format!(
                            "comfyui /system_stats returned HTTP {}: {snippet}",
                            resp.status_code
                        )
                    };
                    AssetGenHealth {
                        provider_id: self.config.id.clone(),
                        state: AssetGenHealthState::Degraded,
                        latency_ms: Some(latency_ms),
                        message,
                        active_jobs: 0,
                    }
                }
            }
            Err(err) => AssetGenHealth {
                provider_id: self.config.id.clone(),
                state: AssetGenHealthState::Offline,
                latency_ms: Some(elapsed_ms(started)),
                message: err.message,
                active_jobs: 0,
            },
        }
    }

    fn generate_image(
        &self,
        req: &GenerateImageRequest,
    ) -> Result<AssetGenResponse, AssetGenError> {
        req.validate()?;
        let mut vars = BTreeMap::new();
        vars.insert("prompt".to_owned(), json_escape_inner(&req.prompt)?);
        vars.insert(
            "negative_prompt".to_owned(),
            json_escape_inner(req.negative_prompt.as_deref().unwrap_or(""))?,
        );
        vars.insert("width".to_owned(), req.width.to_string());
        vars.insert("height".to_owned(), req.height.to_string());
        vars.insert("seed".to_owned(), req.seed.unwrap_or(0).to_string());
        vars.insert(
            "steps".to_owned(),
            req.steps.unwrap_or(DEFAULT_STEPS).to_string(),
        );
        vars.insert(
            "guidance_scale".to_owned(),
            req.guidance_scale
                .unwrap_or(DEFAULT_GUIDANCE_SCALE)
                .to_string(),
        );
        vars.insert("format".to_owned(), json_escape_inner(&req.format)?);
        insert_extra_vars(&mut vars, &req.extra)?;
        self.submit_workflow(AssetGenOperation::GenerateImage, &vars, req.seed)
    }

    fn edit_image(&self, req: &EditImageRequest) -> Result<AssetGenResponse, AssetGenError> {
        req.validate()?;
        let mut vars = BTreeMap::new();
        vars.insert("prompt".to_owned(), json_escape_inner(&req.prompt)?);
        vars.insert("negative_prompt".to_owned(), String::new());
        vars.insert("strength".to_owned(), req.strength.to_string());
        vars.insert("seed".to_owned(), req.seed.unwrap_or(0).to_string());
        vars.insert(
            "steps".to_owned(),
            req.steps.unwrap_or(DEFAULT_STEPS).to_string(),
        );
        vars.insert("format".to_owned(), json_escape_inner(&req.format)?);
        vars.insert(
            "image_base64".to_owned(),
            base64_encode(&req.source_image),
        );
        vars.insert(
            "mask_base64".to_owned(),
            req.mask_image
                .as_deref()
                .map(base64_encode)
                .unwrap_or_default(),
        );
        insert_extra_vars(&mut vars, &req.extra)?;
        self.submit_workflow(AssetGenOperation::EditImage, &vars, req.seed)
    }

    fn image_to_3d(&self, req: &ImageTo3dRequest) -> Result<AssetGenResponse, AssetGenError> {
        req.validate()?;
        let mut vars = BTreeMap::new();
        vars.insert(
            "prompt".to_owned(),
            json_escape_inner(req.prompt.as_deref().unwrap_or(""))?,
        );
        vars.insert("negative_prompt".to_owned(), String::new());
        vars.insert("seed".to_owned(), req.seed.unwrap_or(0).to_string());
        vars.insert(
            "target_polycount".to_owned(),
            req.target_polycount.unwrap_or(0).to_string(),
        );
        let mesh_format = json_escape_inner(&req.mesh_format)?;
        vars.insert("mesh_format".to_owned(), mesh_format.clone());
        vars.insert("format".to_owned(), mesh_format);
        vars.insert(
            "generate_textures".to_owned(),
            req.generate_textures.to_string(),
        );
        vars.insert(
            "image_base64".to_owned(),
            base64_encode(&req.source_image),
        );
        insert_extra_vars(&mut vars, &req.extra)?;
        self.submit_workflow(AssetGenOperation::ImageTo3d, &vars, req.seed)
    }

    fn remove_bg(&self, req: &RemoveBgRequest) -> Result<AssetGenResponse, AssetGenError> {
        req.validate()?;
        let mut vars = BTreeMap::new();
        vars.insert("alpha_matting".to_owned(), req.alpha_matting.to_string());
        vars.insert("format".to_owned(), json_escape_inner(&req.format)?);
        vars.insert(
            "image_base64".to_owned(),
            base64_encode(&req.source_image),
        );
        insert_extra_vars(&mut vars, &req.extra)?;
        self.submit_workflow(AssetGenOperation::RemoveBg, &vars, None)
    }

    fn job_status(&self, job_id: &AssetGenJobId) -> Result<AssetGenJobStatus, AssetGenError> {
        let client = self.client(self.config.timeout_ms);
        let op = self.lookup_job_op(job_id);

        if let Some(entry) = self.fetch_history_entry(&client, job_id)? {
            return match self.parse_history_entry(job_id, &entry)? {
                HistoryOutcome::Completed(artifacts) => Ok(AssetGenJobStatus::new(
                    job_id.clone(),
                    self.config.id.clone(),
                    op,
                    AssetGenJobState::Succeeded,
                    1.0,
                    "job completed",
                    artifacts,
                    None,
                )),
                HistoryOutcome::Running => Ok(AssetGenJobStatus::new(
                    job_id.clone(),
                    self.config.id.clone(),
                    op,
                    AssetGenJobState::Running,
                    0.0,
                    "job running",
                    Vec::new(),
                    None,
                )),
                HistoryOutcome::Failed(err) => Ok(AssetGenJobStatus::new(
                    job_id.clone(),
                    self.config.id.clone(),
                    op,
                    AssetGenJobState::Failed,
                    0.0,
                    err.message.clone(),
                    Vec::new(),
                    Some(err),
                )),
            };
        }

        let queue_url = join_url(&self.config.base_url, "/queue");
        let queue_json = client.get_json(&queue_url, Some(self.pid()))?;
        let Some(queue_obj) = queue_json.as_object() else {
            return Err(AssetGenError::backend_failure(
                Some(self.pid()),
                "invalid_queue_response",
                "ComfyUI /queue response must be a JSON object",
                false,
            ));
        };

        if queue_contains_job(queue_obj, "queue_running", job_id.as_ref()) {
            return Ok(AssetGenJobStatus::new(
                job_id.clone(),
                self.config.id.clone(),
                op,
                AssetGenJobState::Running,
                0.0,
                "job running",
                Vec::new(),
                None,
            ));
        }
        if queue_contains_job(queue_obj, "queue_pending", job_id.as_ref()) {
            return Ok(AssetGenJobStatus::new(
                job_id.clone(),
                self.config.id.clone(),
                op,
                AssetGenJobState::Queued,
                0.0,
                "job queued",
                Vec::new(),
                None,
            ));
        }

        Err(AssetGenError::job_not_found(Some(self.pid()), job_id))
    }

    fn cancel_job(&self, job_id: &AssetGenJobId) -> Result<AssetGenJobStatus, AssetGenError> {
        let client = self.client(self.config.timeout_ms);
        let op = self.lookup_job_op(job_id);

        let mut interrupt_body = BTreeMap::new();
        interrupt_body.insert(
            "prompt_id".to_owned(),
            JsonValue::String(job_id.as_ref().to_owned()),
        );
        let interrupt_url = join_url(&self.config.base_url, "/interrupt");
        let _interrupt_resp = client.post_json(
            &interrupt_url,
            &JsonValue::Object(interrupt_body),
            Some(self.pid()),
        )?;

        let mut delete_body = BTreeMap::new();
        delete_body.insert(
            "delete".to_owned(),
            JsonValue::Array(vec![JsonValue::String(job_id.as_ref().to_owned())]),
        );
        let queue_url = join_url(&self.config.base_url, "/queue");
        let queue_resp = client.post_json(
            &queue_url,
            &JsonValue::Object(delete_body),
            Some(self.pid()),
        )?;
        if queue_resp.status_code >= 500 {
            let snippet = body_snippet(&queue_resp.body);
            return Err(AssetGenError::backend_failure(
                Some(self.pid()),
                format!("http_{}", queue_resp.status_code),
                format!(
                    "POST /queue delete failed with status {}: {snippet}",
                    queue_resp.status_code
                ),
                true,
            ));
        }

        Ok(AssetGenJobStatus::new(
            job_id.clone(),
            self.config.id.clone(),
            op,
            AssetGenJobState::Cancelled,
            0.0,
            "job cancelled",
            Vec::new(),
            None,
        ))
    }
}

enum HistoryOutcome {
    Completed(Vec<AssetGenArtifact>),
    Running,
    Failed(AssetGenError),
}

fn is_response_size_exceeded(err: &AssetGenError) -> bool {
    err.kind == AssetGenErrorKind::Transport
        && (err.message.contains("exceeds max_response_bytes")
            || err.message.contains("body size overflowed usize"))
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn body_snippet(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let trimmed = text.trim();
    if trimmed.chars().count() > MAX_ERROR_SNIPPET_CHARS {
        let prefix: String = trimmed.chars().take(MAX_ERROR_SNIPPET_CHARS).collect();
        format!("{prefix}...")
    } else {
        trimmed.to_owned()
    }
}

fn json_escape_inner(value: &str) -> Result<String, AssetGenError> {
    let encoded = to_json_canonical(&JsonValue::String(value.to_owned())).map_err(|err| {
        AssetGenError::invalid_request(format!("failed to JSON-escape template value: {err}"))
    })?;
    Ok(encoded
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(&encoded)
        .to_owned())
}

fn insert_extra_vars(
    vars: &mut BTreeMap<String, String>,
    extra: &BTreeMap<String, String>,
) -> Result<(), AssetGenError> {
    for (k, v) in extra {
        vars.insert(format!("extra.{k}"), json_escape_inner(v)?);
    }
    Ok(())
}

fn render_template(template: &str, vars: &BTreeMap<String, String>) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after_open = &rest[start + 2..];
        if let Some(end) = after_open.find("}}") {
            let key = &after_open[..end];
            if let Some(value) = vars.get(key) {
                out.push_str(value);
                rest = &after_open[end + 2..];
            } else {
                out.push_str("{{");
                rest = after_open;
            }
        } else {
            out.push_str(&rest[start..]);
            rest = "";
        }
    }
    out.push_str(rest);
    out
}

fn extract_prompt_id(json: &JsonValue, provider_id: &str) -> Result<String, AssetGenError> {
    let Some(obj) = json.as_object() else {
        return Err(AssetGenError::backend_failure(
            Some(provider_id),
            "invalid_prompt_response",
            "ComfyUI /prompt response must be a JSON object",
            false,
        ));
    };
    if let Some(prompt_id) = obj.get("prompt_id").and_then(JsonValue::as_str)
        && !prompt_id.is_empty()
    {
        return Ok(prompt_id.to_owned());
    }
    let detail = obj
        .get("error")
        .map(|err| {
            if let Some(s) = err.as_str() {
                s.to_owned()
            } else {
                to_json_canonical(err).unwrap_or_else(|_| "unknown error".to_owned())
            }
        })
        .unwrap_or_else(|| "missing prompt_id in ComfyUI /prompt response".to_owned());
    Err(AssetGenError::backend_failure(
        Some(provider_id),
        "prompt_rejected",
        detail,
        false,
    ))
}

fn extract_status_error_message(status_obj: &BTreeMap<String, JsonValue>) -> String {
    if let Some(messages) = status_obj.get("messages").and_then(JsonValue::as_array) {
        for msg in messages {
            let Some(parts) = msg.as_array() else {
                continue;
            };
            let Some(kind) = parts.first().and_then(JsonValue::as_str) else {
                continue;
            };
            if kind == "execution_error"
                && let Some(payload) = parts.get(1).and_then(JsonValue::as_object)
            {
                if let Some(exc) = payload.get("exception_message").and_then(JsonValue::as_str)
                    && !exc.trim().is_empty()
                {
                    return exc.trim().to_owned();
                }
                if let Some(text) = payload.get("message").and_then(JsonValue::as_str)
                    && !text.trim().is_empty()
                {
                    return text.trim().to_owned();
                }
            }
        }
    }
    "ComfyUI workflow execution failed".to_owned()
}

fn queue_contains_job(
    queue_obj: &BTreeMap<String, JsonValue>,
    key: &str,
    job_id: &str,
) -> bool {
    let Some(entries) = queue_obj.get(key).and_then(JsonValue::as_array) else {
        return false;
    };
    entries.iter().any(|entry| match entry {
        JsonValue::Array(items) => items.get(1).and_then(JsonValue::as_str) == Some(job_id),
        JsonValue::String(id) => id == job_id,
        _ => false,
    })
}

fn format_system_stats_message(json: Option<&JsonValue>) -> String {
    let Some(system) = json
        .and_then(JsonValue::as_object)
        .and_then(|obj| obj.get("system"))
        .and_then(JsonValue::as_object)
    else {
        return "comfyui is ready".to_owned();
    };
    let version = system.get("comfyui_version").and_then(JsonValue::as_str);
    let os = system.get("os").and_then(JsonValue::as_str);
    match (version, os) {
        (Some(v), Some(o)) => format!("comfyui {v} ({o})"),
        (Some(v), None) => format!("comfyui {v}"),
        (None, Some(o)) => format!("comfyui ready ({o})"),
        (None, None) => "comfyui is ready".to_owned(),
    }
}

fn classify_artifact(
    output_key: &str,
    filename: &str,
    content_type_header: Option<&str>,
) -> (AssetGenArtifactKind, String) {
    let ext = filename
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase());
    let header_mime = content_type_header
        .and_then(|raw| raw.split(';').next())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    match ext.as_deref() {
        Some("glb") => (AssetGenArtifactKind::MeshGlb, "model/gltf-binary".to_owned()),
        Some("obj") => (AssetGenArtifactKind::MeshObj, "text/plain".to_owned()),
        Some("png") => (AssetGenArtifactKind::ImagePng, "image/png".to_owned()),
        Some("webp") => (AssetGenArtifactKind::ImagePng, "image/webp".to_owned()),
        Some("jpg" | "jpeg") => (AssetGenArtifactKind::ImagePng, "image/jpeg".to_owned()),
        Some("gif") => (AssetGenArtifactKind::ImagePng, "image/gif".to_owned()),
        Some("json") => (
            AssetGenArtifactKind::MetadataJson,
            "application/json".to_owned(),
        ),
        _ => {
            if output_key == "meshes" {
                (
                    AssetGenArtifactKind::MeshGlb,
                    header_mime.unwrap_or("model/gltf-binary").to_owned(),
                )
            } else if let Some(mime) = header_mime
                && mime.starts_with("model/gltf")
            {
                (AssetGenArtifactKind::MeshGlb, mime.to_owned())
            } else if output_key == "files" {
                (
                    AssetGenArtifactKind::MetadataJson,
                    header_mime.unwrap_or("application/octet-stream").to_owned(),
                )
            } else {
                (
                    AssetGenArtifactKind::ImagePng,
                    header_mime.unwrap_or("image/png").to_owned(),
                )
            }
        }
    }
}
