//! Stateful studio controller, tabs, draft forms, and job queue for asset generation.

use std::fmt;
use std::path::{Path, PathBuf};

use agent_api::asset_gen::{
    AssetGenArtifact, AssetGenError, AssetGenErrorKind, AssetGenHealth, AssetGenHealthState,
    AssetGenJobId, AssetGenJobState, AssetGenJobStatus, AssetGenOperation, AssetGenProvider,
    AssetGenRegistry, AssetGenResponse, EditImageRequest, FallbackPolicy, GenerateImageRequest,
    ImageTo3dRequest, OFFLINE_PROVIDER_ID, RemoveBgRequest,
};

use crate::asset_gen::import::{
    ArtifactImporter, AssetImportRecord, SavedArtifactRef, StudioImportTarget,
};

const DEFAULT_IMAGE_WIDTH: u32 = 512;
const DEFAULT_IMAGE_HEIGHT: u32 = 512;
const DEFAULT_STEPS: u32 = 20;
const DEFAULT_GUIDANCE_SCALE: f32 = 7.5;
const DEFAULT_EDIT_STRENGTH: f32 = 0.75;
const DEFAULT_TARGET_POLYCOUNT: u32 = 5_000;
const DEFAULT_IMAGE_FORMAT: &str = "png";
const DEFAULT_MESH_FORMAT: &str = "glb";
const MAX_LABEL_CHARS: usize = 64;

/// Active operation tab in the Studio asset-generation panel.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AssetGenPanelTab {
    #[default]
    GenerateImage,
    EditImage,
    ImageTo3d,
    RemoveBg,
}

impl AssetGenPanelTab {
    pub const ALL: [Self; 4] = [
        Self::GenerateImage,
        Self::EditImage,
        Self::ImageTo3d,
        Self::RemoveBg,
    ];

    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::GenerateImage => "generate_image",
            Self::EditImage => "edit_image",
            Self::ImageTo3d => "image_to_3d",
            Self::RemoveBg => "remove_bg",
        }
    }

    pub const fn label(&self) -> &'static str {
        match self {
            Self::GenerateImage => "Generate Image",
            Self::EditImage => "Edit Image",
            Self::ImageTo3d => "Image to 3D",
            Self::RemoveBg => "Remove Background",
        }
    }

    pub const fn operation(&self) -> AssetGenOperation {
        match self {
            Self::GenerateImage => AssetGenOperation::GenerateImage,
            Self::EditImage => AssetGenOperation::EditImage,
            Self::ImageTo3d => AssetGenOperation::ImageTo3d,
            Self::RemoveBg => AssetGenOperation::RemoveBg,
        }
    }
}

impl fmt::Display for AssetGenPanelTab {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// Editable form state backing the four asset-generation panel tabs.
#[derive(Debug, Clone)]
pub struct AssetGenDraftForm {
    pub prompt: String,
    pub negative_prompt: String,
    pub width: u32,
    pub height: u32,
    pub seed: Option<u64>,
    pub steps: Option<u32>,
    pub guidance_scale: Option<f32>,
    pub edit_strength: f32,
    pub target_polycount: Option<u32>,
    pub mesh_format: String,
    pub generate_textures: bool,
    pub alpha_matting: bool,
    pub source_image_bytes: Vec<u8>,
    pub source_image_label: Option<String>,
    pub mask_image_bytes: Vec<u8>,
    pub mask_image_label: Option<String>,
}

impl Default for AssetGenDraftForm {
    fn default() -> Self {
        Self {
            prompt: String::new(),
            negative_prompt: String::new(),
            width: DEFAULT_IMAGE_WIDTH,
            height: DEFAULT_IMAGE_HEIGHT,
            seed: None,
            steps: Some(DEFAULT_STEPS),
            guidance_scale: Some(DEFAULT_GUIDANCE_SCALE),
            edit_strength: DEFAULT_EDIT_STRENGTH,
            target_polycount: Some(DEFAULT_TARGET_POLYCOUNT),
            mesh_format: DEFAULT_MESH_FORMAT.to_string(),
            generate_textures: true,
            alpha_matting: false,
            source_image_bytes: Vec::new(),
            source_image_label: None,
            mask_image_bytes: Vec::new(),
            mask_image_label: None,
        }
    }
}

/// Tracked asset-generation job entry shown in the Studio queue.
#[derive(Debug, Clone)]
pub struct TrackedAssetGenJob {
    pub job_id: AssetGenJobId,
    pub provider_id: String,
    pub operation: AssetGenOperation,
    pub label: String,
    pub state: AssetGenJobState,
    pub progress: f32,
    pub message: String,
    pub artifacts: Vec<AssetGenArtifact>,
    pub error: Option<AssetGenError>,
    pub imported_target: Option<AssetImportRecord>,
}

/// Stateful Studio controller coordinating provider selection, health checks,
/// draft validation, job submission/polling/cancellation, and safe artifact import.
pub struct AssetGenStudioController {
    registry: AssetGenRegistry,
    health_cache: Vec<AssetGenHealth>,
    importer: ArtifactImporter,
    staging_dir: Option<PathBuf>,
    active_tab: AssetGenPanelTab,
    draft: AssetGenDraftForm,
    jobs: Vec<TrackedAssetGenJob>,
    imported_assets: Vec<AssetImportRecord>,
    last_notice: Option<String>,
    last_error: Option<String>,
    next_synthetic_job_seq: u64,
}

impl Default for AssetGenStudioController {
    fn default() -> Self {
        Self::new()
    }
}

impl AssetGenStudioController {
    /// Creates a controller backed by [`AssetGenRegistry::with_offline_default`].
    pub fn new() -> Self {
        Self::with_registry(AssetGenRegistry::with_offline_default())
    }

    /// Wraps a trusted, programmatically supplied registry and probes its initial health.
    pub fn with_registry(registry: AssetGenRegistry) -> Self {
        let mut controller = Self::from_profiles(registry);
        controller.health_cache = controller.registry.probe_all_health();
        controller
    }

    /// A portable profile describes a provider. Reading it does not authorize a probe.
    pub(super) fn from_profiles(registry: AssetGenRegistry) -> Self {
        Self {
            registry,
            health_cache: Vec::new(),
            importer: ArtifactImporter::new(),
            staging_dir: None,
            active_tab: AssetGenPanelTab::default(),
            draft: AssetGenDraftForm::default(),
            jobs: Vec::new(),
            imported_assets: Vec::new(),
            last_notice: None,
            last_error: None,
            next_synthetic_job_seq: 0,
        }
    }

    pub fn registry(&self) -> &AssetGenRegistry {
        &self.registry
    }

    /// Registers a trusted provider and probes its initial health. Other providers
    /// may come from an untrusted project and keep their current cached state.
    pub fn register_provider(
        &mut self,
        provider: Box<dyn AssetGenProvider>,
    ) -> Option<Box<dyn AssetGenProvider>> {
        let health = provider.health_check();
        let previous = self.registry.register(provider);
        // Keep the same provider ID order as an explicit full refresh.
        match self
            .health_cache
            .binary_search_by(|cached| cached.provider_id.cmp(&health.provider_id))
        {
            Ok(index) => self.health_cache[index] = health,
            Err(index) => self.health_cache.insert(index, health),
        }
        previous
    }

    /// Installs profiles without contacting providers. Preserve the current editor form
    /// during a configuration change, but never rebind old jobs or staged imports to a
    /// different registry, even if it has providers with the same IDs.
    pub fn replace_registry(&mut self, registry: AssetGenRegistry) {
        *self = Self {
            active_tab: self.active_tab,
            draft: std::mem::take(&mut self.draft),
            ..Self::from_profiles(registry)
        };
    }

    /// Selects the active provider by ID. Probing is a separate, explicit action.
    pub fn select_provider(&mut self, id: impl Into<String>) -> Result<(), AssetGenError> {
        let result = self.registry.set_active(id);
        match result {
            Ok(()) => {
                self.last_error = None;
                Ok(())
            }
            Err(err) => {
                self.last_error = Some(err.message.clone());
                Err(err)
            }
        }
    }

    pub fn set_fallback_policy(&mut self, policy: FallbackPolicy) {
        self.registry.set_fallback_policy(policy);
    }

    pub fn fallback_policy(&self) -> FallbackPolicy {
        self.registry.fallback_policy()
    }

    /// Probes all registered providers, updates the internal health cache, and returns it.
    pub fn refresh_health(&mut self) -> Vec<AssetGenHealth> {
        let health = self.registry.probe_all_health();
        self.health_cache.clone_from(&health);
        health
    }

    pub fn health_cache(&self) -> &[AssetGenHealth] {
        &self.health_cache
    }

    pub fn set_staging_dir(&mut self, dir: Option<PathBuf>) {
        self.staging_dir = dir;
    }

    pub fn staging_dir(&self) -> Option<&Path> {
        self.staging_dir.as_deref()
    }

    pub fn active_tab(&self) -> AssetGenPanelTab {
        self.active_tab
    }

    pub fn set_active_tab(&mut self, tab: AssetGenPanelTab) {
        self.active_tab = tab;
    }

    pub fn draft(&self) -> &AssetGenDraftForm {
        &self.draft
    }

    pub fn draft_mut(&mut self) -> &mut AssetGenDraftForm {
        &mut self.draft
    }

    pub fn jobs(&self) -> &[TrackedAssetGenJob] {
        &self.jobs
    }

    pub fn imported_assets(&self) -> &[AssetImportRecord] {
        &self.imported_assets
    }

    pub fn last_notice(&self) -> Option<&str> {
        self.last_notice.as_deref()
    }

    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    pub fn set_notice(&mut self, msg: Option<String>) {
        self.last_notice = msg;
    }

    pub fn set_error(&mut self, msg: Option<String>) {
        self.last_error = msg;
    }

    /// Reports an offline selection or a known failed probe. A missing cache entry
    /// means the provider has not been checked, not that it is unreachable.
    pub fn offline_notice(&self) -> Option<String> {
        let message = match self.registry.active_provider_id() {
            None => "Offline mode: no asset-generation provider is selected. \
                 You can continue editing locally; register and select any compatible \
                 AssetGenProvider backend when you want to generate assets."
                .to_string(),
            Some(OFFLINE_PROVIDER_ID) => {
                "Offline mode: no external asset-generation provider is active. \
                 You can continue editing locally; connect any compatible external \
                 AssetGenProvider backend and select it in the registry to enable generation."
                    .to_string()
            }
            Some(id) => {
                let health = self.health_cache.iter().find(|h| h.provider_id == id)?;
                if health.state != AssetGenHealthState::Offline {
                    return None;
                }
                format!(
                    "Provider '{id}' is offline or unreachable ({}). \
                     Check its configuration or select another compatible AssetGenProvider backend.",
                    health.message
                )
            }
        };

        Some(message)
    }

    /// Validates editable draft fields for the currently selected tab.
    ///
    /// Submission is intentionally allowed while offline so the controller can
    /// safely run the request and record clear offline feedback in the job queue.
    pub fn submit_disabled_reason(&self) -> Option<String> {
        let d = &self.draft;
        match self.active_tab {
            AssetGenPanelTab::GenerateImage => {
                if d.prompt.trim().is_empty() {
                    return Some("Prompt is required for image generation.".to_string());
                }
                if d.width == 0 || d.height == 0 {
                    return Some("Width and height must be greater than zero.".to_string());
                }
                if d.steps == Some(0) {
                    return Some("Steps must be greater than zero.".to_string());
                }
                if let Some(guidance) = d.guidance_scale
                    && (!guidance.is_finite() || guidance < 0.0)
                {
                    return Some("Guidance scale must be finite and non-negative.".to_string());
                }
                None
            }
            AssetGenPanelTab::EditImage => {
                if d.source_image_bytes.is_empty() {
                    return Some("Source image is required for image editing.".to_string());
                }
                if d.prompt.trim().is_empty() {
                    return Some("Prompt is required for image editing.".to_string());
                }
                if !d.edit_strength.is_finite() || !(0.0..=1.0).contains(&d.edit_strength) {
                    return Some(
                        "Edit strength must be finite and between 0.0 and 1.0.".to_string(),
                    );
                }
                if d.steps == Some(0) {
                    return Some("Steps must be greater than zero.".to_string());
                }
                None
            }
            AssetGenPanelTab::ImageTo3d => {
                if d.source_image_bytes.is_empty() {
                    return Some("Source image is required for 3D generation.".to_string());
                }
                if d.target_polycount == Some(0) {
                    return Some("Target polycount must be greater than zero.".to_string());
                }
                if d.mesh_format.trim().is_empty() {
                    return Some("Mesh format must not be blank.".to_string());
                }
                None
            }
            AssetGenPanelTab::RemoveBg => {
                if d.source_image_bytes.is_empty() {
                    return Some("Source image is required for background removal.".to_string());
                }
                None
            }
        }
    }

    /// Builds a request from the active tab's draft fields and submits it.
    pub fn submit_active_tab(&mut self) -> Result<AssetGenJobId, AssetGenError> {
        let d = &self.draft;
        match self.active_tab {
            AssetGenPanelTab::GenerateImage => {
                let req = GenerateImageRequest {
                    prompt: d.prompt.clone(),
                    negative_prompt: non_blank_opt(&d.negative_prompt),
                    width: d.width,
                    height: d.height,
                    seed: d.seed,
                    steps: d.steps,
                    guidance_scale: d.guidance_scale,
                    format: DEFAULT_IMAGE_FORMAT.to_string(),
                    extra: Default::default(),
                };
                self.submit_generate_image(&req)
            }
            AssetGenPanelTab::EditImage => {
                let req = EditImageRequest {
                    source_image: d.source_image_bytes.clone(),
                    mask_image: if d.mask_image_bytes.is_empty() {
                        None
                    } else {
                        Some(d.mask_image_bytes.clone())
                    },
                    prompt: d.prompt.clone(),
                    strength: d.edit_strength,
                    seed: d.seed,
                    steps: d.steps,
                    format: DEFAULT_IMAGE_FORMAT.to_string(),
                    extra: Default::default(),
                };
                self.submit_edit_image(&req)
            }
            AssetGenPanelTab::ImageTo3d => {
                let req = ImageTo3dRequest {
                    source_image: d.source_image_bytes.clone(),
                    prompt: non_blank_opt(&d.prompt),
                    target_polycount: d.target_polycount,
                    seed: d.seed,
                    mesh_format: d.mesh_format.clone(),
                    generate_textures: d.generate_textures,
                    extra: Default::default(),
                };
                self.submit_image_to_3d(&req)
            }
            AssetGenPanelTab::RemoveBg => {
                let req = RemoveBgRequest {
                    source_image: d.source_image_bytes.clone(),
                    alpha_matting: d.alpha_matting,
                    format: DEFAULT_IMAGE_FORMAT.to_string(),
                    extra: Default::default(),
                };
                let label = d
                    .source_image_label
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .map(truncate_label)
                    .unwrap_or_else(|| "Remove background".to_string());
                let result = self.registry.remove_bg(&req);
                self.record_submit_result(AssetGenOperation::RemoveBg, label, result)
            }
        }
    }

    pub fn submit_generate_image(
        &mut self,
        req: &GenerateImageRequest,
    ) -> Result<AssetGenJobId, AssetGenError> {
        let label = prompt_or_fallback(&req.prompt, "Generate image");
        let result = self.registry.generate_image(req);
        self.record_submit_result(AssetGenOperation::GenerateImage, label, result)
    }

    pub fn submit_edit_image(
        &mut self,
        req: &EditImageRequest,
    ) -> Result<AssetGenJobId, AssetGenError> {
        let label = prompt_or_fallback(&req.prompt, "Edit image");
        let result = self.registry.edit_image(req);
        self.record_submit_result(AssetGenOperation::EditImage, label, result)
    }

    pub fn submit_image_to_3d(
        &mut self,
        req: &ImageTo3dRequest,
    ) -> Result<AssetGenJobId, AssetGenError> {
        let label = req
            .prompt
            .as_deref()
            .map(|p| prompt_or_fallback(p, "Image to 3D"))
            .unwrap_or_else(|| "Image to 3D".to_string());
        let result = self.registry.image_to_3d(req);
        self.record_submit_result(AssetGenOperation::ImageTo3d, label, result)
    }

    pub fn submit_remove_bg(
        &mut self,
        req: &RemoveBgRequest,
    ) -> Result<AssetGenJobId, AssetGenError> {
        let result = self.registry.remove_bg(req);
        self.record_submit_result(
            AssetGenOperation::RemoveBg,
            "Remove background".to_string(),
            result,
        )
    }

    /// Polls `job_status` for every non-terminal job in the queue and updates entries in place.
    pub fn poll_active_jobs(&mut self) -> Vec<AssetGenJobId> {
        let mut updated = Vec::new();
        for job in &mut self.jobs {
            if job.state.is_terminal() {
                continue;
            }
            match self.registry.job_status_for(&job.provider_id, &job.job_id) {
                Ok(status) => {
                    job.state = status.state;
                    job.progress = clamp_progress(status.progress);
                    job.message = status.message;
                    job.artifacts = status.artifacts;
                    job.error = status.error;
                    updated.push(job.job_id.clone());
                }
                Err(err) => {
                    let changed = job.error.as_ref() != Some(&err) || job.message != err.message;
                    job.message = err.message.clone();
                    self.last_error = Some(err.message.clone());
                    job.error = Some(err);
                    if changed {
                        updated.push(job.job_id.clone());
                    }
                }
            }
        }
        updated
    }

    /// Requests cancellation of `job_id` through the registry and updates the tracked entry.
    pub fn cancel_job(
        &mut self,
        job_id: &AssetGenJobId,
    ) -> Result<AssetGenJobStatus, AssetGenError> {
        let result = self.registry.cancel_job(job_id);
        self.record_cancellation(result)
    }

    /// Cancels a specific provider's job when native IDs are shared.
    pub fn cancel_job_for(
        &mut self,
        provider_id: &str,
        job_id: &AssetGenJobId,
    ) -> Result<AssetGenJobStatus, AssetGenError> {
        let result = self.registry.cancel_job_for(provider_id, job_id);
        self.record_cancellation(result)
    }

    fn record_cancellation(
        &mut self,
        result: Result<AssetGenJobStatus, AssetGenError>,
    ) -> Result<AssetGenJobStatus, AssetGenError> {
        match result {
            Ok(status) => {
                for job in self.jobs.iter_mut().filter(|j| {
                    j.job_id == status.job_id
                        && j.provider_id == status.provider_id
                        && j.operation == status.operation
                }) {
                    job.state = status.state;
                    job.progress = clamp_progress(status.progress);
                    job.message = status.message.clone();
                    job.artifacts = status.artifacts.clone();
                    job.error = status.error.clone();
                }
                self.last_error = None;
                Ok(status)
            }
            Err(err) => {
                self.last_error = Some(err.message.clone());
                Err(err)
            }
        }
    }

    /// Removes all terminal (`Succeeded`, `Failed`, `Cancelled`) jobs and returns the count removed.
    pub fn clear_completed_jobs(&mut self) -> usize {
        let before = self.jobs.len();
        self.jobs.retain(|job| !job.state.is_terminal());
        before - self.jobs.len()
    }

    // Resolve against the registry before looking at cached rows. Clearing
    // completed jobs must not make a previously ambiguous ID safe to guess.
    pub(super) fn tracked_job_index(
        &self,
        provider_id: Option<&str>,
        job_id: &AssetGenJobId,
    ) -> Result<usize, String> {
        let (owner, operation) = self
            .registry
            .resolve_job(provider_id, job_id)
            .map_err(|e| e.message)?;
        self.jobs
            .iter()
            .rposition(|job| {
                job.job_id == *job_id && job.provider_id == owner && job.operation == operation
            })
            .ok_or_else(|| format!("job '{job_id}' not found"))
    }

    /// Imports an artifact produced by a tracked job into the selected Studio target workspace.
    pub fn import_artifact(
        &mut self,
        job_id: &AssetGenJobId,
        artifact_index: usize,
        target: StudioImportTarget,
    ) -> Result<AssetImportRecord, String> {
        self.import_from(None, job_id, artifact_index, target)
    }

    /// Imports from a specific owner without polling or changing selection.
    pub fn import_artifact_for(
        &mut self,
        provider_id: &str,
        job_id: &AssetGenJobId,
        artifact_index: usize,
        target: StudioImportTarget,
    ) -> Result<AssetImportRecord, String> {
        self.import_from(Some(provider_id), job_id, artifact_index, target)
    }

    fn import_from(
        &mut self,
        provider_id: Option<&str>,
        job_id: &AssetGenJobId,
        artifact_index: usize,
        target: StudioImportTarget,
    ) -> Result<AssetImportRecord, String> {
        let index = self
            .tracked_job_index(provider_id, job_id)
            .inspect_err(|msg| self.last_error = Some(msg.clone()))?;
        let job = &mut self.jobs[index];
        let Some(artifact) = job.artifacts.get(artifact_index) else {
            let msg = format!(
                "artifact index {artifact_index} out of bounds for job '{job_id}' ({} artifacts)",
                job.artifacts.len()
            );
            self.last_error = Some(msg.clone());
            return Err(msg);
        };

        if job.state != AssetGenJobState::Succeeded {
            let msg = format!("job '{job_id}' has not succeeded");
            self.last_error = Some(msg.clone());
            return Err(msg);
        }
        // Selecting one member must not publish anything from a partial or
        // corrupt response. The selected member is verified by the importer.
        let result = job
            .artifacts
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != artifact_index)
            .try_for_each(|(_, sibling)| ArtifactImporter::verify_payload(sibling).map(drop))
            .and_then(|()| {
                self.importer.import_with_history(
                    job_id,
                    artifact,
                    target,
                    self.staging_dir.as_deref(),
                    &self.imported_assets,
                )
            });
        match result {
            Ok(record) => {
                job.imported_target = Some(record.clone());
                self.record_import(&record);
                Ok(record)
            }
            Err(err) => {
                let msg = err.to_string();
                self.last_error = Some(msg.clone());
                Err(msg)
            }
        }
    }

    /// Imports an artifact that another producer already saved to disk (for example the
    /// `agent-model` `asset_gen` MCP tool writing under its `--out` root) into the selected
    /// Studio target workspace.
    ///
    /// The file is read back confined to `source_root` and its bytes must match the producer's
    /// digest. The job is not added to the queue (it ran outside this controller); the import
    /// record is appended to [`Self::imported_assets`].
    pub fn import_saved_artifact(
        &mut self,
        job_id: &AssetGenJobId,
        source_root: &Path,
        saved: &SavedArtifactRef,
        target: StudioImportTarget,
    ) -> Result<AssetImportRecord, String> {
        let artifact = ArtifactImporter::load_saved_artifact(source_root, saved)
            .map_err(|err| err.to_string())
            .inspect_err(|msg| self.last_error = Some(msg.clone()))?;
        self.import_loaded_artifact(job_id, &artifact, target)
    }

    pub(super) fn import_loaded_artifact(
        &mut self,
        job_id: &AssetGenJobId,
        artifact: &AssetGenArtifact,
        target: StudioImportTarget,
    ) -> Result<AssetImportRecord, String> {
        let result = self.importer.import_with_history(
            job_id,
            artifact,
            target,
            self.staging_dir.as_deref(),
            &self.imported_assets,
        );
        match result {
            Ok(record) => {
                self.record_import(&record);
                Ok(record)
            }
            Err(err) => {
                let msg = err.to_string();
                self.last_error = Some(msg.clone());
                Err(msg)
            }
        }
    }

    fn record_import(&mut self, record: &AssetImportRecord) {
        self.imported_assets.push(record.clone());
        self.last_error = None;
        self.last_notice = Some(format!(
            "Imported '{}' to {}",
            record.asset_uri,
            record.target.display_name()
        ));
    }

    fn record_submit_result(
        &mut self,
        operation: AssetGenOperation,
        label: String,
        result: Result<AssetGenResponse, AssetGenError>,
    ) -> Result<AssetGenJobId, AssetGenError> {
        match result {
            Ok(resp) => {
                let progress = if resp.state == AssetGenJobState::Succeeded {
                    1.0
                } else {
                    0.0
                };
                let warnings_joined = if resp.warnings.is_empty() {
                    None
                } else {
                    Some(resp.warnings.join("; "))
                };
                let message = warnings_joined.clone().unwrap_or_else(|| {
                    format!("{} {}", resp.operation.as_str(), resp.state.as_str())
                });

                self.last_error = None;
                if let Some(warnings) = warnings_joined {
                    self.last_notice = Some(warnings);
                }

                let job_id = resp.job_id;
                self.jobs.push(TrackedAssetGenJob {
                    job_id: job_id.clone(),
                    provider_id: resp.provider_id,
                    operation: resp.operation,
                    label,
                    state: resp.state,
                    progress,
                    message,
                    artifacts: resp.artifacts,
                    error: None,
                    imported_target: None,
                });
                Ok(job_id)
            }
            Err(err) => {
                self.next_synthetic_job_seq += 1;
                let prefix = if err.kind == AssetGenErrorKind::Offline {
                    "offline"
                } else {
                    "failed"
                };
                let job_id =
                    AssetGenJobId::from(format!("{prefix}-{}", self.next_synthetic_job_seq));
                let provider_id = err
                    .provider_id
                    .clone()
                    .or_else(|| self.registry.active_provider_id().map(str::to_owned))
                    .unwrap_or_else(|| OFFLINE_PROVIDER_ID.to_string());

                self.last_error = Some(err.message.clone());
                if err.kind == AssetGenErrorKind::Offline {
                    self.last_notice = Some(err.message.clone());
                }

                self.jobs.push(TrackedAssetGenJob {
                    job_id,
                    provider_id,
                    operation,
                    label,
                    state: AssetGenJobState::Failed,
                    progress: 0.0,
                    message: err.message.clone(),
                    artifacts: Vec::new(),
                    error: Some(err.clone()),
                    imported_target: None,
                });
                Err(err)
            }
        }
    }
}

fn non_blank_opt(value: &str) -> Option<String> {
    if value.trim().is_empty() {
        None
    } else {
        Some(value.to_string())
    }
}

fn prompt_or_fallback(prompt: &str, fallback: &str) -> String {
    let trimmed = prompt.trim();
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        truncate_label(trimmed)
    }
}

fn truncate_label(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= MAX_LABEL_CHARS {
        trimmed.to_string()
    } else {
        let mut out: String = trimmed.chars().take(MAX_LABEL_CHARS - 3).collect();
        out.push_str("...");
        out
    }
}

fn clamp_progress(progress: f32) -> f32 {
    if progress.is_nan() {
        0.0
    } else {
        progress.clamp(0.0, 1.0)
    }
}
