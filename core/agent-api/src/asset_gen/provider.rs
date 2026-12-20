//! Asset-generation provider trait, offline fallback, and deterministic mock provider.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use super::types::{
    AssetGenArtifact, AssetGenArtifactKind, AssetGenCapabilities, AssetGenError, AssetGenHealth,
    AssetGenHealthState, AssetGenJobId, AssetGenJobState, AssetGenJobStatus, AssetGenOperation,
    AssetGenProviderInfo, AssetGenResponse, EditImageRequest, GenerateImageRequest,
    ImageTo3dRequest, RemoveBgRequest, sha256_hex,
};

/// Canonical provider ID for [`OfflineFallbackProvider`].
pub const OFFLINE_PROVIDER_ID: &str = "offline";

const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
const GLB_MAGIC: [u8; 4] = *b"glTF";
const GLB_VERSION: u32 = 2;
const GLB_CHUNK_JSON: u32 = 0x4E4F_534A;
const ZLIB_HEADER_CMF: u8 = 0x78;
const ZLIB_HEADER_FLG: u8 = 0x01;
const ADLER32_MOD: u32 = 65_521;
const DEFAULT_PREVIEW_DIM: u32 = 4;
const MAX_PREVIEW_DIM: u32 = 8;

/// Trait implemented by asset-generation backends (mock, offline fallback, or external adapters).
pub trait AssetGenProvider: Send + Sync {
    /// Returns static metadata and capability flags for this provider.
    fn info(&self) -> AssetGenProviderInfo;

    /// Returns the capability flags reported by [`Self::info`].
    fn capabilities(&self) -> AssetGenCapabilities {
        self.info().capabilities
    }

    /// Probes current provider health and active job count.
    fn health_check(&self) -> AssetGenHealth;

    /// Generates an image from a text prompt.
    fn generate_image(
        &self,
        req: &GenerateImageRequest,
    ) -> Result<AssetGenResponse, AssetGenError>;

    /// Edits an existing image according to a prompt and optional mask.
    fn edit_image(&self, req: &EditImageRequest) -> Result<AssetGenResponse, AssetGenError>;

    /// Reconstructs a 3D mesh asset from a source image.
    fn image_to_3d(&self, req: &ImageTo3dRequest) -> Result<AssetGenResponse, AssetGenError>;

    /// Removes the background from a source image.
    fn remove_bg(&self, req: &RemoveBgRequest) -> Result<AssetGenResponse, AssetGenError>;

    /// Queries the status of a previously submitted job.
    fn job_status(&self, job_id: &AssetGenJobId) -> Result<AssetGenJobStatus, AssetGenError>;

    /// Requests cancellation of a previously submitted job.
    fn cancel_job(&self, job_id: &AssetGenJobId) -> Result<AssetGenJobStatus, AssetGenError>;
}

/// Safe fallback provider used when no external asset-generation backend is configured or reachable.
#[derive(Debug, Default, Clone)]
pub struct OfflineFallbackProvider;

impl OfflineFallbackProvider {
    /// Creates a new offline fallback provider.
    #[must_use]
    pub fn new() -> Self {
        Self
    }

    fn offline_error(op: AssetGenOperation) -> AssetGenError {
        AssetGenError::offline(
            Some(OFFLINE_PROVIDER_ID),
            format!(
                "cannot run {}: no external asset-generation backend is configured or reachable; \
                 register a healthy AssetGenProvider and call set_active(id) to enable generation",
                op.as_str()
            ),
        )
    }
}

impl AssetGenProvider for OfflineFallbackProvider {
    fn info(&self) -> AssetGenProviderInfo {
        AssetGenProviderInfo {
            id: OFFLINE_PROVIDER_ID.to_string(),
            display_name: "Offline Fallback".to_string(),
            kind: "offline".to_string(),
            endpoint: None,
            capabilities: AssetGenCapabilities::default(),
        }
    }

    fn health_check(&self) -> AssetGenHealth {
        AssetGenHealth {
            provider_id: OFFLINE_PROVIDER_ID.to_string(),
            state: AssetGenHealthState::Offline,
            latency_ms: Some(0),
            message: "no external asset-generation backend is configured or reachable".to_string(),
            active_jobs: 0,
        }
    }

    fn generate_image(
        &self,
        req: &GenerateImageRequest,
    ) -> Result<AssetGenResponse, AssetGenError> {
        req.validate()?;
        Err(Self::offline_error(AssetGenOperation::GenerateImage))
    }

    fn edit_image(&self, req: &EditImageRequest) -> Result<AssetGenResponse, AssetGenError> {
        req.validate()?;
        Err(Self::offline_error(AssetGenOperation::EditImage))
    }

    fn image_to_3d(&self, req: &ImageTo3dRequest) -> Result<AssetGenResponse, AssetGenError> {
        req.validate()?;
        Err(Self::offline_error(AssetGenOperation::ImageTo3d))
    }

    fn remove_bg(&self, req: &RemoveBgRequest) -> Result<AssetGenResponse, AssetGenError> {
        req.validate()?;
        Err(Self::offline_error(AssetGenOperation::RemoveBg))
    }

    fn job_status(&self, job_id: &AssetGenJobId) -> Result<AssetGenJobStatus, AssetGenError> {
        Err(AssetGenError::job_not_found(
            Some(OFFLINE_PROVIDER_ID),
            job_id,
        ))
    }

    fn cancel_job(&self, job_id: &AssetGenJobId) -> Result<AssetGenJobStatus, AssetGenError> {
        Err(AssetGenError::job_not_found(
            Some(OFFLINE_PROVIDER_ID),
            job_id,
        ))
    }
}

/// Configuration for [`DeterministicMockProvider`].
#[derive(Debug, Clone)]
pub struct MockProviderConfig {
    /// Identifier reported by the mock provider.
    pub provider_id: String,
    /// Human-readable display name.
    pub display_name: String,
    /// Seed used when a request does not specify one.
    pub default_seed: u64,
    /// When true, health reports offline and generation calls fail with an offline error.
    pub offline: bool,
    /// When true, generation calls return `Queued` and advance across [`Self::async_steps`].
    pub async_staged: bool,
    /// Number of steps required to complete a staged async job (`0` is treated as `1`).
    pub async_steps: u32,
    /// Optional per-operation error injections.
    pub fail_operations: BTreeMap<AssetGenOperation, AssetGenError>,
    /// Maximum supported output resolution.
    pub max_resolution: [u32; 2],
    /// Supported image output formats.
    pub supported_image_formats: Vec<String>,
    /// Supported mesh output formats.
    pub supported_mesh_formats: Vec<String>,
}

impl Default for MockProviderConfig {
    fn default() -> Self {
        Self {
            provider_id: "mock".to_string(),
            display_name: "Deterministic Mock Provider".to_string(),
            default_seed: 42,
            offline: false,
            async_staged: false,
            async_steps: 3,
            fail_operations: BTreeMap::new(),
            max_resolution: [2048, 2048],
            supported_image_formats: vec!["png".to_string(), "rgba".to_string()],
            supported_mesh_formats: vec!["glb".to_string(), "obj".to_string()],
        }
    }
}

struct MockJob {
    job_id: AssetGenJobId,
    provider_id: String,
    operation: AssetGenOperation,
    state: AssetGenJobState,
    progress: f32,
    step: u32,
    total_steps: u32,
    message: String,
    completed_artifacts: Vec<AssetGenArtifact>,
    error: Option<AssetGenError>,
}

impl MockJob {
    fn advance(&mut self) {
        if self.state.is_terminal() {
            return;
        }
        self.step = self.step.saturating_add(1);
        if self.step >= self.total_steps {
            self.step = self.total_steps;
            self.state = AssetGenJobState::Succeeded;
            self.progress = 1.0;
            self.message = "job completed".to_string();
        } else {
            self.state = AssetGenJobState::Running;
            self.progress = (self.step as f32) / (self.total_steps as f32);
            self.message = format!("step {}/{}", self.step, self.total_steps);
        }
    }

    fn to_status(&self) -> AssetGenJobStatus {
        let artifacts = if self.state == AssetGenJobState::Succeeded {
            self.completed_artifacts.clone()
        } else {
            Vec::new()
        };
        AssetGenJobStatus::new(
            self.job_id.clone(),
            self.provider_id.clone(),
            self.operation,
            self.state,
            self.progress,
            self.message.clone(),
            artifacts,
            self.error.clone(),
        )
    }
}

struct MockState {
    config: MockProviderConfig,
    next_seq: u64,
    jobs: BTreeMap<AssetGenJobId, MockJob>,
}

/// Thread-safe deterministic mock provider that produces valid-header synthetic artifacts.
pub struct DeterministicMockProvider {
    state: Mutex<MockState>,
}

impl Default for DeterministicMockProvider {
    fn default() -> Self {
        Self::new(MockProviderConfig::default())
    }
}

impl DeterministicMockProvider {
    /// Creates a new mock provider using `config`.
    #[must_use]
    pub fn new(config: MockProviderConfig) -> Self {
        Self {
            state: Mutex::new(MockState {
                config,
                next_seq: 1,
                jobs: BTreeMap::new(),
            }),
        }
    }

    /// Toggles whether this provider reports offline and rejects new generation requests.
    pub fn set_offline(&self, offline: bool) {
        self.lock_state().config.offline = offline;
    }

    /// Configures or clears an injected error for `op`.
    pub fn set_operation_failure(&self, op: AssetGenOperation, err: Option<AssetGenError>) {
        let mut state = self.lock_state();
        match err {
            Some(error) => {
                state.config.fail_operations.insert(op, error);
            }
            None => {
                state.config.fail_operations.remove(&op);
            }
        }
    }

    /// Advances a non-terminal job by one step; terminal jobs are returned unchanged.
    pub fn advance_job(&self, job_id: &AssetGenJobId) -> Result<AssetGenJobStatus, AssetGenError> {
        let mut state = self.lock_state();
        let provider_id = state.config.provider_id.clone();
        let job = state
            .jobs
            .get_mut(job_id)
            .ok_or_else(|| AssetGenError::job_not_found(Some(provider_id), job_id))?;
        job.advance();
        Ok(job.to_status())
    }

    /// Returns the number of tracked jobs that are not yet in a terminal state.
    #[must_use]
    pub fn active_job_count(&self) -> usize {
        self.lock_state()
            .jobs
            .values()
            .filter(|job| !job.state.is_terminal())
            .count()
    }

    fn lock_state(&self) -> MutexGuard<'_, MockState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn check_ready(state: &MockState, op: AssetGenOperation) -> Result<(), AssetGenError> {
        if state.config.offline {
            return Err(AssetGenError::offline(
                Some(state.config.provider_id.as_str()),
                format!(
                    "mock provider '{}' is offline and cannot execute {}",
                    state.config.provider_id,
                    op.as_str()
                ),
            ));
        }
        if let Some(err) = state.config.fail_operations.get(&op) {
            return Err(err.clone());
        }
        Ok(())
    }

    fn submit_artifact(
        state: &mut MockState,
        op: AssetGenOperation,
        seed_used: u64,
        artifact: AssetGenArtifact,
    ) -> AssetGenResponse {
        let provider_id = state.config.provider_id.clone();
        let seq = state.next_seq;
        state.next_seq = state.next_seq.saturating_add(1);
        let job_id = AssetGenJobId(format!("{provider_id}-{}-{seq:08}", op.as_str()));
        let total_steps = state.config.async_steps.max(1);

        let (job_state, progress, step, message, response_artifacts) = if state.config.async_staged
        {
            (
                AssetGenJobState::Queued,
                0.0,
                0,
                "job queued".to_string(),
                Vec::new(),
            )
        } else {
            (
                AssetGenJobState::Succeeded,
                1.0,
                total_steps,
                "job completed".to_string(),
                vec![artifact.clone()],
            )
        };

        state.jobs.insert(
            job_id.clone(),
            MockJob {
                job_id: job_id.clone(),
                provider_id: provider_id.clone(),
                operation: op,
                state: job_state,
                progress,
                step,
                total_steps,
                message,
                completed_artifacts: vec![artifact],
                error: None,
            },
        );

        AssetGenResponse {
            job_id,
            provider_id,
            operation: op,
            state: job_state,
            artifacts: response_artifacts,
            seed_used: Some(seed_used),
            warnings: Vec::new(),
        }
    }
}

impl AssetGenProvider for DeterministicMockProvider {
    fn info(&self) -> AssetGenProviderInfo {
        let state = self.lock_state();
        let cfg = &state.config;
        AssetGenProviderInfo {
            id: cfg.provider_id.clone(),
            display_name: cfg.display_name.clone(),
            kind: "mock".to_string(),
            endpoint: Some(format!("mock://{}", cfg.provider_id)),
            capabilities: AssetGenCapabilities {
                generate_image: true,
                edit_image: true,
                image_to_3d: true,
                remove_bg: true,
                async_jobs: cfg.async_staged,
                cancellation: true,
                max_resolution: cfg.max_resolution,
                supported_image_formats: cfg.supported_image_formats.clone(),
                supported_mesh_formats: cfg.supported_mesh_formats.clone(),
            },
        }
    }

    fn health_check(&self) -> AssetGenHealth {
        let state = self.lock_state();
        let active_jobs = state
            .jobs
            .values()
            .filter(|job| !job.state.is_terminal())
            .count();
        let (health_state, message) = if state.config.offline {
            (
                AssetGenHealthState::Offline,
                format!(
                    "mock provider '{}' is configured offline",
                    state.config.provider_id
                ),
            )
        } else {
            (
                AssetGenHealthState::Healthy,
                format!(
                    "mock provider '{}' is ready (async_staged={})",
                    state.config.provider_id, state.config.async_staged
                ),
            )
        };
        AssetGenHealth {
            provider_id: state.config.provider_id.clone(),
            state: health_state,
            latency_ms: Some(1),
            message,
            active_jobs,
        }
    }

    fn generate_image(
        &self,
        req: &GenerateImageRequest,
    ) -> Result<AssetGenResponse, AssetGenError> {
        req.validate()?;
        let op = AssetGenOperation::GenerateImage;
        let mut state = self.lock_state();
        Self::check_ready(&state, op)?;
        let seed_used = req.seed.unwrap_or(state.config.default_seed);
        let provider_id = state.config.provider_id.clone();

        let mut canonical = CanonicalInput::new(op, &provider_id, seed_used);
        canonical.push_str(&req.prompt);
        canonical.push_opt_str(req.negative_prompt.as_deref());
        canonical.push_u32(req.width);
        canonical.push_u32(req.height);
        canonical.push_opt_u32(req.steps);
        canonical.push_opt_f32(req.guidance_scale);
        canonical.push_str(&req.format);
        canonical.push_map(&req.extra);
        let digest = canonical.finish_hex();

        let preview_w = req.width.clamp(1, MAX_PREVIEW_DIM);
        let preview_h = req.height.clamp(1, MAX_PREVIEW_DIM);
        let mut metadata = base_metadata(&provider_id, op, &digest, seed_used);
        metadata.insert("requested_width".to_string(), req.width.to_string());
        metadata.insert("requested_height".to_string(), req.height.to_string());
        metadata.insert("format".to_string(), req.format.clone());

        let artifact = build_image_artifact(
            &provider_id,
            op,
            &digest,
            &req.format,
            preview_w,
            preview_h,
            false,
            metadata,
        );
        Ok(Self::submit_artifact(&mut state, op, seed_used, artifact))
    }

    fn edit_image(&self, req: &EditImageRequest) -> Result<AssetGenResponse, AssetGenError> {
        req.validate()?;
        let op = AssetGenOperation::EditImage;
        let mut state = self.lock_state();
        Self::check_ready(&state, op)?;
        let seed_used = req.seed.unwrap_or(state.config.default_seed);
        let provider_id = state.config.provider_id.clone();

        let mut canonical = CanonicalInput::new(op, &provider_id, seed_used);
        canonical.push_bytes(&req.source_image);
        canonical.push_opt_bytes(req.mask_image.as_deref());
        canonical.push_str(&req.prompt);
        canonical.push_f32(req.strength);
        canonical.push_opt_u32(req.steps);
        canonical.push_str(&req.format);
        canonical.push_map(&req.extra);
        let digest = canonical.finish_hex();

        let mut metadata = base_metadata(&provider_id, op, &digest, seed_used);
        metadata.insert("strength".to_string(), req.strength.to_string());
        metadata.insert("has_mask".to_string(), req.mask_image.is_some().to_string());
        metadata.insert("format".to_string(), req.format.clone());

        let artifact = build_image_artifact(
            &provider_id,
            op,
            &digest,
            &req.format,
            DEFAULT_PREVIEW_DIM,
            DEFAULT_PREVIEW_DIM,
            false,
            metadata,
        );
        Ok(Self::submit_artifact(&mut state, op, seed_used, artifact))
    }

    fn image_to_3d(&self, req: &ImageTo3dRequest) -> Result<AssetGenResponse, AssetGenError> {
        req.validate()?;
        let op = AssetGenOperation::ImageTo3d;
        let mut state = self.lock_state();
        Self::check_ready(&state, op)?;
        let seed_used = req.seed.unwrap_or(state.config.default_seed);
        let provider_id = state.config.provider_id.clone();

        let mut canonical = CanonicalInput::new(op, &provider_id, seed_used);
        canonical.push_bytes(&req.source_image);
        canonical.push_opt_str(req.prompt.as_deref());
        canonical.push_opt_u32(req.target_polycount);
        canonical.push_str(&req.mesh_format);
        canonical.push_bool(req.generate_textures);
        canonical.push_map(&req.extra);
        let digest = canonical.finish_hex();

        let mut metadata = base_metadata(&provider_id, op, &digest, seed_used);
        metadata.insert("mesh_format".to_string(), req.mesh_format.clone());
        metadata.insert(
            "generate_textures".to_string(),
            req.generate_textures.to_string(),
        );
        if let Some(polycount) = req.target_polycount {
            metadata.insert("target_polycount".to_string(), polycount.to_string());
        }

        let artifact = build_mesh_artifact(
            &provider_id,
            op,
            &digest,
            seed_used,
            &req.mesh_format,
            metadata,
        );
        Ok(Self::submit_artifact(&mut state, op, seed_used, artifact))
    }

    fn remove_bg(&self, req: &RemoveBgRequest) -> Result<AssetGenResponse, AssetGenError> {
        req.validate()?;
        let op = AssetGenOperation::RemoveBg;
        let mut state = self.lock_state();
        Self::check_ready(&state, op)?;
        let seed_used = state.config.default_seed;
        let provider_id = state.config.provider_id.clone();

        let mut canonical = CanonicalInput::new(op, &provider_id, seed_used);
        canonical.push_bytes(&req.source_image);
        canonical.push_bool(req.alpha_matting);
        canonical.push_str(&req.format);
        canonical.push_map(&req.extra);
        let digest = canonical.finish_hex();

        let mut metadata = base_metadata(&provider_id, op, &digest, seed_used);
        metadata.insert("alpha_matting".to_string(), req.alpha_matting.to_string());
        metadata.insert("format".to_string(), req.format.clone());

        let artifact = build_image_artifact(
            &provider_id,
            op,
            &digest,
            &req.format,
            DEFAULT_PREVIEW_DIM,
            DEFAULT_PREVIEW_DIM,
            true,
            metadata,
        );
        Ok(Self::submit_artifact(&mut state, op, seed_used, artifact))
    }

    fn job_status(&self, job_id: &AssetGenJobId) -> Result<AssetGenJobStatus, AssetGenError> {
        let mut state = self.lock_state();
        let async_staged = state.config.async_staged;
        let provider_id = state.config.provider_id.clone();
        let job = state
            .jobs
            .get_mut(job_id)
            .ok_or_else(|| AssetGenError::job_not_found(Some(provider_id), job_id))?;
        if async_staged && !job.state.is_terminal() {
            job.advance();
        }
        Ok(job.to_status())
    }

    fn cancel_job(&self, job_id: &AssetGenJobId) -> Result<AssetGenJobStatus, AssetGenError> {
        let mut state = self.lock_state();
        let provider_id = state.config.provider_id.clone();
        let job = state
            .jobs
            .get_mut(job_id)
            .ok_or_else(|| AssetGenError::job_not_found(Some(provider_id), job_id))?;
        if !job.state.is_terminal() {
            job.state = AssetGenJobState::Cancelled;
            job.message = "job cancelled".to_string();
            job.completed_artifacts.clear();
        }
        Ok(job.to_status())
    }
}

struct CanonicalInput {
    buf: Vec<u8>,
}

impl CanonicalInput {
    fn new(op: AssetGenOperation, provider_id: &str, seed_used: u64) -> Self {
        let mut this = Self { buf: Vec::new() };
        this.push_str(op.as_str());
        this.push_str(provider_id);
        this.push_u64(seed_used);
        this
    }

    fn push_str(&mut self, value: &str) {
        self.push_bytes(value.as_bytes());
    }

    fn push_opt_str(&mut self, value: Option<&str>) {
        match value {
            Some(s) => {
                self.buf.push(1);
                self.push_str(s);
            }
            None => self.buf.push(0),
        }
    }

    fn push_bytes(&mut self, bytes: &[u8]) {
        self.push_u64(bytes.len() as u64);
        self.buf.extend_from_slice(bytes);
    }

    fn push_opt_bytes(&mut self, bytes: Option<&[u8]>) {
        match bytes {
            Some(b) => {
                self.buf.push(1);
                self.push_bytes(b);
            }
            None => self.buf.push(0),
        }
    }

    fn push_bool(&mut self, value: bool) {
        self.buf.push(u8::from(value));
    }

    fn push_u32(&mut self, value: u32) {
        self.buf.extend_from_slice(&value.to_le_bytes());
    }

    fn push_opt_u32(&mut self, value: Option<u32>) {
        match value {
            Some(v) => {
                self.buf.push(1);
                self.push_u32(v);
            }
            None => self.buf.push(0),
        }
    }

    fn push_u64(&mut self, value: u64) {
        self.buf.extend_from_slice(&value.to_le_bytes());
    }

    fn push_f32(&mut self, value: f32) {
        let normalized = if value == 0.0 { 0.0 } else { value };
        self.buf.extend_from_slice(&normalized.to_le_bytes());
    }

    fn push_opt_f32(&mut self, value: Option<f32>) {
        match value {
            Some(v) => {
                self.buf.push(1);
                self.push_f32(v);
            }
            None => self.buf.push(0),
        }
    }

    fn push_map(&mut self, map: &BTreeMap<String, String>) {
        self.push_u64(map.len() as u64);
        for (k, v) in map {
            self.push_str(k);
            self.push_str(v);
        }
    }

    fn finish_hex(&self) -> String {
        sha256_hex(&self.buf)
    }
}

fn base_metadata(
    provider_id: &str,
    op: AssetGenOperation,
    digest: &str,
    seed_used: u64,
) -> BTreeMap<String, String> {
    let mut metadata = BTreeMap::new();
    metadata.insert("provider".to_string(), provider_id.to_string());
    metadata.insert("operation".to_string(), op.as_str().to_string());
    metadata.insert("digest".to_string(), digest.to_string());
    metadata.insert("seed_used".to_string(), seed_used.to_string());
    metadata
}

fn seed_from_digest(digest: &str) -> u64 {
    let prefix = digest.get(..16).unwrap_or(digest);
    u64::from_str_radix(prefix, 16).unwrap_or(0)
}

fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

#[allow(clippy::too_many_arguments)]
fn build_image_artifact(
    provider_id: &str,
    op: AssetGenOperation,
    digest: &str,
    format: &str,
    width: u32,
    height: u32,
    transparent_border: bool,
    mut metadata: BTreeMap<String, String>,
) -> AssetGenArtifact {
    let short_digest = digest.get(..12).unwrap_or(digest);
    let artifact_id = format!("{provider_id}-{}-{short_digest}", op.as_str());
    metadata.insert("preview_width".to_string(), width.to_string());
    metadata.insert("preview_height".to_string(), height.to_string());

    let rgba = encode_rgba_pixels(digest, width, height, transparent_border);
    let (kind, mime_type, ext, bytes) = if format.trim().eq_ignore_ascii_case("rgba") {
        (
            AssetGenArtifactKind::ImageRgba,
            "application/octet-stream",
            "rgba",
            rgba,
        )
    } else {
        (
            AssetGenArtifactKind::ImagePng,
            "image/png",
            "png",
            encode_png_rgba(width, height, &rgba),
        )
    };
    let filename = format!("{}-{short_digest}.{ext}", op.as_str());
    AssetGenArtifact::new(
        artifact_id,
        kind,
        mime_type,
        filename,
        bytes,
        Some(width),
        Some(height),
        metadata,
    )
}

fn build_mesh_artifact(
    provider_id: &str,
    op: AssetGenOperation,
    digest: &str,
    seed_used: u64,
    mesh_format: &str,
    metadata: BTreeMap<String, String>,
) -> AssetGenArtifact {
    let short_digest = digest.get(..12).unwrap_or(digest);
    let artifact_id = format!("{provider_id}-{}-{short_digest}", op.as_str());

    let (kind, mime_type, ext, bytes) = if mesh_format.trim().eq_ignore_ascii_case("obj") {
        (
            AssetGenArtifactKind::MeshObj,
            "text/plain",
            "obj",
            encode_obj_triangle(digest, seed_used),
        )
    } else {
        (
            AssetGenArtifactKind::MeshGlb,
            "model/gltf-binary",
            "glb",
            encode_minimal_glb(digest, seed_used),
        )
    };
    let filename = format!("{}-{short_digest}.{ext}", op.as_str());
    AssetGenArtifact::new(
        artifact_id,
        kind,
        mime_type,
        filename,
        bytes,
        None,
        None,
        metadata,
    )
}

fn encode_rgba_pixels(digest: &str, width: u32, height: u32, transparent_border: bool) -> Vec<u8> {
    let mut prng = seed_from_digest(digest);
    let pixel_count = (width as usize).saturating_mul(height as usize);
    let mut out = Vec::with_capacity(pixel_count.saturating_mul(4));
    for y in 0..height {
        for x in 0..width {
            let value = splitmix64(&mut prng);
            let r = (value & 0xFF) as u8;
            let g = ((value >> 8) & 0xFF) as u8;
            let b = ((value >> 16) & 0xFF) as u8;
            let is_border = x == 0 || y == 0 || x + 1 == width || y + 1 == height;
            let a = if transparent_border && is_border {
                0
            } else {
                255
            };
            out.extend_from_slice(&[r, g, b, a]);
        }
    }
    out
}

fn encode_png_rgba(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    let row_bytes = (width as usize).saturating_mul(4);
    let mut scanlines = Vec::with_capacity((row_bytes + 1).saturating_mul(height as usize));
    for row in 0..height as usize {
        scanlines.push(0); // Filter type 0 (None)
        let start = row * row_bytes;
        let end = start + row_bytes;
        if let Some(slice) = rgba.get(start..end) {
            scanlines.extend_from_slice(slice);
        }
    }

    let mut zlib = Vec::with_capacity(scanlines.len() + 16);
    zlib.push(ZLIB_HEADER_CMF);
    zlib.push(ZLIB_HEADER_FLG);
    for (idx, chunk) in scanlines.chunks(65_535).enumerate() {
        let is_last = (idx + 1) * 65_535 >= scanlines.len();
        zlib.push(u8::from(is_last));
        let len = u16::try_from(chunk.len()).unwrap_or(u16::MAX);
        zlib.extend_from_slice(&len.to_le_bytes());
        zlib.extend_from_slice(&(!len).to_le_bytes());
        zlib.extend_from_slice(chunk);
    }
    zlib.extend_from_slice(&adler32(&scanlines).to_be_bytes());

    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.push(8); // Bit depth
    ihdr.push(6); // Color type: RGBA
    ihdr.push(0); // Compression method
    ihdr.push(0); // Filter method
    ihdr.push(0); // Interlace method

    let mut out = Vec::with_capacity(PNG_SIGNATURE.len() + 12 + ihdr.len() + 12 + zlib.len() + 12);
    out.extend_from_slice(&PNG_SIGNATURE);
    write_png_chunk(&mut out, *b"IHDR", &ihdr);
    write_png_chunk(&mut out, *b"IDAT", &zlib);
    write_png_chunk(&mut out, *b"IEND", &[]);
    out
}

fn write_png_chunk(out: &mut Vec<u8>, chunk_type: [u8; 4], data: &[u8]) {
    let len = u32::try_from(data.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(&chunk_type);
    out.extend_from_slice(data);
    out.extend_from_slice(&crc32(&chunk_type, data).to_be_bytes());
}

fn crc32(chunk_type: &[u8; 4], data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in chunk_type.iter().chain(data.iter()) {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    let mut s1 = 1u32;
    let mut s2 = 0u32;
    for &byte in data {
        s1 = (s1 + u32::from(byte)) % ADLER32_MOD;
        s2 = (s2 + s1) % ADLER32_MOD;
    }
    (s2 << 16) | s1
}

fn encode_obj_triangle(digest: &str, seed_used: u64) -> Vec<u8> {
    let mut prng = seed_from_digest(digest);
    let ox = ((splitmix64(&mut prng) % 100) as f32) * 0.001;
    let oy = ((splitmix64(&mut prng) % 100) as f32) * 0.001;
    let oz = ((splitmix64(&mut prng) % 100) as f32) * 0.001;
    let obj = format!(
        "# forge-mock digest={digest} seed={seed_used}\n\
         v {ox:.3} {oy:.3} {oz:.3}\n\
         v {:.3} {oy:.3} {oz:.3}\n\
         v {ox:.3} {:.3} {oz:.3}\n\
         f 1 2 3\n",
        1.0 + ox,
        1.0 + oy
    );
    obj.into_bytes()
}

fn encode_minimal_glb(digest: &str, seed_used: u64) -> Vec<u8> {
    let mut json = format!(
        r#"{{"asset":{{"version":"2.0","generator":"forge-mock"}},"extras":{{"seed":{seed_used},"digest":"{digest}"}}}}"#
    )
    .into_bytes();
    while !json.len().is_multiple_of(4) {
        json.push(b' ');
    }

    let json_len = u32::try_from(json.len()).unwrap_or(u32::MAX);
    let total_len = 12u32.saturating_add(8).saturating_add(json_len);
    let mut out = Vec::with_capacity(total_len as usize);
    out.extend_from_slice(&GLB_MAGIC);
    out.extend_from_slice(&GLB_VERSION.to_le_bytes());
    out.extend_from_slice(&total_len.to_le_bytes());
    out.extend_from_slice(&json_len.to_le_bytes());
    out.extend_from_slice(&GLB_CHUNK_JSON.to_le_bytes());
    out.extend_from_slice(&json);
    out
}
