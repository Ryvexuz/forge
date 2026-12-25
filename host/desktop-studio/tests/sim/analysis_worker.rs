//! The CAD palette transfers a study to the pool. Only a later frame may
//! publish it. Scripts still have the solution before their next command.

use crate::scratch;

use desktop_studio::{DesktopStudioApp as App, cad_workspace::CadWorkspace, win32_host::HostEvent};
use editor_shell::hotkey::Chord;
use foundation::{json::parse_json, sha256::sha256_hex};
use parametric_cad::occt::{FLANGE_EXTRUDE_ID, FlangedBracketParams};
use std::{
    fs,
    path::PathBuf,
    sync::mpsc::{Sender, channel},
    thread,
    time::{Duration, Instant},
};

const ARGS: &str = "bracket steel fix=z_min z_max=0:0:-200 cells=10";
const TIMEOUT: Duration = Duration::from_secs(120);

struct Project(PathBuf);

impl Project {
    fn new() -> (Self, App) {
        let project = Self(scratch::create_dir(
            foundation::native::resolve_scratch_dir(None),
            "analysis worker",
        ));
        let mut app = App::new_cpu_preview();
        let mut part = CadWorkspace::flanged_bracket("edited", FlangedBracketParams::default())
            .expect("live OCCT bracket");
        part.edit_dimension(FLANGE_EXTRUDE_ID, "flange_t", 15.0)
            .unwrap();
        part.set_tessellation_deflection(0.08, 0.3).unwrap();
        app.set_cad_workspace(part);
        app.save_project_as(&project.0.join("site.bssession"))
            .unwrap();
        (project, app)
    }

    fn check_outputs(&self, app: &App) -> [Vec<u8>; 2] {
        let index = app.artifact_index().unwrap();
        assert_eq!(index.len(), 2, "{}", app.mode_status);
        let files = ["json", "vtk"].map(|suffix| {
            let uri = format!("cad://solid_fem/bracket/bracket.cad_solid_fem.{suffix}");
            let record = index.by_uri(&uri).expect("indexed output");
            let file = fs::read(self.0.join(record.path())).unwrap();
            assert_eq!(record.sha256(), sha256_hex(&file));
            assert_eq!(record.bytes(), file.len() as u64);
            let stored = app.workspace.context.doc.db.get_by_uri(&uri).unwrap();
            assert_eq!(stored.payload.as_slice(), file.as_slice());
            eprintln!(
                "CAD {suffix} {} bytes sha256={}",
                file.len(),
                record.sha256()
            );
            file
        });
        let report = parse_json(std::str::from_utf8(&files[0]).unwrap()).unwrap();
        let cad = report.get("cad").unwrap();
        let part = app.cad_workspace().unwrap();
        assert_eq!(cad.get("part_id").unwrap().as_str(), Some("edited"));
        assert_eq!(
            cad.get("part_revision").unwrap().as_u64(),
            Some(part.revision())
        );
        assert_eq!(
            cad.get("surface_triangle_count").unwrap().as_usize(),
            Some(part.tessellate().unwrap().triangles.len()),
        );
        let volume = cad.get("exact_volume_mm3").unwrap().as_f64().unwrap();
        assert!((volume - part.mass_properties().unwrap().volume_mm3).abs() < 1e-6);
        assert_eq!(
            report
                .get("result_mesh")
                .unwrap()
                .get("sha256")
                .unwrap()
                .as_str(),
            Some(sha256_hex(&files[1]).as_str())
        );
        files
    }

    fn check_unpublished(&self, app: &App, assets: usize) {
        assert_eq!(app.workspace.context.doc.db.asset_count(), assets);
        assert!(app.artifact_index().unwrap().is_empty());
        assert!(!self.0.join("site_artifacts").exists());
        assert_eq!(fs::read_dir(&self.0).unwrap().count(), 1, "staging leaked");
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn hold_worker(app: &mut App) -> Sender<()> {
    let (tx, rx) = channel();
    app.bg_pool.set_max_concurrent(1);
    app.bg_pool
        .spawn_job("gate", move |_| {
            rx.recv_timeout(TIMEOUT).map_err(|e| e.to_string())?;
            Ok("released".into())
        })
        .unwrap();
    tx
}

fn launch(app: &mut App) -> u64 {
    app.handle_event(HostEvent::ToggleCommandPalette).unwrap();
    app.command_palette.type_text("cad_live_fem");
    app.command_palette
        .handle_chord(&Chord::parse("Tab").unwrap());
    assert_eq!(
        app.command_palette.argument_entry(),
        Some(("cad_live_fem", ""))
    );
    app.command_palette.type_text(ARGS);
    let start = Instant::now();
    app.handle_event(HostEvent::TextEnter).unwrap();
    eprintln!(
        "CAD palette dispatch including owner snapshot {:?}",
        start.elapsed()
    );
    assert!(
        app.mode_status.starts_with("Started live run cad/bracket"),
        "{}",
        app.mode_status
    );
    app.mode_status
        .rsplit_once('#')
        .unwrap()
        .1
        .trim_end_matches(')')
        .parse()
        .unwrap()
}

fn wait_without_frame(app: &App, job: u64) {
    let start = Instant::now();
    loop {
        let info = app.bg_pool.job_info(job).unwrap();
        if info.completed {
            assert!(info.succeeded, "{info:?}");
            break;
        }
        assert!(start.elapsed() < TIMEOUT, "{info:?}");
        thread::sleep(Duration::from_millis(2));
    }
    eprintln!("CAD worker wait {:?}", start.elapsed());
}

#[test]
fn palette_and_blocking_script_solve_the_same_edited_part() {
    let (project, mut app) = Project::new();
    let initial = app.active_cad_part().unwrap().state_digest().unwrap();
    let gate = hold_worker(&mut app);
    let job = launch(&mut app);
    assert_eq!(app.bg_pool.queued_count(), 1);
    // A frame can still run with the study waiting behind another job.
    app.step_and_render().unwrap();
    assert!(!app.bg_pool.job_info(job).unwrap().completed);
    gate.send(()).unwrap();
    wait_without_frame(&app, job);
    assert!(app.artifact_index().unwrap().is_empty());
    let start = Instant::now();
    app.step_and_render().unwrap();
    eprintln!(
        "CAD owner publication including frame {:?}",
        start.elapsed()
    );
    assert!(
        app.mode_status.contains("approximate FEM"),
        "{}",
        app.mode_status
    );
    let palette = project.check_outputs(&app);
    let result = app
        .run_script_text(&format!("cad_live_fem {ARGS}\nquery artifacts"))
        .unwrap();
    assert_eq!(result.executed_commands, 2);
    assert!(result.queries[0].1.contains("approx_peak_mpa="));
    assert!(result.queries[1].1.contains("records=2;intact=2;bad=0"));
    let script = project.check_outputs(&app);
    assert_eq!(sha256_hex(&palette[0]), sha256_hex(&script[0]));
    assert_eq!(sha256_hex(&palette[1]), sha256_hex(&script[1]));
    assert_eq!(
        app.active_cad_part().unwrap().state_digest().unwrap(),
        initial
    );
}

#[test]
fn queued_cancellation_preserves_the_open_part_and_allows_a_retry() {
    let (project, mut app) = Project::new();
    let initial = app.active_cad_part().unwrap().state_digest().unwrap();
    let assets = app.workspace.context.doc.db.asset_count();
    let gate = hold_worker(&mut app);
    let job = launch(&mut app);
    assert_eq!(app.bg_pool.queued_count(), 1);
    app.jobs_panel.refresh_jobs(&app.bg_pool);
    assert!(app.jobs_panel.cancel_job_in_pool(job, &app.bg_pool));
    app.step_and_render().unwrap();
    assert!(
        app.mode_status.starts_with("Cancelled live run"),
        "{}",
        app.mode_status
    );
    project.check_unpublished(&app, assets);
    assert_eq!(
        app.active_cad_part().unwrap().state_digest().unwrap(),
        initial
    );
    gate.send(()).unwrap();
    app.run_script_text(&format!("cad_live_fem {ARGS}"))
        .unwrap();
    project.check_outputs(&app);
}

#[test]
fn a_dimension_edit_after_computation_discards_the_stale_mesh_and_report() {
    let (project, mut app) = Project::new();
    let job = launch(&mut app);
    wait_without_frame(&app, job);
    app.cad_workspace_mut()
        .unwrap()
        .edit_dimension(FLANGE_EXTRUDE_ID, "flange_t", 20.0)
        .unwrap();
    let edited = app.active_cad_part().unwrap().state_digest().unwrap();
    let count = app.workspace.context.doc.db.asset_count();
    app.step_and_render().unwrap();
    assert!(app.mode_status.contains("discarded"), "{}", app.mode_status);
    assert_eq!(
        app.active_cad_part().unwrap().state_digest().unwrap(),
        edited
    );
    project.check_unpublished(&app, count);
    app.run_script_text(&format!("cad_live_fem {ARGS}"))
        .unwrap();
    project.check_outputs(&app);
}
