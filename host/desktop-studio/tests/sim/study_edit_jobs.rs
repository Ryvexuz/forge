//! Interactive Sim can stage a proposal. Only successful, current work may
//! replace the accepted inputs, solution, selection or undo history.
use crate::scratch;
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

fn rail() -> App {
    let mut app = App::new_cpu_preview();
    app.run_script_text("switch_mode cad\nstudy_new").unwrap();
    app.set_background_ui_actions(true);
    app
}

fn study_bytes(app: &App) -> Vec<u8> {
    app.study_project().unwrap().encode().unwrap()
}

#[test]
fn study_support_material_and_geometry_move_step_fem_and_game_together() {
    let mut app = rail();
    let mut reference = rail();
    // A programmatic script must remain sequential even with the UI setting on.
    let initial = study_bytes(&app);
    let mut prior_mass = app.study_project().unwrap().level().entity().mass_kg;
    for (offset, command) in ["study_support", "study_material", "study_length 100"]
        .into_iter()
        .enumerate()
    {
        let before = study_bytes(&app);
        let pending = edit(&mut app, Action::StudyCommand(command));
        wait(&app, pending);
        assert_eq!(study_bytes(&app), before);
        reference.run_script_text(command).unwrap();
        assert!(reference.background_action_job(JOB).is_none());
        app.run_script_text("query study").unwrap();
        publish(&mut app, pending);
        let project = app.study_project().unwrap();
        assert_eq!(project.generation(), offset + 2);
        assert_eq!(study_bytes(&app), study_bytes(&reference));
        let mass = project.level().entity().mass_kg;
        match offset {
            0 => assert_eq!(mass, prior_mass),
            1 => assert!(mass > prior_mass),
            _ => assert!((mass / prior_mass - 1.1).abs() < 1e-9),
        }
        prior_mass = mass;
        let solution =
            foundation::json::parse_json(std::str::from_utf8(project.fem_bytes()).unwrap())
                .unwrap();
        assert_eq!(
            solution.get("support_model").unwrap().as_str(),
            Some("pin_roller")
        );
        assert_eq!(
            solution.get("step_sha256").unwrap().as_str(),
            Some(asset_db::sha256_hex(project.step_bytes()).as_str())
        );
        assert_eq!(
            solution.get("geometry_revision").unwrap().as_u64(),
            Some(project.geometry_revision())
        );
        assert_ne!(study_bytes(&app), initial);
    }
}

#[test]
fn cancelling_a_ready_study_or_replacing_it_from_the_script_never_installs_the_old_body() {
    let mut app = rail();
    let initial = study_bytes(&app);
    let change = edit(&mut app, Action::StudyCommand("study_height 10"));
    wait(&app, change);
    assert!(app.cancel_background_action(JOB));
    publish(&mut app, change);
    assert_eq!(study_bytes(&app), initial);

    let previous = edit(&mut app, Action::StudyCommand("study_load 0.25"));
    wait(&app, previous);
    app.run_script_text("study_depth 10").unwrap();
    let foreground = study_bytes(&app);
    assert_ne!(foreground, initial);
    let notice = app.mode_status.clone();
    publish(&mut app, previous);
    assert_eq!(study_bytes(&app), foreground);
    assert_eq!(app.mode_status, notice);
    assert_eq!(
        app.study_project().unwrap().spec().dims_mm,
        [1000.0, 90.0, 120.0]
    );
    assert_eq!(app.study_project().unwrap().spec().load_kn, 0.75);
}

#[test]
fn rapid_study_proposals_keep_revision_order_and_refused_edits_leave_the_candidate_intact() {
    let mut app = rail();
    let initial = study_bytes(&app);
    let first = edit(&mut app, Action::StudyCommand("study_material"));
    let second = edit(&mut app, Action::StudyCommand("study_length 100"));
    let third = edit(&mut app, Action::StudyCommand("study_support"));
    assert_ne!(first, second);
    assert_ne!(second, third);
    assert!(
        app.execute_mode_ui_action(Action::StudyCommand("study_height -150"))
            .is_err()
    );
    assert_eq!(job(&app), third);
    assert_eq!(study_bytes(&app), initial);
    publish(&mut app, third);
    let mut reference = rail();
    reference
        .run_script_text("study_material\nstudy_length 100\nstudy_support")
        .unwrap();
    assert_eq!(app.study_project().unwrap().generation(), 4);
    assert_eq!(study_bytes(&app), study_bytes(&reference));
}

#[test]
fn an_inflight_study_survives_preview_switches_and_view_commands() {
    let mut app = rail();
    let old = study_bytes(&app);
    let change = edit(&mut app, Action::StudyCommand("study_length 100"));
    app.execute_mode_ui_action(Action::StudyCommand("study_cam_hide"))
        .unwrap();
    app.run_script_text("query study\nstudy_step 1").unwrap();
    app.select_studio(StudioId::SimAnalysis);
    let preview = job(&app);
    assert_ne!(preview, change);
    wait(&app, change);
    wait(&app, preview);
    assert_eq!(study_bytes(&app), old);
    publish(&mut app, preview);
    assert!(model(&app).surface.is_some());
    assert!(report(&app).is_none());
    let study = app.study_project().unwrap();
    assert_eq!(study.generation(), 2);
    assert_eq!(study.spec().dims_mm[0], 1100.);
}

#[test]
fn sim_and_study_have_independent_pending_edits_and_targeted_cancellation() {
    for cancel_study in [false, true] {
        let mut app = rail();
        app.select_studio(StudioId::SimAnalysis);
        let preview = job(&app);
        publish(&mut app, preview);
        let before = model(&app).clone();
        let load = edit(&mut app, Action::SimAdjustLoad(5.));
        app.select_studio(StudioId::Cad);
        app.run_script_text("study_show").unwrap();
        let height = edit(&mut app, Action::StudyCommand("study_height 10"));
        assert_ne!(height, load);
        wait(&app, height);
        wait(&app, load);
        assert_eq!(job(&app), height);
        if !cancel_study {
            app.select_studio(StudioId::SimAnalysis);
            assert_eq!(job(&app), load);
        }
        assert!(app.cancel_background_action(JOB));
        publish(&mut app, height);
        let project = app.study_project().unwrap();
        if cancel_study {
            assert_eq!(project.generation(), 1);
            assert_eq!(model(&app).load_kn, before.load_kn + 5.);
            assert!(report(&app).is_some());
            assert!(app.can_undo_document(SIM));
        } else {
            assert_eq!(project.generation(), 2);
            assert_eq!(project.spec().dims_mm[2], 130.);
            assert_unchanged(&app, &before);
            assert!(report(&app).is_none());
            assert!(!app.can_undo_document(SIM));
        }
    }
}

#[test]
fn rapid_history_publishes_only_the_final_cursor_and_can_cancel_after_compute() {
    let mut app = app_with_preview();
    let initial = model(&app).clone();
    for delta in [3., 4.] {
        let change = edit(&mut app, Action::SimAdjustLoad(delta));
        publish(&mut app, change);
    }
    let current = model(&app).clone();
    let status = app.document_undo_status(SIM);
    assert_eq!(status.undo_len, 2);
    let bytes = report(&app).unwrap();
    for cancel in [true, false] {
        app.handle_event(HostEvent::Undo).unwrap();
        let one = job(&app);
        app.handle_event(HostEvent::Undo).unwrap();
        let both = job(&app);
        assert_ne!(one, both);
        wait(&app, both);
        assert_unchanged(&app, &current);
        assert_eq!(app.document_undo_status(SIM), status);
        assert_eq!(report(&app).unwrap(), bytes);
        if cancel {
            assert!(app.cancel_background_action(JOB));
        }
        publish(&mut app, both);
        if cancel {
            assert_unchanged(&app, &current);
            assert_eq!(app.document_undo_status(SIM), status);
            assert_eq!(report(&app).unwrap(), bytes);
        } else {
            assert_eq!(model(&app).load_kn, initial.load_kn);
            assert_eq!(model(&app).max_deflection_mm, initial.max_deflection_mm);
            assert_eq!(app.document_undo_status(SIM).redo_len, 2);
            assert_ne!(report(&app).unwrap(), bytes);
        }
    }
    app.handle_event(HostEvent::Redo).unwrap();
    app.handle_event(HostEvent::Redo).unwrap();
    let forward = job(&app);
    publish(&mut app, forward);
    assert_eq!(model(&app).load_kn, current.load_kn);
    assert_eq!(model(&app).profile_y, current.profile_y);
    assert_eq!(app.document_undo_status(SIM), status);
}

#[test]
fn saving_the_accepted_beam_and_branching_from_a_pending_undo_keep_their_own_positions() {
    let mut app = app_with_preview();
    let first = edit(&mut app, Action::SimAdjustLoad(2.));
    publish(&mut app, first);
    let accepted = model(&app).clone();
    let next = edit(&mut app, Action::SimAdjustLoad(3.));
    app.mark_document_saved(SIM);
    assert!(!app.document_undo_status(SIM).dirty);
    publish(&mut app, next);
    assert_eq!(model(&app).load_kn, accepted.load_kn + 3.);
    assert!(app.document_undo_status(SIM).dirty);
    app.handle_event(HostEvent::Undo).unwrap();
    let branch = edit(&mut app, Action::SimAdjustStiffness(5.));
    publish(&mut app, branch);
    assert_eq!(model(&app).load_kn, accepted.load_kn);
    assert_eq!(model(&app).stiffness_gpa, accepted.stiffness_gpa + 5.);
    assert!(!app.can_redo_document(SIM));
    assert_eq!(app.document_undo_status(SIM).undo_len, 2);
    app.handle_event(HostEvent::Undo).unwrap();
    let back = job(&app);
    publish(&mut app, back);
    assert!(!app.document_undo_status(SIM).dirty);
    assert_eq!(model(&app).profile_y, accepted.profile_y);
}

#[test]
fn opposing_edits_during_undo_keep_the_history_move_and_its_redo() {
    let mut app = app_with_preview();
    let original = model(&app).clone();
    let change = edit(&mut app, Action::SimAdjustLoad(2.));
    publish(&mut app, change);
    app.handle_event(HostEvent::Undo).unwrap();
    edit(&mut app, Action::SimAdjustStiffness(5.));
    let last = edit(&mut app, Action::SimAdjustStiffness(-5.));
    publish(&mut app, last);
    assert_eq!(model(&app).load_kn, original.load_kn);
    assert_eq!(model(&app).stiffness_gpa, original.stiffness_gpa);
    assert_eq!(model(&app).profile_y, original.profile_y);
    assert_eq!(app.document_undo_status(SIM).undo_len, 0);
    assert_eq!(app.document_undo_status(SIM).redo_len, 1);
    assert!(report(&app).is_some());
}

#[test]
fn redo_does_not_discard_an_edit_from_an_accepted_or_pending_undo() {
    for finish_undo in [false, true] {
        let mut app = app_with_preview();
        let initial = model(&app).clone();
        let first = edit(&mut app, Action::SimAdjustLoad(3.));
        publish(&mut app, first);
        app.handle_event(HostEvent::Undo).unwrap();
        if finish_undo {
            let back = job(&app);
            publish(&mut app, back);
            assert!(app.can_redo_document(SIM));
        }
        let retained = app.document_undo_status(SIM);
        let branch = edit(&mut app, Action::SimAdjustStiffness(5.));
        wait(&app, branch);
        app.handle_event(HostEvent::Redo).unwrap();
        assert_eq!(job(&app), branch);
        assert_eq!(app.document_undo_status(SIM), retained);
        publish(&mut app, branch);
        assert_eq!(model(&app).load_kn, initial.load_kn);
        assert_eq!(model(&app).stiffness_gpa, initial.stiffness_gpa + 5.);
        assert_eq!(app.document_undo_status(SIM).undo_len, 1);
        assert!(!app.can_redo_document(SIM));
    }
}

#[test]
fn study_reset_retires_a_ready_proposal_even_at_an_identical_revision() {
    let mut app = rail();
    let before = study_bytes(&app);
    let pending = edit(&mut app, Action::StudyCommand("study_length 100"));
    wait(&app, pending);
    app.run_script_text("study_reset").unwrap();
    assert_eq!(study_bytes(&app), before);
    publish(&mut app, pending);
    assert_eq!(study_bytes(&app), before);
    assert_eq!(app.study_project().unwrap().generation(), 1);
}
