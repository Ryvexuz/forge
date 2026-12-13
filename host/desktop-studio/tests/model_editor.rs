use desktop_studio::{DesktopStudioApp, studio_shell::StudioId};
use std::{fs, path::PathBuf};

fn path(label: &str) -> PathBuf {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    foundation::native::resolve_scratch_dir(None).join(format!(
        "studio model {} {nonce} {label}.model",
        std::process::id()
    ))
}

fn studio() -> DesktopStudioApp {
    let mut app = DesktopStudioApp::new();
    app.paused = true;
    app.use_gpu_two_pass = false;
    println!("ADAPTER={}", app.gpu_adapter_name());
    app
}

fn viewport(app: &mut DesktopStudioApp) -> Vec<u32> {
    app.step_and_render().unwrap();
    let fb = app.framebuffer();
    (190..540)
        .flat_map(|y| {
            let x = y * fb.width() + 610;
            fb.pixels()[x..x + 360].iter().copied()
        })
        .collect()
}

#[test]
fn model_panel_does_real_work_and_cannot_edit_a_different_view() {
    let mut app = studio();
    let terrain = viewport(&mut app);
    assert!(app.click_mode_ui(60, 160).unwrap());
    assert_eq!(app.dag().source_tri_count, 36);
    let building = viewport(&mut app);
    assert_ne!(terrain, building);
    assert!(app.click_mode_ui(206, 160).unwrap());
    assert_eq!(app.dag().source_tri_count, 216);
    let smooth = viewport(&mut app);
    let changed = building.iter().zip(&smooth).filter(|(x, y)| x != y).count();
    println!("subdivision changed {changed} pixels");
    assert!(changed > 100);
    assert!(app.click_mode_ui(60, 192).unwrap());
    assert_eq!(app.dag().source_tri_count, 36);
    assert_eq!(viewport(&mut app), building);
    assert!(app.click_mode_ui(206, 192).unwrap());
    assert_eq!(viewport(&mut app), smooth);
    app.select_studio(StudioId::ImageTexture);
    assert!(app.run_script_text("model_undo").is_err());
    app.select_studio(StudioId::Dcc);
    app.load_hero_mesh_to_visbuffer().unwrap();
    let hero_count = app.dag().source_tri_count;
    assert!(app.hero_mesh_active);
    assert!(app.run_script_text("model_set floors 2").is_err());
    assert!(app.run_script_text("model_undo").is_err());
    assert!(app.hero_mesh_active);
    assert_eq!(app.dag().source_tri_count, hero_count);
    app.run_script_text("model_show").unwrap();
    assert!(!app.hero_mesh_active);
    assert_eq!(viewport(&mut app), smooth);
}

#[test]
fn editable_stroke_and_redo_survive_a_restart() {
    let mut app = studio();
    app.run_script_text("model_new\nmodel_set width 6.5\nmodel_set floors 1\nmodel_subdivide 1")
        .unwrap();
    assert_eq!(app.dag().source_tri_count, 72);
    let geometry = viewport(&mut app);
    app.run_script_text(
        "model_dab -2.347222328186035 0.4166666567325592 -2.347222328186035 0.14 0.06 0.5",
    )
    .unwrap();
    let out = path("stroke");
    let save = format!("model_save {}", out.display());
    app.run_script_text(&save).unwrap();
    let stroke = fs::read_to_string(&out).unwrap();
    assert!(stroke.starts_with("schema=model_scene_v1\n"));
    assert!(stroke.contains("width 6.5\nfloors 1\nsubdivide 1\ndab "));
    app.run_script_text("model_undo").unwrap();
    app.run_script_text(&save).unwrap();
    let undone = fs::read_to_string(&out).unwrap();
    assert_ne!(stroke, undone);
    drop(app);
    let mut open = studio();
    open.run_script_text(&format!("model_open {}", out.display()))
        .unwrap();
    assert_eq!(viewport(&mut open), geometry);
    open.run_script_text("model_redo").unwrap();
    open.run_script_text(&save).unwrap();
    assert_eq!(fs::read_to_string(&out).unwrap(), stroke);
    let q = open.run_script_text("query model").unwrap();
    assert_eq!(q.queries.len(), 1);
    assert!(q.queries[0].1.contains("triangles=72") && q.queries[0].1.contains("undo=4"));
    println!("reopened {}", q.queries[0].1);
}

#[test]
fn failures_leave_the_live_model_and_history_unchanged() {
    let mut app = studio();
    app.run_script_text("model_new\nmodel_set floors 2")
        .unwrap();
    let before = viewport(&mut app);
    let corrupt = path("broken");
    fs::write(&corrupt, b"schema=model_scene_v1\ntruncated").unwrap();
    let expected = app.run_script_text("query model").unwrap();
    for line in [
        "model_set width NaN",
        "model_subdivide 999",
        "model_set floors 0",
        "model_dab 100 100 100 1 0.5 1",
        "model_set floors 2 trailing",
        "model_redo",
        &format!("model_open {}", corrupt.display()),
    ] {
        assert!(app.run_script_text(line).is_err(), "{line}");
        assert_eq!(app.run_script_text("query model").unwrap(), expected);
    }
    assert_eq!(viewport(&mut app), before);
    let package = path("package");
    assert!(app.export_portable_game_package(&package, None).is_err());
    assert!(!package.exists());
    app.run_script_text("model_undo").unwrap();
    assert_eq!(app.dag().source_tri_count, 36);
}

#[test]
fn native_controls_keep_model_history_and_session_distinct() {
    use desktop_studio::win32_host::HostEvent as E;
    let mut app = studio();
    app.handle_event(E::ViewportPointerDown {
        x: 60,
        y: 160,
        right_button: false,
        shift: false,
    })
    .unwrap();
    app.handle_event(E::ViewportPointerUp).unwrap();
    app.run_script_text("model_set floors 4").unwrap();
    assert_eq!(app.dag().source_tri_count, 48);
    assert!(app.handle_event(E::Undo).unwrap());
    assert_eq!(app.dag().source_tri_count, 36);
    assert!(app.handle_event(E::Undo).unwrap());
    assert!(app.handle_event(E::Redo).unwrap());
    assert_eq!(app.dag().source_tri_count, 48);
    for event in [
        E::ToggleSculptMode,
        E::CyclePlacementTool,
        E::TogglePathTraced,
        E::ToggleAdaptive,
        E::DeleteSelected,
        E::PackagePortableGame,
    ] {
        assert!(app.handle_event(event).unwrap());
        assert_eq!(app.dag().source_tri_count, 48);
    }
    assert!(app.adaptive_enabled);
    assert!(app.run_script_text("model_new").is_err());
    app.select_studio(StudioId::ImageTexture);
    let other = path("separate").with_extension("bssession");
    app.save_session_to_path(&other).unwrap();
    assert!(fs::read(&other).unwrap().starts_with(b"BSSESSION "));
    app.select_studio(StudioId::Dcc);
    assert_eq!(app.dag().source_tri_count, 48);
}

#[test]
fn failed_or_conflicting_save_does_not_destroy_a_model() {
    let mut app = studio();
    app.run_script_text("model_new").unwrap();
    let out = path("concurrent");
    let save = format!("model_save {}", out.display());
    app.run_script_text(&save).unwrap();
    let orig = fs::read(&out).unwrap();
    app.run_script_text("model_set width 7").unwrap();
    let pending = app.run_script_text("query model").unwrap();
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        let _held = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&out)
            .unwrap();
        assert!(app.run_script_text(&save).is_err());
        assert_eq!(fs::read(&out).unwrap(), orig);
    }
    fs::write(&out, b"external change").unwrap();
    assert!(app.run_script_text(&save).is_err());
    assert_eq!(fs::read(&out).unwrap(), b"external change");
    assert_eq!(app.run_script_text("query model").unwrap(), pending);
    let second = path("copy");
    app.run_script_text(&format!("model_save {}", second.display()))
        .unwrap();
    assert_ne!(fs::read(&second).unwrap(), orig);
    let huge = fs::read_to_string(&second).unwrap().replacen(
        ",3f800000 3f800000 3f800000",
        ",60ad78ec 3f800000 3f800000",
        1,
    );
    let invalid = path("extreme");
    fs::write(&invalid, huge).unwrap();
    let error = app
        .run_script_text(&format!("model_open {}", invalid.display()))
        .unwrap_err();
    assert!(error.contains("invalid world position"), "{error}");
    assert_eq!(app.run_script_text("query model").unwrap(), pending);
    assert!(
        app.run_script_text(&format!("model_open {}", out.display()))
            .is_err()
    );
    assert_eq!(app.run_script_text("query model").unwrap(), pending);
}
