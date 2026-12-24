//! Project-document persistence for the DCC Stage workspace (`studio_docs["dcc_stage"]`).
//!
//! Captures, validates, re-hydrates, and installs [`DccStageSession`] / [`DccStageState`]
//! and interactive scrub settings (`scrub_step_sec`) with strict fail-closed validation.

use std::collections::BTreeMap;
use std::path::Path;

use foundation::json::{JsonOptions, JsonValue, parse_json_with_options, to_json_pretty};

use crate::dcc_stage::{DccStageSession, DccStageState};
use crate::studio_shell::interactive::DccStudioState;

/// Canonical key for the DCC Stage document in `StudioSessionData::studio_docs`.
pub const DOC_KEY: &str = "dcc_stage";

/// Maximum accepted serialized `dcc_stage` document payload size (1 MiB).
pub const MAX_DOC_BYTES: usize = 1024 * 1024;

const DEFAULT_SCRUB_STEP_SEC: f64 = 0.25;
const MAX_SCRUB_STEP_SEC: f64 = 86_400.0;
const MAX_DOC_JSON_DEPTH: usize = 16;

/// Fully validated and re-hydrated DCC stage payload ready for infallible install.
#[derive(Debug, Clone)]
pub struct PreparedDccStage {
    session: DccStageSession,
    scrub_step_sec: f64,
}

impl PreparedDccStage {
    /// Returns the validated [`DccStageState`] held by this prepared payload.
    #[must_use]
    pub fn state(&self) -> &DccStageState {
        &self.session.state
    }

    /// Returns the validated live [`DccStageSession`] held by this prepared payload.
    #[must_use]
    pub fn session(&self) -> &DccStageSession {
        &self.session
    }

    /// Returns the validated interactive scrub step (seconds).
    #[must_use]
    pub fn scrub_step_sec(&self) -> f64 {
        self.scrub_step_sec
    }
}

fn validate_scrub_step_sec(step: f64) -> Result<(), String> {
    if !step.is_finite() || step <= 0.0 || step > MAX_SCRUB_STEP_SEC {
        return Err(format!(
            "DCC stage `scrub_step_sec` ({step}) out of bounds (0.0 < step <= {MAX_SCRUB_STEP_SEC})"
        ));
    }
    Ok(())
}

/// Captures active DCC stage state as deterministic JSON for `StudioSessionData::studio_docs`.
///
/// Returns `Ok(None)` when no DCC stage session has been initialized or edited beyond the fresh
/// default state, keeping untouched project sessions compact.
pub fn capture(app: &crate::DesktopStudioApp) -> Result<Option<String>, String> {
    capture_to(app, None)
}

pub(super) fn capture_to(
    app: &crate::DesktopStudioApp,
    destination: Option<&Path>,
) -> Result<Option<String>, String> {
    let dcc = &app.workspace.interactive.dcc;
    let scrub_step_sec = dcc.scrub_step_sec;
    validate_scrub_step_sec(scrub_step_sec)?;
    let custom_step = (scrub_step_sec - DEFAULT_SCRUB_STEP_SEC).abs() > f64::EPSILON;

    let state = match dcc.session() {
        Some(session) => {
            session.state.validate().map_err(|e| e.to_string())?;
            let is_default_state = session.state == DccStageState::default()
                && !custom_step
                && dcc.last_lookdev_png.is_none()
                && session.usd_inspection.is_none()
                && session.gltf_rig.is_none()
                && session.open_character.is_none();
            if is_default_state {
                return Ok(None);
            }
            let mut state = session.state.clone();
            if state.last_lookdev_output_png.is_none()
                && let Some(png) = &dcc.last_lookdev_png
            {
                state.last_lookdev_output_png = Some(png.to_string_lossy().into_owned());
                state.validate().map_err(|e| e.to_string())?;
            }
            state
        }
        None => {
            if !custom_step && dcc.last_lookdev_png.is_none() {
                return Ok(None);
            }
            let mut state = DccStageState::default();
            if let Some(png) = &dcc.last_lookdev_png {
                state.last_lookdev_output_png = Some(png.to_string_lossy().into_owned());
            }
            state.validate().map_err(|e| e.to_string())?;
            state
        }
    };

    let mut state = state;
    if let Some(path) = destination {
        state.relativize_sources(path).map_err(|e| e.to_string())?;
    }
    Ok(Some(encode(&state, scrub_step_sec)?))
}

/// The stage document with each source path replaced by `target` of it.
pub(super) fn rewrite_sources(
    payload: &str,
    target: impl Fn(&Path) -> Result<String, String>,
) -> Result<String, String> {
    let (mut state, scrub_step_sec) = parse_state(payload)?;
    for path in state.source_paths() {
        *path = target(Path::new(path))?;
    }
    state.validate().map_err(|e| e.to_string())?;
    encode(&state, scrub_step_sec)
}

fn encode(state: &DccStageState, scrub_step_sec: f64) -> Result<String, String> {
    let custom_step = (scrub_step_sec - DEFAULT_SCRUB_STEP_SEC).abs() > f64::EPSILON;
    let mut json = state.to_json_value();
    if custom_step && let JsonValue::Object(ref mut map) = json {
        map.insert(
            "scrub_step_sec".to_owned(),
            JsonValue::Float(scrub_step_sec),
        );
    }
    let encoded =
        to_json_pretty(&json).map_err(|e| format!("DCC stage JSON encode failed: {e}"))?;
    if encoded.len() > MAX_DOC_BYTES {
        return Err(format!(
            "DCC stage document exceeds max size ({} > {MAX_DOC_BYTES} bytes)",
            encoded.len()
        ));
    }
    Ok(encoded)
}

/// Parses, strictly validates, and reconstructs a [`PreparedDccStage`] without mutating app state.
///
/// Rejects empty, oversized, malformed, truncated, duplicate-key, unknown-field, unknown-version,
/// non-finite, out-of-bounds, or invariant-violating payloads with `Err(String)`.
pub fn prepare(payload: &str) -> Result<PreparedDccStage, String> {
    let (state, scrub_step_sec) = parse_state(payload)?;
    let session = DccStageSession::from_state(state).map_err(|e| e.to_string())?;
    Ok(PreparedDccStage {
        session,
        scrub_step_sec,
    })
}

/// Resolve references in the project's folder before any loader can probe
/// them relative to the Studio process. Do not grant missing files a bypass.
pub(super) fn prepare_in(
    payload: &str,
    project_dir: &Path,
    policy: Option<&crate::agent_studio_tools::access::FilePolicy>,
    index: Option<&super::artifact_index::ArtifactIndex>,
) -> Result<PreparedDccStage, String> {
    let (mut state, scrub_step_sec) = parse_state(payload)?;
    state
        .resolve_sources(project_dir)
        .map_err(|e| e.to_string())?;
    if let Some(policy) = policy
        && let Some(output) = &mut state.last_lookdev_output_png
    {
        let path = project_dir.join(&*output);
        policy.check(&path)?;
        *output = path
            .into_os_string()
            .into_string()
            .map_err(|_| "Invalid UTF-8 in DCC asset path")?;
    }
    let session = DccStageSession::restore(state, policy, index.map(|index| (project_dir, index)))
        .map_err(|e| e.to_string())?;
    Ok(PreparedDccStage {
        session,
        scrub_step_sec,
    })
}

/// Validate the embedded stage without loading any of its external assets.
pub(super) fn parse_state(payload: &str) -> Result<(DccStageState, f64), String> {
    if payload.is_empty() {
        return Err("DCC stage payload is empty".into());
    }
    if payload.len() > MAX_DOC_BYTES {
        return Err(format!(
            "DCC stage payload exceeds max size ({} > {MAX_DOC_BYTES} bytes)",
            payload.len()
        ));
    }
    let opts = JsonOptions {
        max_bytes: MAX_DOC_BYTES,
        max_depth: MAX_DOC_JSON_DEPTH,
        reject_duplicate_keys: true,
        overflow_int_to_float: false,
    };
    let val = parse_json_with_options(payload, opts)
        .map_err(|e| format!("DCC stage JSON parse failed: {e}"))?;
    let mut obj = match val {
        JsonValue::Object(map) => map,
        _ => return Err("DCC stage payload must be a JSON object".into()),
    };

    let scrub_step_sec = match obj.remove("scrub_step_sec") {
        None => DEFAULT_SCRUB_STEP_SEC,
        Some(v) => {
            let step = v
                .as_f64()
                .ok_or_else(|| "DCC stage `scrub_step_sec` must be a finite number".to_owned())?;
            validate_scrub_step_sec(step)?;
            step
        }
    };

    let state =
        DccStageState::from_json_value(&JsonValue::Object(obj)).map_err(|e| e.to_string())?;
    Ok((state, scrub_step_sec))
}

/// Infallibly installs a validated [`PreparedDccStage`] into `app.workspace.interactive.dcc`.
pub fn install(app: &mut crate::DesktopStudioApp, prepared: PreparedDccStage) {
    app.workspace.interactive.dcc.scrub_step_sec = prepared.scrub_step_sec;
    app.workspace.interactive.dcc.set_session(prepared.session);
    sync_mesh_descriptor(app);
    app.mark_dcc_stage_saved();
}

/// Resets `app.workspace.interactive.dcc` to its clean uninitialized default state.
pub fn reset(app: &mut crate::DesktopStudioApp) {
    app.workspace.interactive.dcc = DccStudioState::default();
    sync_mesh_descriptor(app);
    app.mark_dcc_stage_saved();
}

fn sync_mesh_descriptor(app: &mut crate::DesktopStudioApp) {
    let bytes = app
        .workspace
        .interactive
        .dcc
        .deterministic_mesh_descriptor_bytes();
    app.workspace
        .interactive
        .paint
        .set_dcc_mesh_descriptor(bytes.clone());
    let db = &mut app.workspace.context.doc.db;
    if db
        .get_by_uri(crate::studio_shell::interactive::MESH)
        .is_some()
    {
        let mut meta = BTreeMap::new();
        meta.insert("studio".to_owned(), "DCC Studio".to_owned());
        meta.insert("node".to_owned(), "4.3".to_owned());
        db.upsert(
            crate::studio_shell::interactive::MESH,
            asset_db::AssetKind::Mesh,
            bytes,
            meta,
        );
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::*;
    use crate::DesktopStudioApp;
    use crate::dcc_stage::{
        DccFootIkSettings, DccIkTarget, DccLookdevCameraState, MAX_DCC_STAGE_IK_TARGETS,
        MAX_LOOKDEV_DIMENSION, MAX_LOOKDEV_SPP, MAX_LOOKDEV_TURNTABLE_FRAMES, UsdBackendKind,
    };
    use crate::project_lifecycle::StudioDoc;

    fn forge_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .expect("host/desktop-studio sits two levels below forge root")
            .to_path_buf()
    }

    fn base_valid_json() -> String {
        let state = DccStageState {
            stage_name: "unit_test_stage".to_owned(),
            scrub_time_sec: 0.25,
            ..Default::default()
        };
        state.to_json_string().expect("serialize base valid state")
    }

    #[test]
    fn capture_returns_none_for_uninitialized_or_unedited_default_stage() {
        let mut app = DesktopStudioApp::new_cpu_preview();
        assert!(app.workspace.interactive.dcc.session().is_none());
        assert_eq!(capture(&app).expect("capture uninitialized"), None);

        // Lazily initializing without editing still produces Ok(None).
        let _ = app.dcc_stage_session().expect("init default session");
        assert!(app.workspace.interactive.dcc.session().is_some());
        assert_eq!(capture(&app).expect("capture unedited default"), None);
    }

    #[test]
    fn roundtrip_preserves_full_dcc_stage_session_and_rehydrates_assets() {
        let root = forge_root();
        let usda = root.join("core/scene/tests/fixtures/usd/transforms.usda");
        let gltf = root.join("domains/model/animation-core/tests/fixtures/rigged_biped.gltf");
        let box_glb = root.join("domains/render/render/tests/fixtures/khronos/Box/Box.glb");

        let mut src = DesktopStudioApp::new_cpu_preview();
        src.dcc_stage_inspect_usd(&usda, Some(UsdBackendKind::PureRust), Some(12.0))
            .expect("inspect USD");
        src.dcc_stage_load_rig_gltf(&gltf)
            .expect("load rigged_biped.gltf");
        src.dcc_stage_load_open_character(&box_glb)
            .expect("load Box.glb");
        src.workspace.interactive.dcc.scrub_step_sec = 0.125;

        {
            let sess = src.dcc_stage_session().expect("session");
            sess.state.stage_name = "iw1b_hero_stage".to_owned();
            sess.set_active_clip("walk").expect("select walk clip");
            sess.state.foot_ik = DccFootIkSettings {
                enabled: true,
                slope_deg: 4.5,
                sole_offset: 0.02,
            };
            sess.state.ik_targets.push(DccIkTarget {
                effector: "foot_l".to_owned(),
                target: [-0.14, 0.22, 0.28],
                pole: [0.0, 0.2, 1.0],
                enabled: true,
            });
            sess.state.lookdev = DccLookdevCameraState {
                resolution: [320, 240],
                spp: 6,
                turntable_frames: 8,
                turntable_yaw_deg: 35.0,
                elevation_deg: 16.0,
                distance_scale: 1.75,
                focal_length_mm: 65.0,
                lighting_preset: "warm_key_cool_fill".to_owned(),
            };
            sess.state.last_lookdev_output_png = Some("turnaround/frame_000.png".to_owned());
        }
        src.dcc_stage_scrub_pose(0.35).expect("scrub pose");

        let orig_state = src
            .workspace
            .interactive
            .dcc
            .session()
            .expect("orig session")
            .state
            .clone();
        let orig_pose = src
            .workspace
            .interactive
            .dcc
            .session()
            .expect("orig session")
            .last_pose
            .clone()
            .expect("orig pose");
        let orig_desc = src
            .workspace
            .interactive
            .dcc
            .deterministic_mesh_descriptor_bytes();

        let payload = capture(&src)
            .expect("capture edited DCC stage")
            .expect("edited stage must produce payload");
        assert!(payload.contains("\"iw1b_hero_stage\""));
        assert!(payload.contains("\"scrub_step_sec\""));

        let prepared = prepare(&payload).expect("prepare captured payload");
        assert_eq!(prepared.state(), &orig_state);
        assert!((prepared.scrub_step_sec() - 0.125).abs() < 1e-12);

        let mut dst = DesktopStudioApp::new_cpu_preview();
        install(&mut dst, prepared);

        let restored = dst
            .workspace
            .interactive
            .dcc
            .session()
            .expect("restored session");
        assert_eq!(restored.state, orig_state);
        assert!((dst.workspace.interactive.dcc.scrub_step_sec - 0.125).abs() < 1e-12);
        assert_eq!(
            dst.workspace
                .interactive
                .dcc
                .last_lookdev_png
                .as_deref()
                .and_then(Path::to_str),
            Some("turnaround/frame_000.png")
        );
        assert!(restored.usd_inspection.is_some());
        assert!(restored.gltf_rig.is_some());
        assert!(restored.open_character.is_some());
        assert!(restored.character_summary.is_some());
        let restored_pose = restored.last_pose.as_ref().expect("restored pose");
        assert!(
            orig_pose.max_vertex_delta(restored_pose) < 1e-5,
            "restored DQS pose must match original vertices"
        );
        assert_eq!(
            dst.workspace
                .interactive
                .dcc
                .deterministic_mesh_descriptor_bytes(),
            orig_desc
        );
        assert!(!dst.dirty_documents().contains(&StudioDoc::DccStage));

        // Reset restores clean default state.
        reset(&mut dst);
        assert!(dst.workspace.interactive.dcc.session().is_none());
        assert_eq!(capture(&dst).expect("capture after reset"), None);
    }

    #[test]
    fn default_scrub_step_emits_pure_dcc_stage_state_json_and_preserves_missing_paths() {
        let mut src = DesktopStudioApp::new_cpu_preview();
        {
            let sess = src.dcc_stage_session().expect("session");
            sess.state.stage_name = "portable_stage".to_owned();
            sess.state.usd_stage_path = Some("/nonexistent/portable/scene.usda".to_owned());
            sess.state.usd_backend_preference = Some(UsdBackendKind::PureRust);
            sess.state.usd_active_backend = Some(UsdBackendKind::PureRust);
            sess.state.rig_asset_path = Some("/nonexistent/portable/hero.gltf".to_owned());
            sess.state.character_asset_path = Some("/nonexistent/portable/hero.vrm".to_owned());
            sess.state.use_procedural_character_fallback = true;
            sess.state.foot_ik.enabled = false;
        }
        src.dcc_stage_scrub_pose(0.4).expect("scrub");

        let payload = capture(&src)
            .expect("capture portable stage")
            .expect("payload");
        // Pure DccStageState JSON when scrub_step_sec is default.
        let parsed_state =
            DccStageState::from_json_string(&payload).expect("pure DccStageState JSON");
        assert_eq!(parsed_state.stage_name, "portable_stage");

        let prepared = prepare(&payload).expect("prepare with missing external files");
        assert_eq!(prepared.state(), &parsed_state);
        assert!(prepared.session().last_pose.is_some());
    }

    #[test]
    fn prepare_rejects_corrupt_truncated_oversized_and_invalid_payloads() {
        let valid = base_valid_json();

        // Empty, non-JSON, non-object, trailing garbage.
        for bad in [
            "",
            "   \n\t ",
            "doc=fake 3\nabc",
            "{not valid json",
            "[]",
            "null",
            "42",
            "\"dcc_stage\"",
            &format!("{valid} trailing"),
            &format!("{valid}{valid}"),
        ] {
            assert!(
                prepare(bad).is_err(),
                "expected malformed payload to be rejected: {bad:?}"
            );
        }

        // Truncated prefixes across the valid JSON payload.
        for cut in [1, 8, valid.len() / 3, valid.len() / 2, valid.len() - 1] {
            assert!(
                prepare(&valid[..cut]).is_err(),
                "expected truncated JSON (len={cut}) to be rejected"
            );
        }

        // Oversized payload (> MAX_DOC_BYTES).
        let oversized = " ".repeat(MAX_DOC_BYTES + 1);
        let err = prepare(&oversized).expect_err("oversized payload must fail");
        assert!(err.contains("exceeds max size"), "unexpected error: {err}");

        // Duplicate JSON keys.
        let dup = valid.replacen(
            "\"schema_version\": 1,",
            "\"schema_version\": 1,\n  \"schema_version\": 1,",
            1,
        );
        assert!(prepare(&dup).is_err(), "duplicate keys must be rejected");

        // Unknown fields at root and nested objects.
        let unknown_root = valid.replacen(
            "\"schema_version\": 1,",
            "\"schema_version\": 1,\n  \"extra_root_key\": true,",
            1,
        );
        assert!(
            prepare(&unknown_root).is_err(),
            "unknown root key must fail"
        );
        let unknown_lookdev =
            valid.replacen("\"spp\": 8,", "\"spp\": 8,\n    \"bogus_opt\": 1,", 1);
        assert!(
            prepare(&unknown_lookdev).is_err(),
            "unknown lookdev key must fail"
        );

        // Wrong schema versions, NaN/Inf, out-of-bounds, and invalid invariants.
        let huge_width = format!("\"resolution\": [{}, 512]", MAX_LOOKDEV_DIMENSION + 1);
        let huge_spp = format!("\"spp\": {}", MAX_LOOKDEV_SPP + 1);
        let huge_frames = format!("\"turntable_frames\": {}", MAX_LOOKDEV_TURNTABLE_FRAMES + 1);
        let mutated_cases: &[(&str, &str, &str)] = &[
            (
                "version_0",
                "\"schema_version\": 1",
                "\"schema_version\": 0",
            ),
            (
                "version_2",
                "\"schema_version\": 1",
                "\"schema_version\": 2",
            ),
            (
                "version_str",
                "\"schema_version\": 1",
                "\"schema_version\": \"1\"",
            ),
            (
                "nan_scrub",
                "\"scrub_time_sec\": 0.25",
                "\"scrub_time_sec\": NaN",
            ),
            (
                "inf_scrub",
                "\"scrub_time_sec\": 0.25",
                "\"scrub_time_sec\": Infinity",
            ),
            (
                "neg_scrub",
                "\"scrub_time_sec\": 0.25",
                "\"scrub_time_sec\": -0.5",
            ),
            (
                "zero_clip_dur",
                "\"clip_duration_sec\": 1.0",
                "\"clip_duration_sec\": 0.0",
            ),
            (
                "huge_width",
                "\"resolution\": [\n      512,\n      512\n    ]",
                huge_width.as_str(),
            ),
            (
                "zero_height",
                "\"resolution\": [\n      512,\n      512\n    ]",
                "\"resolution\": [512, 0]",
            ),
            ("huge_spp", "\"spp\": 8", huge_spp.as_str()),
            (
                "huge_frames",
                "\"turntable_frames\": 4",
                huge_frames.as_str(),
            ),
            (
                "bad_elevation",
                "\"elevation_deg\": 12.0",
                "\"elevation_deg\": 95.0",
            ),
            (
                "zero_distance",
                "\"distance_scale\": 1.0",
                "\"distance_scale\": 0.0",
            ),
            (
                "zero_focal",
                "\"focal_length_mm\": 50.0",
                "\"focal_length_mm\": 0.0",
            ),
            ("bad_slope", "\"slope_deg\": 0.0", "\"slope_deg\": 90.0"),
            (
                "empty_stage_name",
                "\"stage_name\": \"unit_test_stage\"",
                "\"stage_name\": \"   \"",
            ),
            (
                "nul_stage_name",
                "\"stage_name\": \"unit_test_stage\"",
                "\"stage_name\": \"bad\\u0000name\"",
            ),
            (
                "bad_backend",
                "\"usd_backend_preference\": null",
                "\"usd_backend_preference\": \"UnknownBackend\"",
            ),
            (
                "active_without_path",
                "\"usd_active_backend\": null",
                "\"usd_active_backend\": \"PureRust\"",
            ),
            (
                "bad_scrub_step_zero",
                "\"schema_version\": 1,",
                "\"schema_version\": 1,\n  \"scrub_step_sec\": 0.0,",
            ),
            (
                "bad_scrub_step_neg",
                "\"schema_version\": 1,",
                "\"schema_version\": 1,\n  \"scrub_step_sec\": -0.25,",
            ),
            (
                "bad_scrub_step_null",
                "\"schema_version\": 1,",
                "\"schema_version\": 1,\n  \"scrub_step_sec\": null,",
            ),
        ];

        for &(label, needle, replacement) in mutated_cases {
            assert!(
                valid.contains(needle),
                "{label}: needle `{needle}` not found in base JSON"
            );
            let bad = valid.replacen(needle, replacement, 1);
            assert!(
                prepare(&bad).is_err(),
                "expected case `{label}` to be rejected"
            );
        }

        // Excessive IK target count (> MAX_DCC_STAGE_IK_TARGETS).
        let target_json =
            r#"{"effector":"foot_l","target":[0.0,0.2,0.1],"pole":[0.0,0.0,1.0],"enabled":true}"#;
        let many_targets = vec![target_json; MAX_DCC_STAGE_IK_TARGETS + 1].join(",");
        let too_many = valid.replacen(
            "\"ik_targets\": []",
            &format!("\"ik_targets\": [{many_targets}]"),
            1,
        );
        assert!(
            prepare(&too_many).is_err(),
            "excessive ik_targets count must be rejected"
        );
    }

    #[test]
    fn capture_fails_closed_on_invalid_in_memory_state() {
        let mut app = DesktopStudioApp::new_cpu_preview();
        app.workspace.interactive.dcc.scrub_step_sec = f64::NAN;
        assert!(capture(&app).is_err());

        app.workspace.interactive.dcc.scrub_step_sec = 0.25;
        {
            let sess = app.dcc_stage_session().expect("session");
            sess.state.scrub_time_sec = f64::INFINITY;
        }
        assert!(capture(&app).is_err());
    }
}
