//! Interactive Sim can stage a proposal. Only successful, current work may
//! replace the accepted inputs, solution, selection or undo history.
mod scratch;
use asset_db::AssetKind;
use desktop_studio::{
    DesktopStudioApp as App,
    background_actions::BackgroundAction,
    document_undo::{DocumentKind, SimEdit},
    modes_ui::ModeUiAction as Action,
    studio_shell::{SimStudioState, StudioId},
    win32_host::HostEvent,
};
use std::{
    collections::BTreeMap,
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

const JOB: BackgroundAction = BackgroundAction::SolveFem;
const SIM: DocumentKind = DocumentKind::Sim;
const URI: &str = "sim://fem/beam_solution.json";

fn model(app: &App) -> &SimStudioState {
    &app.workspace.interactive.sim
}

fn report(app: &App) -> Option<Vec<u8>> {
    app.workspace
        .context
        .doc
        .db
        .get_by_uri(URI)
        .map(|r| r.payload.to_vec())
}

fn wait(app: &App, job: u64) {
    let until = Instant::now() + Duration::from_secs(120);
    while !app.bg_pool.job_info(job).unwrap().completed {
        assert!(Instant::now() < until, "FEM job {job} did not finish");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn publish(app: &mut App, job: u64) {
    wait(app, job);
    app.step_and_render().unwrap();
    assert!(
        app.background_action_job(JOB).is_none(),
        "{}",
        app.mode_status
    );
}

fn app_with_preview() -> App {
    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::SimAnalysis);
    assert!(model(&app).surface.is_some());
    assert!(report(&app).is_none());
    app.set_background_ui_actions(true);
    app
}

fn job(app: &App) -> u64 {
    app.background_action_job(JOB)
        .unwrap_or_else(|| panic!("no job after {}", app.mode_status))
}

fn edit(app: &mut App, action: Action) -> u64 {
    app.execute_mode_ui_action(action).unwrap();
    job(app)
}

fn assert_unchanged(app: &App, saved: &SimStudioState) {
    let sim = model(app);
    assert_eq!(sim.load_kn, saved.load_kn);
    assert_eq!(sim.stiffness_gpa, saved.stiffness_gpa);
    assert_eq!(sim.preset_idx, saved.preset_idx);
    assert_eq!(sim.supported_strip, saved.supported_strip);
    assert_eq!(sim.solve_count, saved.solve_count);
    assert_eq!(sim.max_deflection_mm, saved.max_deflection_mm);
    assert!(Arc::ptr_eq(
        sim.surface.as_ref().unwrap(),
        saved.surface.as_ref().unwrap()
    ));
}

#[test]
fn entering_sim_does_not_block_or_publish_and_leaving_retires_only_the_preview() {
    let mut app = App::new_cpu_preview();
    app.set_background_ui_actions(true);
    app.bg_pool.set_max_concurrent(1);
    let (release, gate) = mpsc::channel();
    let blocker = app
        .bg_pool
        .spawn_job("hold preview", move |_| {
            let _ = gate.recv();
            Ok("released".into())
        })
        .unwrap();
    let before = model(&app).solve_count;
    app.select_studio(StudioId::SimAnalysis);
    assert_eq!(model(&app).solve_count, before);
    assert!(model(&app).surface.is_none());
    let abandoned = job(&app);
    app.select_studio(StudioId::Cad);
    release.send(()).unwrap();
    wait(&app, blocker);
    publish(&mut app, abandoned);
    assert!(model(&app).surface.is_none() && report(&app).is_none());
    app.select_studio(StudioId::SimAnalysis);
    let next = job(&app);
    publish(&mut app, next);
    assert!(model(&app).surface.is_some() && report(&app).is_none());
    let preview = model(&app).clone();
    app.select_studio(StudioId::Cad);
    app.select_studio(StudioId::SimAnalysis);
    assert!(app.background_action_job(JOB).is_none());
    assert_unchanged(&app, &preview);
    assert!(!app.can_undo_document(SIM));
}

#[test]
fn rapid_load_material_and_support_edits_accept_one_solved_command_and_replay_it() {
    let mut slow = app_with_preview();
    slow.set_background_ui_actions(false);
    let mut app = app_with_preview();
    let base = model(&app).clone();
    let start = app.document_undo_status(SIM);
    let mut last = None;
    for action in [
        Action::SimAdjustLoad(5.0),
        Action::SimAdjustLoad(3.0),
        Action::SimAdjustStiffness(10.0),
        Action::SimCyclePreset,
        Action::SimToggleFootprint,
    ] {
        slow.execute_mode_ui_action(action).unwrap();
        let pending = edit(&mut app, action);
        assert_ne!(last, Some(pending));
        last = Some(pending);
        assert_unchanged(&app, &base);
        assert_eq!(app.document_undo_status(SIM), start);
        assert!(report(&app).is_none());
    }
    let selected = Some("keep://manual_selection".to_string());
    app.workspace.context.selected_uri = selected.clone();
    publish(&mut app, last.unwrap());
    assert_eq!(app.workspace.context.selected_uri, selected);
    assert_eq!(model(&app).load_kn, 20.0);
    assert_eq!(model(&app).stiffness_gpa, 210.0);
    assert_eq!(model(&app).preset_idx, 1);
    assert!(model(&app).supported_strip);
    assert_eq!(
        model(&app).max_deflection_mm,
        model(&slow).max_deflection_mm
    );
    assert_eq!(model(&app).profile_y, model(&slow).profile_y);
    assert_eq!(model(&app).relative_stress, model(&slow).relative_stress);
    let accepted = model(&app).clone();
    let completed = report(&app).unwrap();
    let current = app.document_undo_status(SIM);
    assert_eq!(current.undo_len, start.undo_len + 1);
    assert!(current.dirty);
    app.handle_event(HostEvent::Undo).unwrap();
    let back = job(&app);
    assert_eq!(report(&app).unwrap(), completed);
    publish(&mut app, back);
    assert_eq!(model(&app).load_kn, base.load_kn);
    assert_eq!(model(&app).max_deflection_mm, base.max_deflection_mm);
    assert_ne!(report(&app).unwrap(), completed);
    assert!(app.can_redo_document(SIM));
    app.handle_event(HostEvent::Redo).unwrap();
    let forward = job(&app);
    publish(&mut app, forward);
    assert_eq!(model(&app).load_kn, accepted.load_kn);
    assert_eq!(model(&app).profile_y, accepted.profile_y);
    assert_eq!(model(&app).max_stress_mpa, accepted.max_stress_mpa);
    assert_eq!(app.document_undo_status(SIM), current);
}

#[test]
fn undo_or_cancel_after_compute_keeps_the_prior_accepted_beam_and_history() {
    let mut app = app_with_preview();
    let first = edit(&mut app, Action::SimAdjustLoad(2.0));
    publish(&mut app, first);
    let before = model(&app).clone();
    let history = app.document_undo_status(SIM);
    let bytes = report(&app).unwrap();
    for undo in [false, true] {
        let pending = edit(&mut app, Action::SimAdjustLoad(7.0));
        wait(&app, pending);
        if undo {
            app.handle_event(HostEvent::Undo).unwrap();
        } else {
            assert!(app.cancel_background_action(JOB));
        }
        app.select_studio(StudioId::Cad);
        publish(&mut app, pending);
        app.select_studio(StudioId::SimAnalysis);
        assert_unchanged(&app, &before);
        assert_eq!(app.document_undo_status(SIM), history);
        assert_eq!(report(&app).unwrap(), bytes);
    }
    app.handle_event(HostEvent::Undo).unwrap();
    let undo = job(&app);
    wait(&app, undo);
    assert!(app.cancel_background_action(JOB));
    publish(&mut app, undo);
    assert_unchanged(&app, &before);
    assert_eq!(app.document_undo_status(SIM), history);
    assert_eq!(report(&app).unwrap(), bytes);
}

#[test]
fn a_late_publish_conflict_preserves_the_redo_branch_and_preexisting_group() {
    for background in [false, true] {
        let mut app = app_with_preview();
        app.set_background_ui_actions(false);
        app.execute_mode_ui_action(Action::SimAdjustLoad(6.0))
            .unwrap();
        app.handle_event(HostEvent::Undo).unwrap();
        assert!(app.can_redo_document(SIM));
        let before = model(&app).clone();
        let history = app.document_undo_status(SIM);
        let old = app
            .workspace
            .context
            .doc
            .verified_part("sim_cantilever")
            .unwrap()
            .clone();
        // The new input is physically valid. Publication alone is refused.
        app.workspace.context.doc.db.upsert(
            URI,
            AssetKind::Generic,
            b"occupied".to_vec(),
            BTreeMap::new(),
        );
        app.set_background_ui_actions(background);
        let action = Action::SimAdjustStiffness(10.0);
        if background {
            let pending = edit(&mut app, action);
            publish(&mut app, pending);
            assert!(
                app.mode_status.contains("another asset"),
                "{}",
                app.mode_status
            );
        } else {
            assert!(
                app.execute_mode_ui_action(action)
                    .unwrap_err()
                    .contains("another asset")
            );
        }
        assert_eq!(
            app.workspace
                .context
                .doc
                .verified_part("sim_cantilever")
                .unwrap(),
            &old
        );
        assert_eq!(report(&app).unwrap(), b"occupied");
        assert_unchanged(&app, &before);
        assert_eq!(app.document_undo_status(SIM), history);
        app.sim_begin_undo_group("caller").unwrap();
        app.sim_apply_undoable_edit(SimEdit::SetLength(3.0))
            .unwrap();
        assert!(app.execute_mode_ui_action(action).is_err());
        assert_eq!(model(&app).length_m, 3.0);
        app.sim_abort_undo_group().unwrap();
        assert_unchanged(&app, &before);
    }
}

#[test]
fn an_older_proposal_cannot_replace_a_foreground_solve_or_the_next_session() {
    let mut app = app_with_preview();
    let pending = edit(&mut app, Action::SimAdjustLoad(5.0));
    wait(&app, pending);
    app.set_background_ui_actions(false);
    app.execute_mode_ui_action(Action::SimSolveAndPublish)
        .unwrap();
    let before = model(&app).clone();
    let bytes = report(&app).unwrap();
    let history = app.document_undo_status(SIM);
    app.mode_status = "accepted foreground solve".into();
    publish(&mut app, pending);
    assert_eq!(app.mode_status, "accepted foreground solve");
    assert_eq!(report(&app).unwrap(), bytes);
    assert_unchanged(&app, &before);
    assert_eq!(app.document_undo_status(SIM), history);

    let folder = scratch::create_dir(foundation::native::resolve_scratch_dir(None), "reopen-beam");
    let path = folder.join("reopen.bssession");
    app.save_project_as(&path).unwrap();
    app.set_background_ui_actions(true);
    let stale = edit(&mut app, Action::SimAdjustLoad(5.0));
    wait(&app, stale);
    app.load_session_from_path(&path).unwrap();
    let loaded = format!("{:?}", model(&app));
    let restored = report(&app);
    let history = app.document_undo_status(SIM);
    app.mode_status = "new project".into();
    app.step_and_render().unwrap();
    assert_eq!(app.mode_status, "new project");
    assert_eq!(format!("{:?}", model(&app)), loaded);
    assert_eq!(report(&app), restored);
    assert_eq!(app.document_undo_status(SIM), history);
    std::fs::remove_dir_all(folder).unwrap();
}

#[test]
fn explicit_refinement_uses_the_proposed_load_and_stays_selected_over_a_tab_change() {
    let mut app = app_with_preview();
    let edit_id = edit(&mut app, Action::SimAdjustLoad(2.0));
    let check_id = edit(&mut app, Action::SimCheckMesh);
    assert_ne!(edit_id, check_id);
    app.select_studio(StudioId::Cad);
    app.select_studio(StudioId::SimAnalysis);
    assert_eq!(job(&app), check_id);
    publish(&mut app, check_id);
    assert_eq!(model(&app).load_kn, 14.0);
    assert_eq!(app.workspace.context.selected_uri.as_deref(), Some(URI));
    let payload = report(&app).unwrap();
    let fields = foundation::json::parse_json(std::str::from_utf8(&payload).unwrap()).unwrap();
    assert_eq!(fields.get("load_kn").unwrap().as_f64(), Some(14.0));
    assert!(fields.get("refinement").unwrap().as_object().is_some());
    assert_eq!(app.document_undo_status(SIM).undo_len, 1);
}
