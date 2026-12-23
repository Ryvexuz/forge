//! CAD publication must keep visible state, physical revisions and files together.

mod scratch;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use asset_db::{AssetId, AssetRecord};
use brep_kernel::occt_native::OcctShape;
use brep_kernel::step::import_step_solid;
use desktop_studio::DesktopStudioApp;
use desktop_studio::cad_workspace::{
    CamPlanMode, OcctBrepPreset, StlExportOptions, is_occt_available, parse_binary_stl_metrics,
};
use desktop_studio::capability_pipeline::default_brep_config;
use desktop_studio::modes_ui::resolve_scratch_file;
use desktop_studio::studio_shell::{StudioId, StudioMode};
use live_link::PhysicalAssetRecord;

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        Self(scratch::create_dir(
            env!("CARGO_TARGET_TMPDIR"),
            "preset-commit",
        ))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// Scratch exporters derive their path from the environment. Keep the override
// local to a child process so parallel tests cannot alter one another's files.
fn with_scratch(test: impl FnOnce(&Path)) {
    const CHILD: &str = "FORGE_TEST_PRESET_COMMIT_DIR";
    if let Some(path) = std::env::var_os(CHILD) {
        let path = PathBuf::from(path);
        assert_eq!(resolve_scratch_file(""), path);
        return test(&path);
    }
    let scratch = Scratch::new();
    let thread = std::thread::current();
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", thread.name().unwrap(), "--nocapture"])
        .env(CHILD, &scratch.0)
        .env("FORGE_SCRATCH_DIR", &scratch.0)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{stdout}\n{stderr}"
    );
}

#[derive(PartialEq)]
struct State {
    records: BTreeMap<String, (AssetRecord, Vec<AssetId>)>,
    parts: BTreeMap<String, PhysicalAssetRecord>,
    cad: String,
    open_part: Option<String>,
    uri: Option<String>,
    step: Option<PathBuf>,
    mode: StudioMode,
    switches: Vec<StudioMode>,
    status: String,
}

fn state(app: &DesktopStudioApp) -> State {
    let ctx = &app.workspace.context;
    let db = &ctx.doc.db;
    State {
        records: db
            .records()
            .map(|r| (r.uri.clone(), (r.clone(), db.dependencies(r.id))))
            .collect(),
        parts: ctx.doc.snapshot_parts(),
        cad: format!("{:?}", app.workspace.interactive.cad),
        open_part: app.active_cad_part().map(|part| part.part_id().to_string()),
        uri: ctx.selected_uri.clone(),
        step: app.last_step_export_path.clone(),
        mode: app.workspace.active_mode,
        switches: app.workspace.switch_history.clone(),
        status: app.mode_status.clone(),
    }
}

fn studio() -> DesktopStudioApp {
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::Cad);
    app
}

fn verify_nc(text: &str) {
    let nc = cam::parse_gcode_rs274(text).unwrap();
    assert!(nc.metric_mm && nc.absolute_mode && nc.has_program_end);
    assert!(!nc.moves.is_empty());
}

#[test]
fn late_preset_write_failure_keeps_the_previous_revision_and_current_edits() {
    let dir = Scratch::new();
    let mut app = studio();
    let step = dir.0.join("previous.step");
    let nc = dir.0.join("previous.nc");
    let stl = dir.0.join("previous.stl");
    app.export_cad_step_to_path(&step).unwrap();
    app.export_cad_gcode_to_path(&nc).unwrap();
    app.export_cad_stl_to_path(&stl).unwrap();
    let old = [&step, &nc, &stl].map(|p| fs::read(p).unwrap());

    app.workspace.interactive.cad.dims_m[0] += 0.035;
    app.select_studio(StudioId::Dcc);
    let before = state(&app);
    assert!(!before.parts.is_empty());
    // A normal parent and a valid sibling temp file. Only the rename to
    // this overlong final component fails on Windows and Linux.
    for ext in ["step", "nc", "stl"] {
        let bad = dir.0.join(format!("{}.{}", "x".repeat(300), ext));
        let error = match ext {
            "step" => app.export_cad_step_to_path(&bad).unwrap_err(),
            "nc" => app.export_cad_gcode_to_path(&bad).unwrap_err(),
            _ => app.export_cad_stl_to_path(&bad).unwrap_err(),
        };
        assert!(error.contains("Failed to write"), "{ext}: {error}");
        assert!(state(&app) == before, "rejected {ext} changed Studio state");
        assert!([&step, &nc, &stl].map(|p| fs::read(p).unwrap()) == old);
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 3);
    }

    app.select_studio(StudioId::Cad);
    let (_, text) = app.export_cad_step_to_path(&step).unwrap();
    assert_eq!(fs::read_to_string(&step).unwrap(), text);
    let shape = import_step_solid(&text, &default_brep_config().unwrap()).unwrap();
    assert_eq!(
        shape.solid.faces().len(),
        app.workspace.interactive.cad.last_step_face_count
    );
    let (_, code) = app.export_cad_gcode_to_path(&nc).unwrap();
    assert_eq!(fs::read_to_string(&nc).unwrap(), code);
    verify_nc(&code);
    app.export_cad_stl_to_path(&stl).unwrap();
    let triangles = parse_binary_stl_metrics(&fs::read(&stl).unwrap())
        .unwrap()
        .0;
    assert_eq!(triangles, app.workspace.interactive.cad.last_tri_count);
    assert_ne!(state(&app).parts, before.parts);
}

#[test]
fn scratch_step_does_not_change_the_selection_on_a_directory_conflict() {
    with_scratch(|dir| {
        let mut app = studio();
        let path = dir.join(format!(
            "{}.step",
            app.workspace.interactive.cad.solid_name()
        ));
        fs::create_dir(&path).unwrap();
        fs::write(path.join("keep"), "personal").unwrap();
        let before = state(&app);
        let error = app.export_cad_step_to_scratch().unwrap_err();
        assert!(error.contains(".step"), "{error}");
        assert!(
            state(&app) == before,
            "failed scratch STEP changed the document"
        );
        assert_eq!(fs::read(path.join("keep")).unwrap(), b"personal");
        fs::rename(&path, dir.join("foreign")).unwrap();
        let (written, text) = app.export_cad_step_to_scratch().unwrap();
        assert_eq!(written, path);
        assert_eq!(fs::read_to_string(written).unwrap(), text);
    });
}

const PRESET: OcctBrepPreset = OcctBrepPreset::ChamferedBlock;

#[test]
fn occt_individual_exports_leave_no_records_when_the_output_is_blocked() {
    with_scratch(|dir| {
        let mut app = studio();
        for ext in ["step", "stl", "dxf", "nc"] {
            let file = format!("{}.{ext}", PRESET.name());
            let target = dir.join(&file);
            fs::create_dir(&target).unwrap();
            fs::write(target.join("unrelated"), "keep").unwrap();
            let before = state(&app);
            let error = match ext {
                "step" => app.export_occt_brep_step_to_scratch(PRESET).unwrap_err(),
                "stl" => app
                    .export_occt_brep_stl_to_scratch(PRESET, StlExportOptions::meters_yup())
                    .unwrap_err(),
                "dxf" => app.export_occt_brep_dxf_to_scratch(PRESET).unwrap_err(),
                _ => app
                    .export_occt_brep_gcode_to_scratch(PRESET, CamPlanMode::Auto)
                    .unwrap_err(),
            };
            if is_occt_available() {
                assert!(error.contains(&file), "{error}");
            } else {
                assert!(
                    error.contains("requires the native OCCT library"),
                    "{error}"
                );
            }
            assert!(
                state(&app) == before,
                "failed OCCT {ext} altered the document"
            );
            assert_eq!(fs::read(target.join("unrelated")).unwrap(), b"keep");
        }
    });
}

#[test]
fn final_nc_conflict_preserves_the_whole_occt_bundle_and_retry_publishes_all_four() {
    with_scratch(|dir| {
        let mut app = studio();
        let run = |app: &mut DesktopStudioApp| {
            app.export_occt_brep_bundle_to_scratch(
                PRESET,
                StlExportOptions::meters_yup(),
                CamPlanMode::Auto,
            )
        };
        if !is_occt_available() {
            let before = state(&app);
            let error = run(&mut app).err().expect("native OCCT missing");
            assert!(
                error.contains("requires the native OCCT library"),
                "{error}"
            );
            assert!(state(&app) == before);
            return;
        }
        let first = run(&mut app).unwrap();
        let id = PRESET.name();
        let [step, stl, dxf, nc] =
            ["step", "stl", "dxf", "nc"].map(|ext| dir.join(format!("{id}.{ext}")));
        let prior = [&step, &stl, &dxf].map(|p| fs::read(p).unwrap());
        let held = dir.join("prior.nc");
        fs::rename(&nc, &held).unwrap();
        fs::create_dir(&nc).unwrap();
        fs::write(nc.join("keep"), "foreign").unwrap();
        app.workspace.interactive.cad.dims_m[0] += 0.025;
        let before = state(&app);
        let error = run(&mut app)
            .err()
            .expect("refuse directory at final member");
        assert!(error.contains(".nc"), "{error}");
        assert!(
            [&step, &stl, &dxf].map(|p| fs::read(p).unwrap()) == prior,
            "partial OCCT output"
        );
        assert_eq!(fs::read_to_string(&held).unwrap(), first.cam.plan.gcode);
        assert_eq!(fs::read(nc.join("keep")).unwrap(), b"foreign");
        assert!(state(&app) == before, "failed bundle altered the document");

        fs::rename(&nc, dir.join("foreign")).unwrap();
        fs::rename(&held, &nc).unwrap();
        let result = run(&mut app).unwrap();
        assert!(result.mass_props.volume_mm3 > first.mass_props.volume_mm3);
        let step_bytes = fs::read(&step).unwrap();
        let shape = OcctShape::from_step_bytes(&step_bytes, true).unwrap().shape;
        assert!(shape.is_valid().unwrap());
        assert_eq!(shape.counts().unwrap().faces, result.counts.faces);
        let triangles = parse_binary_stl_metrics(&fs::read(&stl).unwrap())
            .unwrap()
            .0;
        assert_eq!(triangles, result.stl.triangle_count);
        let drawing =
            assemblies_drawings::parse_dxf_r12(&fs::read_to_string(&dxf).unwrap()).unwrap();
        assert!(!drawing.entities.is_empty());
        verify_nc(&fs::read_to_string(&nc).unwrap());
        let ctx = &app.workspace.context;
        let part = ctx.doc.get_part(id).unwrap();
        assert!(part.revision > before.parts[id].revision);
        for (path, kind) in [
            (&step, "exports"),
            (&stl, "mfg"),
            (&dxf, "drawings"),
            (&nc, "cam"),
        ] {
            let uri = format!(
                "cad://{kind}/{}",
                path.file_name().unwrap().to_str().unwrap()
            );
            let record = ctx.doc.db.get_by_uri(&uri).unwrap();
            assert_eq!(ctx.doc.db.dependencies(record.id), [part.asset_id]);
            assert!(record.payload.as_slice() == fs::read(path).unwrap());
        }
        assert_eq!(
            ctx.selected_uri.as_deref(),
            Some(format!("cad://exports/{id}.step").as_str())
        );
        assert_eq!(app.last_step_export_path, Some(step));
        assert_eq!(fs::read_dir(dir).unwrap().count(), 5);
    });
}
