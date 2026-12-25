//! Integration tests for IW3-D Studio asset-generation UI state, actions, and safe import.

use crate::scratch;

use std::collections::BTreeMap;
use std::fs;
use std::sync::Arc;

use agent_api::asset_gen::{
    AssetGenArtifact, AssetGenArtifactKind, AssetGenCapabilities, AssetGenError,
    AssetGenErrorKind, AssetGenHealth, AssetGenHealthState, AssetGenJobId, AssetGenJobState,
    AssetGenJobStatus, AssetGenOperation, AssetGenProvider, AssetGenProviderInfo,
    AssetGenResponse, DeterministicMockProvider, EditImageRequest, FallbackPolicy,
    GenerateImageRequest, ImageTo3dRequest, MockProviderConfig, RemoveBgRequest, sha256_hex,
};
use desktop_studio::asset_gen::{
    ArtifactImportError, ArtifactImporter, AssetGenPanelAction, AssetGenPanelEvent,
    AssetGenPanelTab, AssetGenStudioController, StudioImportTarget,
};
use foundation::json::{JsonValue, parse_json, to_json_compact};

/// Thin forwarding wrapper so tests can keep an `Arc` handle to mutate a registered mock live.
struct SharedMockProvider(Arc<DeterministicMockProvider>);

impl AssetGenProvider for SharedMockProvider {
    fn info(&self) -> AssetGenProviderInfo {
        self.0.info()
    }

    fn capabilities(&self) -> AssetGenCapabilities {
        self.0.capabilities()
    }

    fn health_check(&self) -> AssetGenHealth {
        self.0.health_check()
    }

    fn generate_image(
        &self,
        req: &GenerateImageRequest,
    ) -> Result<AssetGenResponse, AssetGenError> {
        self.0.generate_image(req)
    }

    fn edit_image(&self, req: &EditImageRequest) -> Result<AssetGenResponse, AssetGenError> {
        self.0.edit_image(req)
    }

    fn image_to_3d(&self, req: &ImageTo3dRequest) -> Result<AssetGenResponse, AssetGenError> {
        self.0.image_to_3d(req)
    }

    fn remove_bg(&self, req: &RemoveBgRequest) -> Result<AssetGenResponse, AssetGenError> {
        self.0.remove_bg(req)
    }

    fn job_status(&self, job_id: &AssetGenJobId) -> Result<AssetGenJobStatus, AssetGenError> {
        self.0.job_status(job_id)
    }

    fn cancel_job(&self, job_id: &AssetGenJobId) -> Result<AssetGenJobStatus, AssetGenError> {
        self.0.cancel_job(job_id)
    }
}

fn make_mock(
    id: &str,
    display_name: &str,
    offline: bool,
    async_staged: bool,
    async_steps: u32,
) -> Arc<DeterministicMockProvider> {
    Arc::new(DeterministicMockProvider::new(MockProviderConfig {
        provider_id: id.to_string(),
        display_name: display_name.to_string(),
        default_seed: 101,
        offline,
        async_staged,
        async_steps,
        ..MockProviderConfig::default()
    }))
}

fn sample_source_png() -> Vec<u8> {
    vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 1, 2, 3, 4]
}

fn sample_artifact(kind: AssetGenArtifactKind, filename: &str, bytes: Vec<u8>) -> AssetGenArtifact {
    AssetGenArtifact::new(
        "art-test-1",
        kind,
        match kind {
            AssetGenArtifactKind::MeshGlb => "model/gltf-binary",
            AssetGenArtifactKind::MeshObj => "text/plain",
            AssetGenArtifactKind::MetadataJson => "application/json",
            AssetGenArtifactKind::ImagePng
            | AssetGenArtifactKind::ImageRgba
            | AssetGenArtifactKind::MaskPng => "image/png",
        },
        filename,
        bytes,
        Some(4),
        Some(4),
        BTreeMap::new(),
    )
}

#[test]
fn default_offline_studio_state_and_json_roundtrip() {
    let mut controller = AssetGenStudioController::new();
    let initial = controller.snapshot();

    assert_eq!(
        initial.active_provider_badge.health_state,
        AssetGenHealthState::Offline
    );
    let banner = initial
        .offline_banner
        .as_deref()
        .expect("offline studio must expose a non-blocking banner");
    let lower_banner = banner.to_ascii_lowercase();
    assert!(
        lower_banner.contains("offline"),
        "expected offline guidance in banner, got: {banner}"
    );
    // Keep default guidance backend-agnostic and not locked into a single vendor.
    for vendor in ["openai", "midjourney", "stability", "comfyui", "tripo", "meshy"] {
        assert!(
            !lower_banner.contains(vendor),
            "offline banner should remain backend-agnostic, found {vendor:?} in: {banner}"
        );
    }

    // Submit via panel action while offline: must not panic and must record a failed entry.
    controller.dispatch(AssetGenPanelAction::SetPrompt("offline test crate".into()));
    let event = controller.dispatch(AssetGenPanelAction::Submit);
    match event {
        AssetGenPanelEvent::Error(msg) => {
            assert!(
                msg.to_ascii_lowercase().contains("offline"),
                "expected offline message in submit error, got: {msg}"
            );
        }
        other => panic!("expected Error event when submitting offline, got: {other:?}"),
    }

    // Submit directly via controller while offline: must also stay responsive and record failure.
    let direct_req = GenerateImageRequest {
        prompt: "direct offline probe".into(),
        width: 256,
        height: 256,
        ..GenerateImageRequest::default()
    };
    let direct_err = controller
        .submit_generate_image(&direct_req)
        .expect_err("offline direct submit must return Err");
    assert_eq!(direct_err.kind, AssetGenErrorKind::Offline);

    // Controller remains responsive to subsequent UI actions.
    assert_eq!(
        controller.dispatch(AssetGenPanelAction::SelectTab(AssetGenPanelTab::ImageTo3d)),
        AssetGenPanelEvent::StateUpdated
    );

    let snap = controller.snapshot();
    assert_eq!(snap.jobs.len(), 2);
    assert!(snap.jobs.iter().all(|j| j.state == AssetGenJobState::Failed));
    assert!(snap.jobs.iter().all(|j| !j.cancellable));
    assert!(
        snap.jobs
            .iter()
            .all(|j| j.job_id.0.starts_with("offline-")),
        "expected synthetic offline job IDs, got: {:?}",
        snap.jobs.iter().map(|j| &j.job_id).collect::<Vec<_>>()
    );
    assert!(snap.last_error.is_some());
    assert!(snap.last_notice.is_some());

    let json = snap.to_json();
    let JsonValue::Object(ref map) = json else {
        panic!("expected JsonValue::Object from snapshot.to_json()");
    };
    for key in [
        "providers",
        "active_provider_badge",
        "fallback_policy",
        "offline_banner",
        "active_tab",
        "can_submit",
        "submit_disabled_reason",
        "jobs",
        "imported_assets",
        "last_notice",
        "last_error",
    ] {
        assert!(map.contains_key(key), "missing snapshot JSON key {key:?}");
    }

    let compact = to_json_compact(&json).expect("snapshot JSON must serialize compactly");
    let reparsed = parse_json(&compact).expect("compact snapshot JSON must parse cleanly");
    assert_eq!(reparsed, json);
}

#[test]
fn provider_switching_health_badges_failure_injection_and_fallback() {
    let mut controller = AssetGenStudioController::new();
    let primary = make_mock("mock-primary", "Primary Mock", false, false, 1);
    let backup = make_mock("mock-backup", "Backup Mock", false, false, 1);

    controller.register_provider(Box::new(SharedMockProvider(Arc::clone(&primary))));
    assert_eq!(
        controller.dispatch(AssetGenPanelAction::SelectProvider("mock-primary".into())),
        AssetGenPanelEvent::StateUpdated
    );
    let refreshed = controller.dispatch(AssetGenPanelAction::RefreshHealth);
    assert!(matches!(
        refreshed,
        AssetGenPanelEvent::HealthRefreshed { provider_count } if provider_count >= 2
    ));

    let snap = controller.snapshot();
    assert_eq!(snap.active_provider_badge.id, "mock-primary");
    assert_eq!(
        snap.active_provider_badge.health_state,
        AssetGenHealthState::Healthy
    );
    assert!(snap.offline_banner.is_none());

    // Inject non-fallback operation failure and ensure it surfaces cleanly in queue + last_error.
    primary.set_operation_failure(
        AssetGenOperation::GenerateImage,
        Some(AssetGenError::backend_failure(
            Some("mock-primary"),
            "MOCK_BOOM",
            "injected backend failure",
            false,
        )),
    );
    controller.dispatch(AssetGenPanelAction::SetPrompt("fail cleanly".into()));
    let fail_event = controller.dispatch(AssetGenPanelAction::Submit);
    match fail_event {
        AssetGenPanelEvent::Error(msg) => assert!(msg.contains("injected backend failure")),
        other => panic!("expected Error event for injected failure, got: {other:?}"),
    }
    let after_fail = controller.snapshot();
    assert!(
        after_fail
            .last_error
            .as_deref()
            .is_some_and(|e| e.contains("injected backend failure"))
    );
    assert_eq!(after_fail.jobs.len(), 1);
    assert_eq!(after_fail.jobs[0].state, AssetGenJobState::Failed);
    assert!(
        after_fail.jobs[0]
            .error_message
            .as_deref()
            .is_some_and(|e| e.contains("injected backend failure"))
    );

    // Clear injected failure and toggle primary offline live.
    primary.set_operation_failure(AssetGenOperation::GenerateImage, None);
    primary.set_offline(true);
    controller.dispatch(AssetGenPanelAction::RefreshHealth);

    let after_offline = controller.snapshot();
    assert_eq!(
        after_offline.active_provider_badge.health_state,
        AssetGenHealthState::Offline
    );
    assert!(
        after_offline
            .offline_banner
            .as_deref()
            .is_some_and(|b| b.contains("mock-primary")),
        "expected offline banner to mention active offline provider"
    );

    // Register a healthy second provider and route via FallbackToFirstHealthy.
    controller.register_provider(Box::new(SharedMockProvider(Arc::clone(&backup))));
    assert_eq!(
        controller.dispatch(AssetGenPanelAction::SetFallbackPolicy(
            FallbackPolicy::FallbackToFirstHealthy
        )),
        AssetGenPanelEvent::StateUpdated
    );
    assert_eq!(controller.fallback_policy(), FallbackPolicy::FallbackToFirstHealthy);

    let fallback_event = controller.dispatch(AssetGenPanelAction::Submit);
    let fallback_job_id = match fallback_event {
        AssetGenPanelEvent::JobSubmitted {
            job_id,
            state: AssetGenJobState::Succeeded,
        } => job_id,
        other => panic!("expected fallback JobSubmitted Succeeded, got: {other:?}"),
    };

    let after_fallback = controller.snapshot();
    let fallback_row = after_fallback
        .jobs
        .iter()
        .find(|j| j.job_id == fallback_job_id)
        .expect("fallback job must appear in snapshot");
    assert_eq!(fallback_row.provider_id, "mock-backup");
    assert_eq!(fallback_row.state, AssetGenJobState::Succeeded);
    assert_eq!(fallback_row.importable_artifact_count, 1);
}

#[test]
fn all_four_tabs_validation_and_artifact_kinds() {
    let mut controller = AssetGenStudioController::new();
    let mock = make_mock("mock-all", "All Ops Mock", false, false, 1);
    controller.register_provider(Box::new(SharedMockProvider(mock)));
    controller.dispatch(AssetGenPanelAction::SelectProvider("mock-all".into()));

    // 1. GenerateImage validation: blank prompt & zero resolution.
    controller.dispatch(AssetGenPanelAction::SelectTab(AssetGenPanelTab::GenerateImage));
    controller.dispatch(AssetGenPanelAction::SetPrompt("   ".into()));
    let snap = controller.snapshot();
    assert!(!snap.can_submit);
    assert!(snap.submit_disabled_reason.is_some());

    controller.dispatch(AssetGenPanelAction::SetPrompt("brushed aluminum panel".into()));
    controller.dispatch(AssetGenPanelAction::SetNegativePrompt("blurry".into()));
    controller.dispatch(AssetGenPanelAction::SetResolution {
        width: 0,
        height: 512,
    });
    let zero_res_snap = controller.snapshot();
    assert!(!zero_res_snap.can_submit);
    assert!(
        zero_res_snap
            .submit_disabled_reason
            .as_deref()
            .is_some_and(|r| r.to_ascii_lowercase().contains("width"))
    );

    controller.dispatch(AssetGenPanelAction::SetResolution {
        width: 256,
        height: 256,
    });
    controller.dispatch(AssetGenPanelAction::SetSeed(Some(777)));
    assert!(controller.snapshot().can_submit);
    let gen_id = match controller.dispatch(AssetGenPanelAction::Submit) {
        AssetGenPanelEvent::JobSubmitted {
            job_id,
            state: AssetGenJobState::Succeeded,
        } => job_id,
        other => panic!("expected GenerateImage JobSubmitted, got: {other:?}"),
    };

    // 2. EditImage validation: missing source image & valid submit.
    controller.dispatch(AssetGenPanelAction::SelectTab(AssetGenPanelTab::EditImage));
    controller.dispatch(AssetGenPanelAction::SetSourceImage {
        bytes: Vec::new(),
        label: None,
    });
    assert!(!controller.snapshot().can_submit);
    assert!(
        controller
            .snapshot()
            .submit_disabled_reason
            .as_deref()
            .is_some_and(|r| r.to_ascii_lowercase().contains("source image"))
    );

    controller.dispatch(AssetGenPanelAction::SetSourceImage {
        bytes: sample_source_png(),
        label: Some("source.png".into()),
    });
    controller.dispatch(AssetGenPanelAction::SetEditStrength(0.65));
    controller.dispatch(AssetGenPanelAction::SetPrompt("add subtle bevels".into()));
    assert!(controller.snapshot().can_submit);
    let edit_id = match controller.dispatch(AssetGenPanelAction::Submit) {
        AssetGenPanelEvent::JobSubmitted {
            job_id,
            state: AssetGenJobState::Succeeded,
        } => job_id,
        other => panic!("expected EditImage JobSubmitted, got: {other:?}"),
    };

    // 3. ImageTo3d validation: missing source image & valid submit.
    controller.dispatch(AssetGenPanelAction::SelectTab(AssetGenPanelTab::ImageTo3d));
    controller.dispatch(AssetGenPanelAction::SetSourceImage {
        bytes: Vec::new(),
        label: None,
    });
    assert!(!controller.snapshot().can_submit);
    controller.dispatch(AssetGenPanelAction::SetSourceImage {
        bytes: sample_source_png(),
        label: Some("concept.png".into()),
    });
    controller.dispatch(AssetGenPanelAction::SetTargetPolycount(Some(2500)));
    assert!(controller.snapshot().can_submit);
    let mesh_id = match controller.dispatch(AssetGenPanelAction::Submit) {
        AssetGenPanelEvent::JobSubmitted {
            job_id,
            state: AssetGenJobState::Succeeded,
        } => job_id,
        other => panic!("expected ImageTo3d JobSubmitted, got: {other:?}"),
    };

    // 4. RemoveBg validation: missing source image & valid submit.
    controller.dispatch(AssetGenPanelAction::SelectTab(AssetGenPanelTab::RemoveBg));
    controller.dispatch(AssetGenPanelAction::SetSourceImage {
        bytes: Vec::new(),
        label: None,
    });
    assert!(!controller.snapshot().can_submit);
    controller.dispatch(AssetGenPanelAction::SetSourceImage {
        bytes: sample_source_png(),
        label: Some("cutout.png".into()),
    });
    controller.dispatch(AssetGenPanelAction::SetAlphaMatting(true));
    assert!(controller.snapshot().can_submit);
    let rbg_id = match controller.dispatch(AssetGenPanelAction::Submit) {
        AssetGenPanelEvent::JobSubmitted {
            job_id,
            state: AssetGenJobState::Succeeded,
        } => job_id,
        other => panic!("expected RemoveBg JobSubmitted, got: {other:?}"),
    };

    let expected = [
        (gen_id, AssetGenOperation::GenerateImage, AssetGenArtifactKind::ImagePng),
        (edit_id, AssetGenOperation::EditImage, AssetGenArtifactKind::ImagePng),
        (mesh_id, AssetGenOperation::ImageTo3d, AssetGenArtifactKind::MeshGlb),
        (rbg_id, AssetGenOperation::RemoveBg, AssetGenArtifactKind::ImagePng),
    ];
    for (job_id, op, expected_kind) in expected {
        let job = controller
            .jobs()
            .iter()
            .find(|j| j.job_id == job_id)
            .expect("tracked job must exist");
        assert_eq!(job.operation, op);
        assert_eq!(job.artifacts.len(), 1);
        assert_eq!(job.artifacts[0].kind, expected_kind);
    }
}

#[test]
fn async_staged_job_lifecycle_import_staging_and_clear_completed() {
    let staging_dir = scratch::create_dir(
        foundation::native::resolve_scratch_dir(None),
        "asset-gen-studio-ui",
    );

    let mut controller = AssetGenStudioController::new();
    controller.set_staging_dir(Some(staging_dir.clone()));

    let mock = make_mock("mock-async", "Async Mock", false, true, 3);
    controller.register_provider(Box::new(SharedMockProvider(mock)));
    controller.dispatch(AssetGenPanelAction::SelectProvider("mock-async".into()));
    controller.dispatch(AssetGenPanelAction::SetPrompt("staged lantern icon".into()));

    let job_id = match controller.dispatch(AssetGenPanelAction::Submit) {
        AssetGenPanelEvent::JobSubmitted { job_id, state } => {
            assert!(
                matches!(state, AssetGenJobState::Queued | AssetGenJobState::Running),
                "expected Queued or Running on async submit, got: {state:?}"
            );
            job_id
        }
        other => panic!("expected JobSubmitted for async job, got: {other:?}"),
    };

    let initial_snap = controller.snapshot();
    let initial_row = initial_snap
        .jobs
        .iter()
        .find(|j| j.job_id == job_id)
        .expect("async job must exist");
    assert!(initial_row.cancellable);
    assert_eq!(initial_row.progress_percent, 0);

    let mut prev_progress = initial_row.progress_percent;
    let mut saw_running_advance = false;
    let mut completed = false;
    for _ in 0..5 {
        let poll_event = controller.dispatch(AssetGenPanelAction::PollJobs);
        assert_eq!(poll_event, AssetGenPanelEvent::JobsPolled { updated_count: 1 });

        let snap = controller.snapshot();
        let row = snap
            .jobs
            .iter()
            .find(|j| j.job_id == job_id)
            .expect("job row must stay tracked while polling");
        assert!(row.progress_percent >= prev_progress);
        if row.state == AssetGenJobState::Running && row.progress_percent > prev_progress {
            saw_running_advance = true;
        }
        prev_progress = row.progress_percent;
        if row.state == AssetGenJobState::Succeeded {
            completed = true;
            assert!(!row.cancellable);
            assert_eq!(row.progress_percent, 100);
            assert!(row.importable_artifact_count > 0);
            break;
        }
    }
    assert!(saw_running_advance, "expected progress to advance through Running state");
    assert!(completed, "expected async staged job to reach Succeeded");

    let expected_bytes = controller
        .jobs()
        .iter()
        .find(|j| j.job_id == job_id)
        .expect("completed job must exist")
        .artifacts[0]
        .bytes
        .clone();
    let expected_sha256 = sha256_hex(&expected_bytes);

    let import_event = controller.dispatch(AssetGenPanelAction::ImportArtifact {
        job_id: job_id.clone(),
        artifact_index: 0,
        target_workspace: StudioImportTarget::MaterialTexture,
    });
    let record = match import_event {
        AssetGenPanelEvent::ArtifactImported(record) => record,
        other => panic!("expected ArtifactImported, got: {other:?}"),
    };

    assert!(record.asset_uri.starts_with("assetdb://generated/"));
    assert_eq!(record.byte_len, expected_bytes.len());
    assert_eq!(record.sha256_hex, expected_sha256);
    assert_eq!(record.target, StudioImportTarget::MaterialTexture);
    let saved_path = record
        .saved_path
        .as_ref()
        .expect("staging_dir is configured so saved_path must be Some");
    assert!(saved_path.exists());
    let disk_bytes = fs::read(saved_path).expect("staged artifact must be readable");
    assert_eq!(disk_bytes, expected_bytes);
    assert_eq!(sha256_hex(&disk_bytes), expected_sha256);

    let post_import = controller.snapshot();
    let imported_row = post_import
        .jobs
        .iter()
        .find(|j| j.job_id == job_id)
        .expect("job row must exist after import");
    assert_eq!(imported_row.imported_target.as_ref(), Some(&record));
    assert_eq!(post_import.imported_assets.as_slice(), &[record]);

    // Queue a second async job that stays non-terminal so ClearCompleted only removes terminal ones.
    let active_job_id = match controller.dispatch(AssetGenPanelAction::Submit) {
        AssetGenPanelEvent::JobSubmitted { job_id, .. } => job_id,
        other => panic!("expected second async JobSubmitted, got: {other:?}"),
    };

    let clear_event = controller.dispatch(AssetGenPanelAction::ClearCompleted);
    assert_eq!(clear_event, AssetGenPanelEvent::CompletedCleared { removed_count: 1 });
    let after_clear = controller.snapshot();
    assert_eq!(after_clear.jobs.len(), 1);
    assert_eq!(after_clear.jobs[0].job_id, active_job_id);

    let _ = fs::remove_dir_all(&staging_dir);
}

#[test]
fn cancel_non_terminal_async_job() {
    let mut controller = AssetGenStudioController::new();
    let mock = make_mock("mock-cancel", "Cancel Mock", false, true, 3);
    controller.register_provider(Box::new(SharedMockProvider(mock)));
    controller.dispatch(AssetGenPanelAction::SelectProvider("mock-cancel".into()));
    controller.dispatch(AssetGenPanelAction::SetPrompt("cancel this render".into()));

    let job_id = match controller.dispatch(AssetGenPanelAction::Submit) {
        AssetGenPanelEvent::JobSubmitted { job_id, state } => {
            assert!(!state.is_terminal());
            job_id
        }
        other => panic!("expected async JobSubmitted, got: {other:?}"),
    };
    assert!(controller.snapshot().jobs[0].cancellable);

    let cancel_event = controller.dispatch(AssetGenPanelAction::CancelJob(job_id.clone()));
    assert_eq!(cancel_event, AssetGenPanelEvent::JobCancelled { job_id });

    let snap = controller.snapshot();
    assert_eq!(snap.jobs.len(), 1);
    assert_eq!(snap.jobs[0].state, AssetGenJobState::Cancelled);
    assert!(!snap.jobs[0].cancellable);
}

#[test]
fn import_rejects_incompatible_targets_unsafe_names_hash_mismatch_and_symlink_escape() {
    let importer = ArtifactImporter::new();
    let job_id = AssetGenJobId::from("job-validate-1");

    // Incompatible target combinations.
    for target in [
        StudioImportTarget::ImageCanvas,
        StudioImportTarget::MaterialTexture,
        StudioImportTarget::MediaLibrary,
    ] {
        let mesh = sample_artifact(AssetGenArtifactKind::MeshGlb, "mesh.glb", b"glTF".to_vec());
        let err = importer
            .import_artifact(&job_id, &mesh, target, None)
            .expect_err("MeshGlb must be rejected for image/media targets");
        assert!(matches!(err, ArtifactImportError::IncompatibleTarget { .. }));
    }
    let image = sample_artifact(AssetGenArtifactKind::ImagePng, "tex.png", sample_source_png());
    let err = importer
        .import_artifact(&job_id, &image, StudioImportTarget::CadReference, None)
        .expect_err("ImagePng must be rejected for CadReference");
    assert!(matches!(err, ArtifactImportError::IncompatibleTarget { .. }));

    // Traversal and unsafe filenames.
    let unsafe_names = [
        "../escape.png",
        "sub/dir.png",
        "sub\\dir.png",
        "",
        "   ",
        "..",
        ".",
        "C:evil.png",
        "bad\0name.png",
        ".hidden",
        "trailing.",
    ];
    for raw in unsafe_names {
        let err = ArtifactImporter::sanitize_filename(raw)
            .expect_err("unsafe filename must be rejected");
        assert!(
            matches!(err, ArtifactImportError::UnsafeFilename { .. }),
            "expected UnsafeFilename for {raw:?}, got: {err:?}"
        );
    }

    // Hash mismatch rejection.
    let mut tampered = sample_artifact(
        AssetGenArtifactKind::ImagePng,
        "valid.png",
        sample_source_png(),
    );
    tampered.sha256_hex = "0".repeat(64);
    let err = importer
        .import_artifact(&job_id, &tampered, StudioImportTarget::ImageCanvas, None)
        .expect_err("mismatched sha256_hex must be rejected");
    assert!(matches!(err, ArtifactImportError::HashMismatch { .. }));

    // Symlink escape rejection in staging dir (when Unix symlinks are available).
    #[cfg(unix)]
    {
        let base_dir = scratch::create_dir(
            foundation::native::resolve_scratch_dir(None),
            "asset-gen-symlink-escape",
        );
        let staging_root = base_dir.join("staging");
        let outside_dir = base_dir.join("outside");
        fs::create_dir_all(&staging_root).expect("create staging root");
        fs::create_dir_all(&outside_dir).expect("create outside dir");

        let link_path = staging_root.join(StudioImportTarget::ImageCanvas.as_str());
        if std::os::unix::fs::symlink(&outside_dir, &link_path).is_ok() {
            let safe_image = sample_artifact(
                AssetGenArtifactKind::ImagePng,
                "safe.png",
                sample_source_png(),
            );
            let err = importer
                .import_artifact(
                    &job_id,
                    &safe_image,
                    StudioImportTarget::ImageCanvas,
                    Some(&staging_root),
                )
                .expect_err("symlinked staging target directory must be rejected");
            assert!(
                matches!(err, ArtifactImportError::StagingIo { .. }),
                "expected StagingIo for symlink escape, got: {err:?}"
            );
            assert!(!outside_dir.join("safe.png").exists());
        }

        let _ = fs::remove_dir_all(&base_dir);
    }
}
