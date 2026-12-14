use desktop_studio::{
    DesktopStudioApp as App,
    modes_ui::ModeUiAction as Action,
    session::{StudioSessionData, recovery::Recovery},
    studio_shell::StudioId,
    win32_host::HostEvent,
};
use std::{
    fs,
    path::PathBuf,
    process::Command,
    time::{Duration, Instant},
};

fn project() -> PathBuf {
    let path = foundation::native::resolve_scratch_dir(None).join(format!(
        "recovery-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&path).unwrap();
    path.join("scene.bssession")
}

#[test]
fn an_older_editor_cannot_overwrite_a_newer_model_even_with_the_same_size() {
    let path = project();
    let mut first = App::new_cpu_preview();
    first.run_script_text("model_new").unwrap();
    first.save_session_to_path(&path).unwrap();
    let mut second = App::new_cpu_preview();
    second.load_session_from_path(&path).unwrap();
    second.run_script_text("model_set floors 2").unwrap();
    first.run_script_text("model_set floors 3").unwrap();
    first.save_session_to_path(&path).unwrap();
    let changed = fs::read(&path).unwrap();
    let mine = second.capture_project().unwrap().to_text();
    assert_eq!(changed.len(), mine.len());
    assert_ne!(changed, mine.as_bytes());
    let refusal = second.save_session_to_path(&path);
    assert!(
        fs::read(&path).unwrap() == changed,
        "overwrote the other edit"
    );
    assert!(refusal.unwrap_err().contains("changed"));
    assert_eq!(second.capture_project().unwrap().to_text(), mine);
    assert!(second.handle_event(HostEvent::Close).unwrap());
}

fn edit(app: &mut App) {
    app.run_script_text("model_set floors 2\nmodel_subdivide 1\nmodel_undo")
        .unwrap();
    app.select_studio(StudioId::ImageTexture);
    for action in [
        Action::ImageApplyProcGraph,
        Action::ImageCycleColor,
        Action::ImagePaintStart { u: 0.53, v: 0.23 },
    ] {
        app.execute_mode_ui_action(action).unwrap();
    }
}

#[test]
fn reopen_after_interruption_with_paint_model_redo_and_an_unassigned_graph() {
    const CHILD: &str = "STUDIO_RECOVERY_TEST_DIR";
    if let Some(folder) = std::env::var_os(CHILD) {
        let folder = PathBuf::from(folder);
        let path = folder.join("scene.bssession");
        let mut app = App::new_cpu_preview();
        app.load_session_from_path(&path).unwrap();
        let mut r = Recovery::new(&path);
        let now = Instant::now();
        r.update(&app, now, false).unwrap();
        assert!(r.path().is_none());
        app.run_script_text("model_set width 7").unwrap();
        r.update(&app, now, true).unwrap();
        let old = fs::read(r.path().unwrap()).unwrap();
        edit(&mut app);
        let saved_pixels = app.workspace.interactive.paint.pixels.as_flattened();
        fs::write(folder.join("expected.rgba"), saved_pixels).unwrap();
        fs::write(
            folder.join("expected.txt"),
            app.capture_project().unwrap().to_text(),
        )
        .unwrap();
        app.run_script_text("graph_new\ngraph_add image.solid 0 0 0.4\ngraph_add image.blend 20 0 0.75\ngraph_connect 0 1 a").unwrap();
        let pending = app.run_script_text("query graph").unwrap().queries[0]
            .1
            .clone();
        fs::write(folder.join("draft.txt"), pending).unwrap();
        r.update(&app, now + Duration::from_millis(50), true)
            .unwrap();
        assert_eq!(fs::read(r.path().unwrap()).unwrap(), old);
        r.update(&app, now + Duration::from_millis(2010), false)
            .unwrap();
        assert_ne!(fs::read(r.path().unwrap()).unwrap(), old);
        assert!(app.capture_project().is_err());
        assert!(app.handle_event(HostEvent::Close).unwrap());
        // Skip Rust destructors and the normal Studio close path.
        std::process::exit(73);
    }
    let path = project();
    let dir = path.parent().unwrap();
    let mut before = App::new_cpu_preview();
    before.run_script_text("model_new").unwrap();
    before.save_session_to_path(&path).unwrap();
    let original = fs::read(&path).unwrap();
    let status = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "reopen_after_interruption_with_paint_model_redo_and_an_unassigned_graph",
            "--nocapture",
        ])
        .env(CHILD, dir)
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(73));
    assert_eq!(fs::read(&path).unwrap(), original);
    let recovery = dir.join("scene.bssession.recovery-001.bssession");
    let text = fs::read_to_string(&recovery).unwrap();
    assert!(text.starts_with("BSSESSION 5\n"));
    let mut resumed = App::new_cpu_preview();
    resumed.load_session_from_path(&recovery).unwrap();
    let expected_draft = fs::read_to_string(dir.join("draft.txt")).unwrap();
    assert_eq!(
        resumed.run_script_text("query graph").unwrap().queries[0].1,
        expected_draft
    );
    assert!(resumed.run_script_text("graph_assign 1 0").is_err());
    assert!(resumed.capture_project().is_err());
    assert_eq!(
        resumed.workspace.interactive.paint.pixels.as_flattened(),
        fs::read(dir.join("expected.rgba")).unwrap()
    );
    resumed.run_script_text("graph_abort").unwrap();
    assert_eq!(
        resumed.capture_project().unwrap().to_text(),
        fs::read_to_string(dir.join("expected.txt")).unwrap()
    );
    resumed.select_studio(StudioId::Dcc);
    resumed.run_script_text("model_redo").unwrap();
    assert!(
        resumed.run_script_text("query model").unwrap().queries[0]
            .1
            .contains("triangles=144 ")
    );
    resumed
        .save_session_to_path(&dir.join("continued.bssession"))
        .unwrap();
    assert_eq!(fs::read(&path).unwrap(), original);
    assert!(StudioSessionData::from_text(&text[..text.len() - 1]).is_err());
    let damaged = text.replacen("image.solid", "image.blend", 1);
    assert_ne!(damaged, text);
    assert!(StudioSessionData::from_text(&damaged).is_err());
    println!("child exit 73, exact paint, model history and graph recovered");
}

#[test]
fn a_close_conflict_keeps_both_revisions_and_protects_other_recovery_slots() {
    let path = project();
    let mut a = App::new_cpu_preview();
    a.run_script_text("model_new").unwrap();
    a.save_session_to_path(&path).unwrap();
    let mut b = App::new_cpu_preview();
    b.load_session_from_path(&path).unwrap();
    let mut first = Recovery::new(&path);
    a.run_script_text("model_set floors 3").unwrap();
    first.checkpoint(&a).unwrap();
    let first_path = first.path().unwrap().to_owned();
    let first_bytes = fs::read(&first_path).unwrap();
    let mut second = Recovery::new(&path);
    b.run_script_text("model_set floors 4").unwrap();
    second.checkpoint(&b).unwrap();
    let second_path = second.path().unwrap().to_owned();
    assert_ne!(first_path, second_path);
    assert_eq!(fs::read(&first_path).unwrap(), first_bytes);
    first.finish(&a).unwrap();
    assert_eq!(fs::read(&path).unwrap(), first_bytes);
    assert!(!first_path.exists());
    b.run_script_text("model_set width 6.5").unwrap();
    let mine = b.capture_project().unwrap().to_text();
    assert!(second.finish(&b).unwrap_err().contains("--session"));
    assert_eq!(fs::read_to_string(&second_path).unwrap(), mine);
    assert_eq!(fs::read(&path).unwrap(), first_bytes);
    fs::write(&second_path, &first_bytes).unwrap();
    b.run_script_text("model_set width 5.5").unwrap();
    assert!(second.checkpoint(&b).unwrap_err().contains("changed"));
    assert_eq!(fs::read(&second_path).unwrap(), first_bytes);
    assert_eq!(fs::read(&path).unwrap(), first_bytes);
}

#[cfg(windows)]
#[test]
fn interrupted_replacement_keeps_the_last_checkpoint_until_retry() {
    use std::os::windows::fs::OpenOptionsExt;
    let path = project();
    let mut app = App::new_cpu_preview();
    app.run_script_text("model_new").unwrap();
    let mut rec = Recovery::new(&path);
    rec.checkpoint(&app).unwrap();
    let file = rec.path().unwrap().to_owned();
    let original = fs::read(&file).unwrap();
    let hold = fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&file)
        .unwrap();
    app.run_script_text("model_subdivide 1").unwrap();
    let pending = app.capture_project().unwrap().to_text();
    assert_ne!(original, pending.as_bytes());
    assert!(rec.checkpoint(&app).is_err());
    assert_eq!(fs::read(&file).unwrap(), original);
    assert!(!path.exists());
    assert_eq!(fs::read_dir(file.parent().unwrap()).unwrap().count(), 1);
    drop(hold);
    rec.checkpoint(&app).unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), pending);
    fs::write(&file, &original).unwrap();
    assert!(rec.checkpoint(&app).unwrap_err().contains("changed"));
    rec.finish(&app).unwrap();
    assert_eq!(fs::read(&file).unwrap(), original);
    assert_eq!(fs::read_to_string(&path).unwrap(), pending);
}

#[test]
fn a_file_created_since_start_is_never_clobbered_by_an_initial_save() {
    let path = project();
    let mut app = App::new_cpu_preview();
    app.run_script_text("model_new").unwrap();
    let mut recovery = Recovery::new(&path);
    let expected = app.capture_project().unwrap().to_text();
    fs::write(&path, b"other writer").unwrap();
    assert!(recovery.finish(&app).unwrap_err().contains("--session"));
    assert_eq!(fs::read(&path).unwrap(), b"other writer");
    assert_eq!(
        fs::read_to_string(recovery.path().unwrap()).unwrap(),
        expected
    );
    assert!(app.handle_event(HostEvent::Close).unwrap());
}

#[test]
fn script_checkpoint_reopens_an_incomplete_draft_without_publishing_it() {
    let path = project();
    let dir = path.parent().unwrap();
    let cli = env!("CARGO_BIN_EXE_broadsword-studio");
    let help = Command::new(cli).arg("--help").output().unwrap();
    assert!(help.status.success());
    assert!(
        String::from_utf8(help.stdout)
            .unwrap()
            .contains("recovery copy")
    );
    let run = |script: &str| {
        let file = dir.join("commands.bs");
        fs::write(&file, script).unwrap();
        let result = Command::new(cli)
            .current_dir(dir)
            .args(["--script", "commands.bs"])
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        String::from_utf8(result.stdout).unwrap()
    };
    let original = run(
        "model_new\nsave_session scene.bssession\ngraph_new\ngraph_add image.solid 0 0 0.125\ncheckpoint_session scene.bssession",
    );
    assert!(
        original.contains("checkpoint=scene.bssession.recovery-001.bssession"),
        "{original}"
    );
    let before = fs::read(&path).unwrap();
    let restored = run(
        "load_session scene.bssession.recovery-001.bssession\nquery graph\ngraph_set 0 value 0.875\nquery graph\ngraph_abort\nmodel_set floors 2\nsave_session continued.bssession",
    );
    assert!(
        restored.contains("0.125") && restored.contains("0.875"),
        "{restored}"
    );
    assert_ne!(fs::read(dir.join("continued.bssession")).unwrap(), before);
    assert_eq!(fs::read(&path).unwrap(), before);
}
