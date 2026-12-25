//! `run_studio sim` in an app script publishes through the same solid FEM
//! provider as the Sim Studio UI. The workspace shell keeps its analytic preset.

use std::fs;

use desktop_studio::modes_ui::ModeUiAction;
use desktop_studio::motor_panel::MotorAction;
use desktop_studio::studio_shell::{
    StudioId, StudioMode, StudioWorkspace, exec_script, execute_studio_preset,
};
use desktop_studio::{DesktopStudioApp, run_studio_script_file};

const FEM_URI: &str = "sim://fem/beam_solution.json";
const ANALYTIC_URI: &str = "sim://benchmarks/suite_report";
const PART: &str = "sim_cantilever";

fn payload(app: &DesktopStudioApp, uri: &str) -> String {
    let record = app.workspace.context.doc.db.get_by_uri(uri).expect(uri);
    String::from_utf8(record.payload.to_vec()).unwrap()
}

/// The Sim panel's Solve and Publish button.
fn ui_solve(app: &mut DesktopStudioApp) {
    app.select_studio(StudioId::SimAnalysis);
    app.execute_mode_ui_action(ModeUiAction::SimSolveAndPublish)
        .unwrap();
}

fn script(app: &mut DesktopStudioApp, text: &str) {
    app.run_script_text(text)
        .unwrap_or_else(|e| panic!("{text}: {e}"));
}

fn assert_same_publication(scripted: &DesktopStudioApp, ui: &DesktopStudioApp) {
    let (db, ui_db) = (
        &scripted.workspace.context.doc.db,
        &ui.workspace.context.doc.db,
    );
    let record = db.get_by_uri(FEM_URI).expect("scripted FEM artifact");
    let ui_record = ui_db.get_by_uri(FEM_URI).expect("UI FEM artifact");
    assert_eq!(payload(scripted, FEM_URI), payload(ui, FEM_URI));
    assert_eq!(record.metadata, ui_record.metadata);
    assert_eq!(record.version, ui_record.version);
    assert_eq!(record.content_hash, ui_record.content_hash);
    assert_eq!(db.asset_count(), ui_db.asset_count());
    assert_eq!(
        scripted.workspace.context.doc.get_part(PART),
        ui.workspace.context.doc.get_part(PART)
    );
    assert_eq!(
        scripted.workspace.context.selected_uri.as_deref(),
        Some(FEM_URI)
    );
    let (sim, ui_sim) = (
        &scripted.workspace.interactive.sim,
        &ui.workspace.interactive.sim,
    );
    assert_eq!(sim.solver_label, ui_sim.solver_label);
    assert_eq!(sim.max_deflection_mm, ui_sim.max_deflection_mm);
    assert_eq!(sim.max_stress_mpa, ui_sim.max_stress_mpa);
    assert_eq!(sim.profile_y, ui_sim.profile_y);
}

#[test]
fn every_sim_spelling_publishes_what_the_ui_publishes() {
    let mut ui = DesktopStudioApp::new();
    ui_solve(&mut ui);
    for line in [
        "run_studio sim",
        "run_studio sim_analysis",
        "run_studio SIM",
        "  run_studio\tSim_Analysis  ",
    ] {
        let mut app = DesktopStudioApp::new();
        let out = app.run_script_text(&format!("{line}\nquery mode")).unwrap();
        assert_eq!(out.executed_commands, 2, "{line}");
        assert_eq!(out.queries, [("mode".to_string(), "sim".to_string())]);
        assert_eq!(app.active_studio, StudioId::SimAnalysis, "{line}");
        assert_eq!(app.workspace.active_mode, StudioMode::Sim, "{line}");
        assert_same_publication(&app, &ui);
        assert!(
            app.workspace
                .context
                .doc
                .db
                .get_by_uri(ANALYTIC_URI)
                .is_none(),
            "{line}"
        );
        let outcome = app.last_outcome.as_ref().expect("publication outcome");
        assert_eq!(outcome.studio, StudioId::SimAnalysis);
        assert_eq!(outcome.artifact_uri, FEM_URI);
    }
    let report = payload(&ui, FEM_URI);
    assert!(!report.contains("1d_euler_bernoulli_analytic"));
    assert!(report.contains("tet_max_deflection_mm"));
}

#[test]
fn script_matches_the_ui_preset_runner() {
    let mut ui = DesktopStudioApp::new();
    ui.select_studio(StudioId::SimAnalysis);
    let outcome = ui.run_active_preset().unwrap();

    let mut app = DesktopStudioApp::new();
    script(&mut app, "run_studio sim");
    assert_same_publication(&app, &ui);
    assert_eq!(app.last_outcome, Some(outcome));
}

#[test]
fn edited_load_case_and_reruns_stay_in_step_with_the_ui() {
    let edit = |app: &mut DesktopStudioApp| {
        app.select_studio(StudioId::SimAnalysis);
        for action in [
            ModeUiAction::SimCyclePreset,
            ModeUiAction::SimAdjustLoad(4.0),
            ModeUiAction::SimAdjustStiffness(-25.0),
        ] {
            app.execute_mode_ui_action(action).unwrap();
        }
    };
    let mut ui = DesktopStudioApp::new();
    let mut app = DesktopStudioApp::new();
    edit(&mut ui);
    edit(&mut app);
    for _ in 0..2 {
        ui_solve(&mut ui);
        script(&mut app, "switch_mode cad\nrun_studio sim");
        assert_same_publication(&app, &ui);
    }
    assert!(payload(&app, FEM_URI).contains("SIMPLY_SUPPORTED"));
}

#[test]
fn headless_script_file_runs_the_solid_solve() {
    let dir = std::env::temp_dir().join(format!("forge-sim-parity-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join("sim.bs");
    fs::write(
        &file,
        "run_studio sim\nquery asset_version sim://fem/beam_solution.json\n",
    )
    .unwrap();
    let result = run_studio_script_file(&file);
    fs::remove_dir_all(&dir).unwrap();
    let report = result.unwrap();
    assert_eq!(
        report,
        format!("script_ok cmds=2 core_copies=0 queries=[asset_version {FEM_URI}=1]")
    );
}

#[test]
fn a_cad_part_collision_fails_the_script_like_the_ui() {
    let claim = format!("publish_cad {PART} 1.0 0.1 0.1 steel");
    let mut ui = DesktopStudioApp::new();
    script(&mut ui, &claim);
    ui.select_studio(StudioId::SimAnalysis);
    let expected = ui
        .execute_mode_ui_action(ModeUiAction::SimSolveAndPublish)
        .unwrap_err();

    let mut app = DesktopStudioApp::new();
    let error = app
        .run_script_text(&format!("{claim}\nrun_studio sim"))
        .unwrap_err();
    assert_eq!(error, format!("script line 2: {expected}"));
    assert!(app.workspace.context.doc.db.get_by_uri(FEM_URI).is_none());
    assert!(app.last_outcome.is_none());
}

#[test]
fn open_motor_panel_refuses_publication_like_the_ui() {
    let open_motor = || {
        let mut app = DesktopStudioApp::new();
        app.select_studio(StudioId::SimAnalysis);
        app.execute_mode_ui_action(ModeUiAction::Motor(MotorAction::Toggle))
            .unwrap();
        app
    };
    let expected = open_motor().run_active_preset().unwrap_err();
    let mut app = open_motor();
    let error = app.run_script_text("run_studio sim").unwrap_err();
    assert_eq!(error, format!("script line 1: {expected}"));
    assert!(app.workspace.context.doc.db.get_by_uri(FEM_URI).is_none());
}

#[test]
fn workspace_shell_keeps_the_analytic_preset() {
    let mut direct = StudioWorkspace::default();
    let outcome = execute_studio_preset(&mut direct, StudioId::SimAnalysis).unwrap();
    let mut scripted = StudioWorkspace::default();
    exec_script(&mut scripted, "run_studio sim").unwrap();
    for ws in [&direct, &scripted] {
        let record = ws.context.doc.db.get_by_uri(&outcome.artifact_uri).unwrap();
        assert!(String::from_utf8_lossy(&record.payload).contains("1d_euler_bernoulli_analytic"));
        assert!(ws.context.doc.db.get_by_uri(FEM_URI).is_none());
    }
    assert_eq!(outcome.artifact_uri, ANALYTIC_URI);
}
