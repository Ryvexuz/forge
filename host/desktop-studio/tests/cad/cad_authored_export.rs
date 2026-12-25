//! Reopen the part exported by the existing Studio control with OCCT.
//! Read actual dimensions in millimetres, independent of the status or UI.
use crate::scratch;

use brep_kernel::occt_native::{OcctMassProps, OcctShape};
use desktop_studio::{
    DesktopStudioApp,
    cad_workspace::OcctBrepPreset,
    path_requests::{AuthoringPathKind, PathRequestOutcome},
};
use std::{
    fs,
    path::{Path, PathBuf},
};

struct Folder(PathBuf);
impl Folder {
    fn new() -> Self {
        Self(scratch::create_dir(
            env!("CARGO_TARGET_TMPDIR"),
            "cad authored step",
        ))
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const STEP: AuthoringPathKind = AuthoringPathKind::ExportCadPartStep;

fn export_part(app: &mut DesktopStudioApp, path: &Path) -> OcctMassProps {
    let part = app.cad_workspace().unwrap();
    let name = part.part_id().to_owned();
    let digest = part.state_digest().unwrap();
    let history = (part.can_undo(), part.can_redo());
    let shape = part.counts().unwrap();
    let dirty = app.dirty_documents();
    let index = app.artifact_index().unwrap();
    let selected = app.workspace.context.selected_uri.clone();
    let prior = app.workspace.context.doc.db.clone();
    let parts = app.workspace.context.doc.snapshot_parts();
    app.open_path_request(STEP, path.display().to_string());
    assert_eq!(
        app.submit_path_request().unwrap(),
        PathRequestOutcome::Completed {
            kind: STEP.into(),
            path: path.to_path_buf(),
            overwrote_existing: false,
        }
    );
    assert_eq!(app.last_step_export_path.as_deref(), Some(path));

    let text = fs::read_to_string(path).unwrap();
    assert!(text.contains("AUTOMOTIVE_DESIGN"));
    assert!(text.contains("SI_UNIT(.MILLI.,.METRE.)"));
    assert!(text.contains(&format!("MANIFOLD_SOLID_BREP('{name}'")));
    let reopened = OcctShape::from_step_file(path, true).unwrap();
    assert_eq!(reopened.file_unit, "millimetre");
    assert_eq!(reopened.root_count, 1);
    assert!(reopened.shape.is_valid().unwrap());
    let topology = reopened.shape.counts().unwrap();
    assert_eq!(topology.solids, 1);
    assert!(topology.is_closed_solid);
    assert_eq!(topology, shape);
    assert_eq!(
        app.mode_status,
        format!("STEP {name} ({}B, {} faces)", text.len(), topology.faces)
    );

    // Part STEP is a copy. The separate panel-preset route publishes DB
    // records. It must not take over the active part or its undo stack.
    let part = app.cad_workspace().unwrap();
    assert_eq!(part.state_digest().unwrap(), digest);
    assert_eq!((part.can_undo(), part.can_redo()), history);
    assert_eq!(app.dirty_documents(), dirty);
    assert_eq!(app.artifact_index().unwrap(), index);
    assert_eq!(app.workspace.context.selected_uri, selected);
    assert!(app.workspace.context.doc.db.records().eq(prior.records()));
    assert!(app.workspace.context.doc.snapshot_parts() == parts);
    reopened.shape.mass_properties().unwrap()
}

fn extents(props: &OcctMassProps, mm: [f64; 3]) {
    for (axis, expected) in mm.into_iter().enumerate() {
        let observed = props.bbox_max[axis] - props.bbox_min[axis];
        assert!(
            (observed - expected).abs() < 1e-4,
            "axis {axis}: {observed} vs {expected} mm"
        );
    }
}

#[test]
fn reopen_chamfered_geometry_after_edit_undo_redo_and_reload() {
    let folder = Folder::new();
    let mut app = DesktopStudioApp::new_cpu_preview();
    // The panel is metres in Y-up. Use exactly representable numbers so
    // conversion to the solid's millimetres in Z-up is unambiguous.
    app.workspace.interactive.cad.dims_m = [0.125, 0.03125, 0.0625];
    app.workspace.interactive.cad.fillet_r_m = 0.00390625;
    app.create_cad_part(OcctBrepPreset::ChamferedBlock).unwrap();
    let original = 31.25;
    let changed = 52.875;
    let check = |app: &mut DesktopStudioApp, file: &str, height: f64| {
        let result = export_part(app, &folder.0.join(file));
        extents(&result, [125., 62.5, height]);
        // Four straight chamfers remove four equal triangular prisms.
        let expected = (125. * 62.5 - 2. * 3.90625_f64.powi(2)) * height;
        assert!(
            (result.volume_mm3 - expected).abs() < 1e-4,
            "reopened {} vs {expected} mm3",
            result.volume_mm3
        );
    };
    check(&mut app, "before.step", original);
    app.edit_cad_part_dimension("h", changed).unwrap();
    check(&mut app, "new height.stp", changed);
    app.undo_cad_part().unwrap();
    check(&mut app, "undo.step", original);
    app.redo_cad_part().unwrap();
    check(&mut app, "redo.STEP", changed);

    let project = folder.0.join("changed.bssession");
    app.save_project_as(&project).unwrap();
    let mut reopened = DesktopStudioApp::new_cpu_preview();
    reopened.open_project(&project).unwrap();
    check(&mut reopened, "restored.step", changed);
    reopened.undo_cad_part().unwrap();
    check(&mut reopened, "restored undo.step", original);
}

#[test]
fn filleted_part_stays_distinct_from_panel_preset_and_confirmed_overwrite() {
    let folder = Folder::new();
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.create_cad_part(OcctBrepPreset::FilletedLBracket)
        .unwrap();
    app.edit_cad_part_dimension("d", 60.).unwrap();
    let live = app.cad_workspace().unwrap();
    let mass = live.mass_properties().unwrap();
    let digest = live.state_digest().unwrap();

    // Export a different solid through the existing panel-preset route.
    app.workspace.interactive.cad.solid_kind_idx = 2;
    let preset = folder.0.join("panel.step");
    let (_, panel) = app.export_cad_step_to_path(&preset).unwrap();
    assert_eq!(fs::read_to_string(&preset).unwrap(), panel);
    assert!(!panel.contains("occt_filleted_bracket"));
    assert_eq!(app.cad_workspace().unwrap().state_digest().unwrap(), digest);
    let uri = app.workspace.context.selected_uri.as_deref().unwrap();
    assert!(uri.starts_with("cad://exports/"));
    assert_eq!(
        app.workspace
            .context
            .doc
            .db
            .get_by_uri(uri)
            .unwrap()
            .payload
            .as_slice(),
        panel.as_bytes()
    );

    let path = folder.0.join("authored.step");
    let exported = export_part(&mut app, &path);
    assert!(
        fs::read_to_string(&path)
            .unwrap()
            .contains("CYLINDRICAL_SURFACE(")
    );
    assert!((exported.volume_mm3 - mass.volume_mm3).abs() < 1e-6 * mass.volume_mm3);
    assert!((exported.bbox_max[1] - exported.bbox_min[1] - 60.).abs() < 1e-4);

    // Only explicit prompt confirmation can replace an incumbent.
    let old = fs::read(&path).unwrap();
    app.edit_cad_part_dimension("d", 90.).unwrap();
    app.open_path_request(STEP, path.display().to_string());
    assert_eq!(
        app.submit_path_request().unwrap(),
        PathRequestOutcome::NeedsOverwriteConfirmation {
            kind: STEP.into(),
            path: path.clone()
        }
    );
    assert_eq!(fs::read(&path).unwrap(), old);
    assert_eq!(app.confirm_path_overwrite().unwrap(), path);
    let now = OcctShape::from_step_file(&path, true)
        .unwrap()
        .shape
        .mass_properties()
        .unwrap();
    assert!((now.bbox_max[1] - now.bbox_min[1] - 90.).abs() < 1e-4);
    assert!((now.volume_mm3 - 1.5 * mass.volume_mm3).abs() < 1e-6 * mass.volume_mm3);
    assert_eq!(fs::read_to_string(preset).unwrap(), panel);
}
