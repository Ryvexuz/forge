//! View-model snapshots, actions, events, and JSON diagnostics for the Asset Generation panel.

use std::collections::BTreeMap;

use crate::asset_gen::import::{AssetImportRecord, StudioImportTarget};
use crate::asset_gen::state::{AssetGenPanelTab, AssetGenStudioController, TrackedAssetGenJob};
use agent_api::asset_gen::{
    AssetGenCapabilities, AssetGenHealthState, AssetGenJobId, AssetGenJobState, AssetGenOperation,
    FallbackPolicy, OFFLINE_PROVIDER_ID,
};
use foundation::json::JsonValue;

fn opt_str_to_json(value: Option<&str>) -> JsonValue {
    value.map_or(JsonValue::Null, |s| JsonValue::String(s.to_owned()))
}

fn usize_to_json(value: usize) -> JsonValue {
    i64::try_from(value)
        .map(JsonValue::Int)
        .unwrap_or_else(|_| JsonValue::String(value.to_string()))
}

const fn fallback_policy_str(policy: FallbackPolicy) -> &'static str {
    match policy {
        FallbackPolicy::Strict => "strict",
        FallbackPolicy::FallbackToOffline => "fallback_to_offline",
        FallbackPolicy::FallbackToFirstHealthy => "fallback_to_first_healthy",
    }
}

const fn job_state_badge(state: AssetGenJobState) -> &'static str {
    match state {
        AssetGenJobState::Queued => "Queued",
        AssetGenJobState::Running => "Running",
        AssetGenJobState::Succeeded => "Succeeded",
        AssetGenJobState::Failed => "Failed",
        AssetGenJobState::Cancelled => "Cancelled",
    }
}

fn progress_to_percent(progress: f32) -> u8 {
    if progress.is_nan() {
        return 0;
    }
    let scaled = (progress.clamp(0.0, 1.0) * 100.0).round();
    scaled as u8
}

/// Read-only status badge representing a single registered or fallback provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderBadge {
    pub id: String,
    pub display_name: String,
    pub kind: String,
    pub health_state: AssetGenHealthState,
    pub health_message: String,
    pub is_active: bool,
    pub capabilities: AssetGenCapabilities,
}

impl ProviderBadge {
    /// Serializes this provider badge into a deterministic diagnostic [`JsonValue`].
    #[must_use]
    pub fn to_json(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert("id".into(), JsonValue::String(self.id.clone()));
        map.insert(
            "display_name".into(),
            JsonValue::String(self.display_name.clone()),
        );
        map.insert("kind".into(), JsonValue::String(self.kind.clone()));
        map.insert(
            "health_state".into(),
            JsonValue::String(self.health_state.as_str().to_owned()),
        );
        map.insert(
            "health_message".into(),
            JsonValue::String(self.health_message.clone()),
        );
        map.insert("is_active".into(), JsonValue::Bool(self.is_active));
        map.insert("capabilities".into(), self.capabilities.to_json());
        JsonValue::Object(map)
    }
}

/// Read-only view model for one tracked job row in the Asset Generation panel.
#[derive(Debug, Clone, PartialEq)]
pub struct JobRowView {
    pub job_id: AssetGenJobId,
    pub provider_id: String,
    pub operation: AssetGenOperation,
    pub label: String,
    pub state: AssetGenJobState,
    pub status_badge: String,
    pub progress_percent: u8,
    pub message: String,
    pub cancellable: bool,
    pub importable_artifact_count: usize,
    pub artifact_filenames: Vec<String>,
    pub error_message: Option<String>,
    pub imported_target: Option<AssetImportRecord>,
}

impl JobRowView {
    /// Serializes this job row into a deterministic diagnostic [`JsonValue`].
    #[must_use]
    pub fn to_json(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert("job_id".into(), JsonValue::String(self.job_id.0.clone()));
        map.insert(
            "provider_id".into(),
            JsonValue::String(self.provider_id.clone()),
        );
        map.insert(
            "operation".into(),
            JsonValue::String(self.operation.as_str().to_owned()),
        );
        map.insert("label".into(), JsonValue::String(self.label.clone()));
        map.insert(
            "state".into(),
            JsonValue::String(self.state.as_str().to_owned()),
        );
        map.insert(
            "status_badge".into(),
            JsonValue::String(self.status_badge.clone()),
        );
        map.insert(
            "progress_percent".into(),
            JsonValue::Int(i64::from(self.progress_percent)),
        );
        map.insert("message".into(), JsonValue::String(self.message.clone()));
        map.insert("cancellable".into(), JsonValue::Bool(self.cancellable));
        map.insert(
            "importable_artifact_count".into(),
            usize_to_json(self.importable_artifact_count),
        );
        map.insert(
            "artifact_filenames".into(),
            JsonValue::Array(
                self.artifact_filenames
                    .iter()
                    .cloned()
                    .map(JsonValue::String)
                    .collect(),
            ),
        );
        map.insert(
            "error_message".into(),
            opt_str_to_json(self.error_message.as_deref()),
        );
        map.insert(
            "imported_target".into(),
            self.imported_target
                .as_ref()
                .map_or(JsonValue::Null, AssetImportRecord::to_json),
        );
        JsonValue::Object(map)
    }
}

/// Complete read-only UI snapshot of the Asset Generation panel state.
#[derive(Debug, Clone, PartialEq)]
pub struct AssetGenPanelSnapshot {
    pub providers: Vec<ProviderBadge>,
    pub active_provider_badge: ProviderBadge,
    pub fallback_policy: FallbackPolicy,
    pub offline_banner: Option<String>,
    pub active_tab: AssetGenPanelTab,
    pub can_submit: bool,
    pub submit_disabled_reason: Option<String>,
    pub jobs: Vec<JobRowView>,
    pub imported_assets: Vec<AssetImportRecord>,
    pub last_notice: Option<String>,
    pub last_error: Option<String>,
}

impl AssetGenPanelSnapshot {
    /// Serializes this snapshot into deterministic diagnostic JSON for inspection and tests.
    #[must_use]
    pub fn to_json(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert(
            "providers".into(),
            JsonValue::Array(self.providers.iter().map(ProviderBadge::to_json).collect()),
        );
        map.insert(
            "active_provider_badge".into(),
            self.active_provider_badge.to_json(),
        );
        map.insert(
            "fallback_policy".into(),
            JsonValue::String(fallback_policy_str(self.fallback_policy).to_owned()),
        );
        map.insert(
            "offline_banner".into(),
            opt_str_to_json(self.offline_banner.as_deref()),
        );
        map.insert(
            "active_tab".into(),
            JsonValue::String(self.active_tab.as_str().to_owned()),
        );
        map.insert("can_submit".into(), JsonValue::Bool(self.can_submit));
        map.insert(
            "submit_disabled_reason".into(),
            opt_str_to_json(self.submit_disabled_reason.as_deref()),
        );
        map.insert(
            "jobs".into(),
            JsonValue::Array(self.jobs.iter().map(JobRowView::to_json).collect()),
        );
        map.insert(
            "imported_assets".into(),
            JsonValue::Array(
                self.imported_assets
                    .iter()
                    .map(AssetImportRecord::to_json)
                    .collect(),
            ),
        );
        map.insert(
            "last_notice".into(),
            opt_str_to_json(self.last_notice.as_deref()),
        );
        map.insert(
            "last_error".into(),
            opt_str_to_json(self.last_error.as_deref()),
        );
        JsonValue::Object(map)
    }
}

/// User-driven actions accepted by [`AssetGenStudioController::dispatch`].
#[derive(Debug, Clone, PartialEq)]
pub enum AssetGenPanelAction {
    SelectTab(AssetGenPanelTab),
    SelectProvider(String),
    SetFallbackPolicy(FallbackPolicy),
    RefreshHealth,
    SetPrompt(String),
    SetNegativePrompt(String),
    SetResolution {
        width: u32,
        height: u32,
    },
    SetSeed(Option<u64>),
    SetSourceImage {
        bytes: Vec<u8>,
        label: Option<String>,
    },
    SetEditStrength(f32),
    SetTargetPolycount(Option<u32>),
    SetAlphaMatting(bool),
    Submit,
    PollJobs,
    CancelJob(AssetGenJobId),
    ImportArtifact {
        job_id: AssetGenJobId,
        artifact_index: usize,
        target_workspace: StudioImportTarget,
    },
    ClearCompleted,
}

/// Outcomes returned by [`AssetGenStudioController::dispatch`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssetGenPanelEvent {
    StateUpdated,
    HealthRefreshed {
        provider_count: usize,
    },
    JobSubmitted {
        job_id: AssetGenJobId,
        state: AssetGenJobState,
    },
    JobsPolled {
        updated_count: usize,
    },
    JobCancelled {
        job_id: AssetGenJobId,
    },
    ArtifactImported(AssetImportRecord),
    CompletedCleared {
        removed_count: usize,
    },
    Error(String),
}

const OFFLINE_BADGE_MESSAGE: &str = "Built-in offline fallback.";

fn synthesized_offline_badge() -> ProviderBadge {
    ProviderBadge {
        id: OFFLINE_PROVIDER_ID.to_owned(),
        display_name: "Offline Fallback".to_owned(),
        kind: "offline".to_owned(),
        health_state: AssetGenHealthState::Offline,
        health_message: OFFLINE_BADGE_MESSAGE.to_owned(),
        is_active: true,
        capabilities: AssetGenCapabilities::default(),
    }
}

fn job_row_from_tracked(job: &TrackedAssetGenJob) -> JobRowView {
    let artifact_filenames = job.artifacts.iter().map(|a| a.filename.clone()).collect();
    JobRowView {
        job_id: job.job_id.clone(),
        provider_id: job.provider_id.clone(),
        operation: job.operation,
        label: job.label.clone(),
        state: job.state,
        status_badge: job_state_badge(job.state).to_owned(),
        progress_percent: progress_to_percent(job.progress),
        message: job.message.clone(),
        cancellable: !job.state.is_terminal(),
        importable_artifact_count: job.artifacts.len(),
        artifact_filenames,
        error_message: job.error.as_ref().map(|err| err.message.clone()),
        imported_target: job.imported_target.clone(),
    }
}

impl AssetGenStudioController {
    /// Builds a read-only view-model snapshot from the current controller and registry state.
    #[must_use]
    pub fn snapshot(&self) -> AssetGenPanelSnapshot {
        let registry = self.registry();
        let active_id = registry.active_provider_id();
        let health_cache = self.health_cache();

        let providers: Vec<ProviderBadge> = registry
            .list_providers()
            .into_iter()
            .map(|info| {
                let cached = health_cache
                    .iter()
                    .find(|entry| entry.provider_id == info.id);
                // The existing wire format has no unknown state. Report an unchecked
                // external provider as degraded with an explicit reason, never as ready.
                let (health_state, health_message) = match cached {
                    Some(health) => (health.state, health.message.clone()),
                    None if info.kind == "offline" => (
                        AssetGenHealthState::Offline,
                        OFFLINE_BADGE_MESSAGE.to_owned(),
                    ),
                    None => (
                        AssetGenHealthState::Degraded,
                        "Health not checked. Refresh health to contact the provider.".to_owned(),
                    ),
                };
                let is_active = active_id == Some(info.id.as_str());
                ProviderBadge {
                    id: info.id,
                    display_name: info.display_name,
                    kind: info.kind,
                    health_state,
                    health_message,
                    is_active,
                    capabilities: info.capabilities,
                }
            })
            .collect();

        let active_provider_badge = providers
            .iter()
            .find(|badge| badge.is_active)
            .cloned()
            .unwrap_or_else(synthesized_offline_badge);

        let submit_disabled_reason = self.submit_disabled_reason();
        let can_submit = submit_disabled_reason.is_none();

        AssetGenPanelSnapshot {
            providers,
            active_provider_badge,
            fallback_policy: self.fallback_policy(),
            offline_banner: self.offline_notice(),
            active_tab: self.active_tab(),
            can_submit,
            submit_disabled_reason,
            jobs: self.jobs().iter().map(job_row_from_tracked).collect(),
            imported_assets: self.imported_assets().to_vec(),
            last_notice: self.last_notice().map(str::to_owned),
            last_error: self.last_error().map(str::to_owned),
        }
    }

    /// Dispatches a panel action, mutating controller state and returning the resulting event.
    pub fn dispatch(&mut self, action: AssetGenPanelAction) -> AssetGenPanelEvent {
        match action {
            AssetGenPanelAction::SelectTab(tab) => {
                self.set_active_tab(tab);
                AssetGenPanelEvent::StateUpdated
            }
            AssetGenPanelAction::SelectProvider(id) => match self.select_provider(id) {
                Ok(()) => AssetGenPanelEvent::StateUpdated,
                Err(err) => AssetGenPanelEvent::Error(err.to_string()),
            },
            AssetGenPanelAction::SetFallbackPolicy(policy) => {
                self.set_fallback_policy(policy);
                AssetGenPanelEvent::StateUpdated
            }
            AssetGenPanelAction::RefreshHealth => {
                let health = self.refresh_health();
                AssetGenPanelEvent::HealthRefreshed {
                    provider_count: health.len(),
                }
            }
            AssetGenPanelAction::SetPrompt(prompt) => {
                self.draft_mut().prompt = prompt;
                AssetGenPanelEvent::StateUpdated
            }
            AssetGenPanelAction::SetNegativePrompt(negative_prompt) => {
                self.draft_mut().negative_prompt = negative_prompt;
                AssetGenPanelEvent::StateUpdated
            }
            AssetGenPanelAction::SetResolution { width, height } => {
                let draft = self.draft_mut();
                draft.width = width;
                draft.height = height;
                AssetGenPanelEvent::StateUpdated
            }
            AssetGenPanelAction::SetSeed(seed) => {
                self.draft_mut().seed = seed;
                AssetGenPanelEvent::StateUpdated
            }
            AssetGenPanelAction::SetSourceImage { bytes, label } => {
                let draft = self.draft_mut();
                draft.source_image_bytes = bytes;
                draft.source_image_label = label;
                AssetGenPanelEvent::StateUpdated
            }
            AssetGenPanelAction::SetEditStrength(strength) => {
                self.draft_mut().edit_strength = strength;
                AssetGenPanelEvent::StateUpdated
            }
            AssetGenPanelAction::SetTargetPolycount(polycount) => {
                self.draft_mut().target_polycount = polycount;
                AssetGenPanelEvent::StateUpdated
            }
            AssetGenPanelAction::SetAlphaMatting(enabled) => {
                self.draft_mut().alpha_matting = enabled;
                AssetGenPanelEvent::StateUpdated
            }
            AssetGenPanelAction::Submit => match self.submit_active_tab() {
                Ok(job_id) => {
                    let state = self
                        .jobs()
                        .last()
                        .filter(|job| job.job_id == job_id)
                        .map_or(AssetGenJobState::Queued, |job| job.state);
                    AssetGenPanelEvent::JobSubmitted { job_id, state }
                }
                Err(err) => AssetGenPanelEvent::Error(err.to_string()),
            },
            AssetGenPanelAction::PollJobs => {
                let updated = self.poll_active_jobs();
                AssetGenPanelEvent::JobsPolled {
                    updated_count: updated.len(),
                }
            }
            AssetGenPanelAction::CancelJob(job_id) => match self.cancel_job(&job_id) {
                Ok(status) => AssetGenPanelEvent::JobCancelled {
                    job_id: status.job_id,
                },
                Err(err) => AssetGenPanelEvent::Error(err.to_string()),
            },
            AssetGenPanelAction::ImportArtifact {
                job_id,
                artifact_index,
                target_workspace,
            } => match self.import_artifact(&job_id, artifact_index, target_workspace) {
                Ok(record) => AssetGenPanelEvent::ArtifactImported(record),
                Err(err) => AssetGenPanelEvent::Error(err),
            },
            AssetGenPanelAction::ClearCompleted => AssetGenPanelEvent::CompletedCleared {
                removed_count: self.clear_completed_jobs(),
            },
        }
    }
}
