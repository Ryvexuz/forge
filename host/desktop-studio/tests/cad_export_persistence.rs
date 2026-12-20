//! End-to-end persistence tests for CAD studio's OCCT STEP export action.
//!
//! Verifies that invoking `DesktopStudioApp::export_occt_brep_step_to_scratch`
//! installs the matching live `CadWorkspace` on the session so the exported
//! CAD part (part_id, geometry/STEP export, and metrics) survives save/reopen
//! across `.bssession` files, and that re-exporting a different preset or
//! updated parameter replaces the persisted workspace cleanly.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use desktop_studio::DesktopStudioApp;
use desktop_studio::cad_workspace::OcctBrepPreset;
use desktop_studio::studio_shell::StudioId;
use desktop_studio::StudioSessionData;

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!(
            "broadsword_cad_export_persistence_{label}_{}_{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CadMetrics {
    last_step_bytes: usize,
    last_step_face_count: usize,
    last_vert_count: usize,
    last_tri_count: usize,
}

fn capture_metrics(app: &DesktopStudioApp) -> CadMetrics {
    let cad = &app.workspace.interactive.cad;
    CadMetrics {
        last_step_bytes: cad.last_step_bytes,
        last_step_face_count: cad.last_step_face_count,
        last_vert_count: cad.last_vert_count,
        last_tri_count: cad.last_tri_count,
    }
}

fn export_or_skip_no_occt(
    app: &mut DesktopStudioApp,
    preset: OcctBrepPreset,
) -> Option<(PathBuf, String)> {
    match app.export_occt_brep_step_to_scratch(preset) {
        Ok(exported) => Some(exported),
        Err(err) if err.contains("libocct_c_bridge") => {
            eprintln!(
                "cad_export_persistence: skipping ({}) — native OCCT bridge not installed",
                preset.name()
            );
            None
        }
        Err(err) => panic!(
            "export_occt_brep_step_to_scratch({}) failed unexpectedly: {err}",
            preset.name()
        ),
    }
}

fn save_and_reopen(temp_dir: &Path, filename: &str, app: DesktopStudioApp) -> DesktopStudioApp {
    let session_path = temp_dir.join(filename);
    app.save_session_to_path(&session_path)
        .unwrap_or_else(|e| panic!("save_session_to_path({}) failed: {e}", session_path.display()));
    drop(app);

    let raw = fs::read_to_string(&session_path).expect("read saved .bssession");
    assert!(!raw.is_empty(), "saved session file must not be empty");
    StudioSessionData::from_text(&raw).expect("saved session must pass validation");

    let mut reopened = DesktopStudioApp::new_cpu_preview();
    reopened
        .load_session_from_path(&session_path)
        .unwrap_or_else(|e| panic!("load_session_from_path({}) failed: {e}", session_path.display()));
    assert_eq!(reopened.active_studio, StudioId::Cad);
    reopened
}

fn assert_mass_props_close(
    label: &str,
    got_vol: f64,
    exp_vol: f64,
    got_min: [f64; 3],
    exp_min: [f64; 3],
    got_max: [f64; 3],
    exp_max: [f64; 3],
) {
    let rel_err = (got_vol - exp_vol).abs() / exp_vol.abs().max(1.0);
    assert!(
        rel_err < 1e-6,
        "{label}: volume mismatch (got {got_vol:.6} mm^3, expected {exp_vol:.6} mm^3, rel={rel_err:.3e})"
    );
    for axis in 0..3 {
        assert!(
            (got_min[axis] - exp_min[axis]).abs() < 1e-4
                && (got_max[axis] - exp_max[axis]).abs() < 1e-4,
            "{label}: bbox[{axis}] mismatch (got [{:.5}, {:.5}], expected [{:.5}, {:.5}])",
            got_min[axis],
            got_max[axis],
            exp_min[axis],
            exp_max[axis]
        );
    }
}

#[test]
fn occt_step_export_installs_and_persists_cad_workspace() {
    let temp = TempDirGuard::new("initial");
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::Cad);
    assert!(
        app.cad_workspace().is_none(),
        "fresh session must start without an installed OCCT CadWorkspace"
    );

    let preset = OcctBrepPreset::BossFlangedPlate;
    let Some((out_path, step_text)) = export_or_skip_no_occt(&mut app, preset) else {
        return;
    };

    assert!(out_path.is_file(), "exported STEP file must exist on disk");
    assert!(step_text.contains("ISO-10303-21"));
    assert!(step_text.contains(&format!("MANIFOLD_SOLID_BREP('{}'", preset.name())));

    let ws = app
        .cad_workspace()
        .expect("export_occt_brep_step_to_scratch must install CadWorkspace");
    assert_eq!(ws.part_id(), preset.name());
    assert_eq!(ws.preset(), Some(preset));

    let live_step = ws.export_step_ap214().expect("export STEP from installed ws");
    let metrics = capture_metrics(&app);
    assert_eq!(metrics.last_step_bytes, step_text.len());
    assert_eq!(
        metrics.last_step_bytes,
        live_step.step_bytes.len(),
        "cad.last_step_bytes must match installed CadWorkspace STEP export"
    );
    assert!(metrics.last_step_face_count > 0);
    assert!(metrics.last_vert_count > 0);
    assert!(metrics.last_tri_count > 0);
    assert_eq!(metrics.last_step_face_count, live_step.counts.faces as usize);

    let expected_digest = ws.state_digest().expect("state digest");
    let expected_counts = live_step.counts;
    let expected_mass = live_step.mass_props;
    let expected_step_len = step_text.len();

    let reopened = save_and_reopen(temp.path(), "cad_export.bssession", app);

    let restored = reopened
        .cad_workspace()
        .expect("exported OCCT CadWorkspace must survive save/reopen");
    assert_eq!(restored.part_id(), preset.name());
    assert_eq!(restored.preset(), Some(preset));
    assert_eq!(
        restored.state_digest().expect("restored digest"),
        expected_digest,
        "restored CadWorkspace state digest mismatch"
    );

    let restored_step = restored
        .export_step_ap214()
        .expect("re-export STEP from restored CadWorkspace");
    assert!(
        restored_step
            .step_text
            .contains(&format!("MANIFOLD_SOLID_BREP('{}'", preset.name()))
    );
    assert_eq!(restored_step.counts, expected_counts);
    assert_eq!(restored_step.step_bytes.len(), expected_step_len);
    assert_mass_props_close(
        "initial reopen",
        restored_step.mass_props.volume_mm3,
        expected_mass.volume_mm3,
        restored_step.mass_props.bbox_min,
        expected_mass.bbox_min,
        restored_step.mass_props.bbox_max,
        expected_mass.bbox_max,
    );

    assert_eq!(capture_metrics(&reopened), metrics);
}

#[test]
fn occt_step_reexport_different_preset_updates_persisted_workspace() {
    let temp = TempDirGuard::new("preset_update");
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::Cad);

    let first = OcctBrepPreset::BossFlangedPlate;
    let Some((_, first_step_text)) = export_or_skip_no_occt(&mut app, first) else {
        return;
    };
    let first_digest = app
        .cad_workspace()
        .expect("first CadWorkspace installed")
        .state_digest()
        .expect("first digest");
    assert_eq!(app.workspace.interactive.cad.last_step_bytes, first_step_text.len());

    let mut reopened_first = save_and_reopen(temp.path(), "cad_preset_update.bssession", app);
    assert_eq!(
        reopened_first
            .cad_workspace()
            .expect("first CadWorkspace restored")
            .part_id(),
        first.name()
    );

    let second = OcctBrepPreset::ChamferedBlock;
    let (_, second_step_text) = export_or_skip_no_occt(&mut reopened_first, second)
        .expect("OCCT must remain available for second preset export");
    let second_ws = reopened_first
        .cad_workspace()
        .expect("second CadWorkspace installed");
    assert_eq!(second_ws.part_id(), second.name());
    assert_eq!(second_ws.preset(), Some(second));
    let second_digest = second_ws.state_digest().expect("second digest");
    assert_ne!(second_digest, first_digest);

    let second_step = second_ws
        .export_step_ap214()
        .expect("export STEP from second ws");
    let second_metrics = capture_metrics(&reopened_first);
    assert_eq!(second_metrics.last_step_bytes, second_step_text.len());
    assert_eq!(second_metrics.last_step_bytes, second_step.step_bytes.len());

    let reopened_second =
        save_and_reopen(temp.path(), "cad_preset_update.bssession", reopened_first);
    let restored = reopened_second
        .cad_workspace()
        .expect("updated CadWorkspace must survive save/reopen");
    assert_eq!(restored.part_id(), second.name());
    assert_eq!(restored.preset(), Some(second));
    assert_eq!(
        restored.state_digest().expect("restored second digest"),
        second_digest
    );

    let restored_step = restored
        .export_step_ap214()
        .expect("export STEP from restored second ws");
    assert!(
        restored_step
            .step_text
            .contains(&format!("MANIFOLD_SOLID_BREP('{}'", second.name()))
    );
    assert_eq!(restored_step.counts, second_step.counts);
    assert_eq!(restored_step.step_bytes.len(), second_step_text.len());
    assert_mass_props_close(
        "preset update reopen",
        restored_step.mass_props.volume_mm3,
        second_step.mass_props.volume_mm3,
        restored_step.mass_props.bbox_min,
        second_step.mass_props.bbox_min,
        restored_step.mass_props.bbox_max,
        second_step.mass_props.bbox_max,
    );
    assert_eq!(capture_metrics(&reopened_second), second_metrics);
}

#[test]
fn occt_step_reexport_updated_parameter_updates_persisted_workspace() {
    let temp = TempDirGuard::new("param_update");
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::Cad);

    let preset = OcctBrepPreset::BossFlangedPlate;
    let Some((_, _initial_step)) = export_or_skip_no_occt(&mut app, preset) else {
        return;
    };
    let initial_ws = app.cad_workspace().expect("initial CadWorkspace installed");
    let initial_digest = initial_ws.state_digest().expect("initial digest");
    let initial_mass = initial_ws
        .export_step_ap214()
        .expect("initial STEP")
        .mass_props;

    // Update a driving dimension (width: 240mm -> 280mm) and re-export the same preset.
    let updated_dims = [0.28_f32, 0.14_f32, 0.08_f32];
    app.workspace.interactive.cad.dims_m = updated_dims;

    let (_, updated_step_text) = export_or_skip_no_occt(&mut app, preset)
        .expect("OCCT must remain available for updated parameter export");
    let updated_ws = app.cad_workspace().expect("updated CadWorkspace installed");
    let updated_digest = updated_ws.state_digest().expect("updated digest");
    assert_ne!(
        updated_digest, initial_digest,
        "re-exporting with modified dimensions must update installed CadWorkspace"
    );

    let updated_step = updated_ws
        .export_step_ap214()
        .expect("export STEP from updated ws");
    assert!(
        updated_step.mass_props.volume_mm3 > initial_mass.volume_mm3,
        "wider part must have strictly larger volume ({} vs {})",
        updated_step.mass_props.volume_mm3,
        initial_mass.volume_mm3
    );
    let updated_metrics = capture_metrics(&app);
    assert_eq!(updated_metrics.last_step_bytes, updated_step_text.len());
    assert_eq!(updated_metrics.last_step_bytes, updated_step.step_bytes.len());

    let reopened = save_and_reopen(temp.path(), "cad_param_update.bssession", app);
    assert_eq!(reopened.workspace.interactive.cad.dims_m, updated_dims);

    let restored = reopened
        .cad_workspace()
        .expect("updated CadWorkspace must survive save/reopen");
    assert_eq!(restored.part_id(), preset.name());
    assert_eq!(restored.preset(), Some(preset));
    assert_eq!(
        restored.state_digest().expect("restored updated digest"),
        updated_digest
    );

    let restored_step = restored
        .export_step_ap214()
        .expect("export STEP from restored updated ws");
    assert_eq!(restored_step.counts, updated_step.counts);
    assert_eq!(restored_step.step_bytes.len(), updated_step_text.len());
    assert_mass_props_close(
        "parameter update reopen",
        restored_step.mass_props.volume_mm3,
        updated_step.mass_props.volume_mm3,
        restored_step.mass_props.bbox_min,
        updated_step.mass_props.bbox_min,
        restored_step.mass_props.bbox_max,
        updated_step.mass_props.bbox_max,
    );
    assert_eq!(capture_metrics(&reopened), updated_metrics);
}
