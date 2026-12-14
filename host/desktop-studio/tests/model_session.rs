use desktop_studio::{
    DesktopStudioApp as App, modes_ui::ModeUiAction as Action, session::StudioSessionData,
    studio_shell::StudioId, win32_host::HostEvent,
};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::SystemTime,
};

fn dir() -> PathBuf {
    let dir = foundation::native::resolve_scratch_dir(None).join(format!(
        "model-session-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn summary(app: &mut App, faces: usize, undos: usize, redos: usize) {
    let out = app.run_script_text("query model").unwrap();
    assert_eq!(
        out.queries[0].1,
        format!("triangles={faces} undo={undos} redo={redos}")
    );
    assert_eq!(app.dag().source_tri_count, faces);
}

fn reopen(folder: &Path) {
    let mut app = App::new_cpu_preview();
    app.load_session_from_path(&folder.join("saved.bssession"))
        .unwrap();
    assert_eq!(app.active_studio, StudioId::ImageTexture);
    assert!(app.run_script_text("model_redo").is_err());
    app.select_studio(StudioId::Dcc);
    summary(&mut app, 12, 2, 1);
    app.handle_event(HostEvent::Redo).unwrap();
    summary(&mut app, 72, 3, 0);
    let copy = folder.join("resumed.model");
    app.run_script_text(&format!("model_save {}", copy.display()))
        .unwrap();
    assert_eq!(
        fs::read(copy).unwrap(),
        fs::read(folder.join("expected.model")).unwrap()
    );
    app.handle_event(HostEvent::Undo).unwrap();
    summary(&mut app, 12, 2, 1);
    app.run_script_text("model_set floors 2").unwrap();
    summary(&mut app, 24, 3, 0);
    assert!(app.run_script_text("model_redo").is_err());
    println!("session model replayed and edited");
}

#[test]
fn restart_keeps_editable_history_without_the_original_model_file() {
    const CHILD: &str = "STUDIO_MODEL_SESSION_CHILD";
    if let Some(folder) = std::env::var_os(CHILD) {
        reopen(Path::new(&folder));
        return;
    }
    let folder = dir();
    let path = folder.join("saved.bssession");
    let mut app = App::new_cpu_preview();
    app.run_script_text("model_new\nmodel_set width 6.5\nmodel_set floors 1\nmodel_subdivide 1")
        .unwrap();
    summary(&mut app, 72, 3, 0);
    let original = folder.join("out.model");
    app.run_script_text(&format!("model_save {}", original.display()))
        .unwrap();
    fs::rename(&original, folder.join("expected.model")).unwrap();
    app.handle_event(HostEvent::Undo).unwrap();
    summary(&mut app, 12, 2, 1);
    app.select_studio(StudioId::ImageTexture);
    app.save_session_to_path(&path).unwrap();
    assert!(!original.exists());
    let result = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "restart_keeps_editable_history_without_the_original_model_file",
            "--nocapture",
        ])
        .env(CHILD, &folder)
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    let stdout = String::from_utf8(result.stdout).unwrap();
    assert!(
        stdout.contains("session model replayed and edited"),
        "{stdout}"
    );
    println!("{stdout}");
    assert!(!original.exists());
}

#[test]
fn embedded_model_and_paint_survive_together_and_reject_damage() {
    let folder = dir();
    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::ImageTexture);
    app.execute_mode_ui_action(Action::ImageApplyProcGraph)
        .unwrap();
    app.execute_mode_ui_action(Action::ImageCycleColor).unwrap();
    app.execute_mode_ui_action(Action::ImagePaintStart { u: 0.5, v: 0.5 })
        .unwrap();
    let pixels = app.workspace.interactive.paint.pixels.clone();
    let previous = app.capture_project().unwrap().to_text();
    assert!(previous.starts_with("BSSESSION 2\n"));
    app.select_studio(StudioId::Dcc);
    app.run_script_text("model_new\nmodel_subdivide 1\nmodel_hide")
        .unwrap();
    let path = folder.join("hidden.bssession");
    app.save_session_to_path(&path).unwrap();
    let saved = fs::read_to_string(&path).unwrap();
    assert!(saved.starts_with("BSSESSION 4\n"));
    assert!(saved.contains("schema=model_scene_v1\n"));
    let mut next = App::new_cpu_preview();
    next.load_session_from_path(&path).unwrap();
    assert_eq!(next.workspace.interactive.paint.pixels, pixels);
    assert!(next.run_script_text("model_undo").is_err());
    next.run_script_text("model_show").unwrap();
    summary(&mut next, 216, 1, 0);
    let before = next.capture_project().unwrap().to_text();
    let damaged = saved.replace("schema=model_scene_v1", "schema=model_scene_v0");
    assert!(StudioSessionData::from_text(&damaged).is_err());
    let (body, _) = damaged.rsplit_once("session_sha256=").unwrap();
    let fixed = format!(
        "{body}session_sha256={}\n",
        asset_db::sha256_hex(body.as_bytes())
    );
    fs::write(&path, &fixed).unwrap();
    assert!(next.load_session_from_path(&path).is_err());
    assert_eq!(next.capture_project().unwrap().to_text(), before);
    summary(&mut next, 216, 1, 0);
    let old = StudioSessionData::from_text(&previous).unwrap();
    assert_eq!(old.to_text(), previous);
    assert!(StudioSessionData::from_text(&saved[..saved.len() - 1]).is_err());
}

#[test]
fn replacing_unsaved_geometry_does_not_change_the_live_project() {
    let folder = dir();
    let path = folder.join("one.bssession");
    let mut app = App::new_cpu_preview();
    let base = app.capture_session().to_text();
    assert!(base.starts_with("BSSESSION 1\n"));
    assert_eq!(StudioSessionData::from_text(&base).unwrap().to_text(), base);
    app.run_script_text("model_new").unwrap();
    app.save_session_to_path(&path).unwrap();
    assert!(!app.handle_event(HostEvent::Close).unwrap());
    app.run_script_text("model_set floors 2").unwrap();
    let snapshot = app.capture_project().unwrap().to_text();
    assert!(app.load_session_from_path(&path).is_err());
    assert_eq!(app.capture_project().unwrap().to_text(), snapshot);
    summary(&mut app, 24, 1, 0);
    assert!(app.handle_event(HostEvent::Close).unwrap());
    app.step_and_render().unwrap();
    assert!(app.handle_event(HostEvent::TextEnter).unwrap());
    assert!(app.run_script_text("model_new").is_err());
    app.handle_event(HostEvent::Undo).unwrap();
    summary(&mut app, 36, 0, 1);
    assert!(app.load_session_from_path(&path).is_err());
    app.save_session_to_path(&folder.join("undo.bssession"))
        .unwrap();
    app.load_session_from_path(&path).unwrap();
    summary(&mut app, 36, 0, 0);
}
#[test]
fn authored_graph_and_visible_model_keep_independent_history() {
    let folder = dir();
    let path = folder.join("graph.bssession");
    let external = folder.join("building.model");
    let mut app = App::new_cpu_preview();
    app.run_script_text(
        "graph_new
graph_add image.gradient 0 0
graph_add image.solid 0 80 0.25
graph_add image.blend 150 80 0.5
graph_connect 0 2 a
graph_connect 1 2 b
graph_assign 2 1",
    )
    .unwrap();
    let graph = app.capture_project().unwrap().to_text();
    assert!(graph.starts_with("BSSESSION 3\n"));
    assert_eq!(
        StudioSessionData::from_text(&graph).unwrap().to_text(),
        graph
    );
    let canvas = app.workspace.interactive.paint.pixels.clone();
    app.run_script_text("model_new\nmodel_set floors 1")
        .unwrap();
    app.run_script_text(&format!("model_save {}", external.display()))
        .unwrap();
    let original = fs::read(&external).unwrap();
    app.save_session_to_path(&path).unwrap();
    let saved = fs::read_to_string(&path).unwrap();
    assert!(saved.contains(&graph));
    assert!(!saved.contains("building.model"));
    let mut next = App::new_cpu_preview();
    next.load_session_from_path(&path).unwrap();
    summary(&mut next, 12, 1, 0);
    next.handle_event(HostEvent::Undo).unwrap();
    summary(&mut next, 36, 0, 1);
    assert!(
        next.run_script_text(&format!("model_save {}", external.display()))
            .is_err()
    );
    assert_eq!(fs::read(&external).unwrap(), original);
    assert_eq!(next.workspace.interactive.paint.pixels, canvas);
    assert!(next.capture_project().unwrap().to_text().contains(&graph));
}

#[test]
fn in_memory_snapshots_and_failed_writes_are_not_saves() {
    let folder = dir();
    let mut app = App::new_cpu_preview();
    app.run_script_text("model_new\nmodel_set floors 1")
        .unwrap();
    let data = app.capture_project().unwrap();
    app.apply_session(&data).unwrap();
    summary(&mut app, 12, 1, 0);
    assert!(app.run_script_text("model_new").is_err());
    assert!(app.save_session_to_path(&folder).is_err());
    assert!(app.run_script_text("model_new").is_err());
    let path = folder.join("proof.bssession");
    app.save_session_to_path(&path).unwrap();
    app.run_script_text("model_new").unwrap();
    summary(&mut app, 36, 0, 0);
    let text = fs::read_to_string(&path).unwrap();
    for damaged in [
        text.replacen("model=1 ", "model=2 ", 1),
        text.replacen("model=1 ", "model=1 99999999999", 1),
        text.replace("BSSESSION 1\n", "BSSESSION 4\n"),
    ] {
        assert_ne!(damaged, text);
        let (body, _) = damaged.rsplit_once("session_sha256=").unwrap();
        let fixed = format!(
            "{body}session_sha256={}\n",
            asset_db::sha256_hex(body.as_bytes())
        );
        assert!(StudioSessionData::from_text(&fixed).is_err());
    }
}
