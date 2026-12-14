use desktop_studio::{DesktopStudioApp, modes_ui::ModeUiAction, studio_shell::StudioId};
use std::{env, fs, process::Command};

fn app() -> DesktopStudioApp {
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::DevSelfHost);
    app
}

// Run in a child so the real checkout and other tests never share a working directory.
#[test]
fn bookmark_reopens_saved_source_and_refuses_stale_or_dirty_buffers() {
    const CHILD: &str = "STUDIO_DEV_SESSION_FIXTURE";
    if env::var_os(CHILD).is_none() {
        let dir = foundation::native::resolve_scratch_dir(None).join(format!(
            "dev-session-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let root = dir.join("projects/forge");
        let pkg = root.join("core/widget");
        fs::create_dir_all(pkg.join("src")).unwrap();
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers=['core/widget']\n",
        )
        .unwrap();
        fs::write(
            pkg.join("Cargo.toml"),
            "[package]\nname='widget'\nversion='0.1.0'\n",
        )
        .unwrap();
        fs::write(pkg.join("src/lib.rs"), "// α\npub fn café() {}\n").unwrap();
        for action in ["store", "load"] {
            let status = Command::new(env::current_exe().unwrap())
                .current_dir(&dir)
                .env(CHILD, action)
                .env("FORGE_SCRATCH_DIR", &dir)
                .args([
                    "--exact",
                    "bookmark_reopens_saved_source_and_refuses_stale_or_dirty_buffers",
                    "--nocapture",
                ])
                .status()
                .unwrap();
            assert!(status.success(), "{action}");
        }
        return;
    }
    let mut a = app();
    let path = "projects/forge/core/widget/src/lib.rs";
    let here = env::current_dir().unwrap();
    assert_eq!(
        here,
        std::path::PathBuf::from(env::var_os("FORGE_SCRATCH_DIR").unwrap())
    );
    assert!(
        here.file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("dev-session-")
    );
    assert_eq!(
        fs::read_to_string(path).unwrap(),
        "// α\npub fn café() {}\n"
    );
    if env::var(CHILD).unwrap() == "store" {
        a.execute_mode_ui_action(ModeUiAction::DevScanWorkspace)
            .unwrap();
        a.execute_mode_ui_action(ModeUiAction::DevNextFile).unwrap();
        let dev = &mut a.workspace.interactive.dev;
        assert_eq!(dev.find_next("café"), Some(1));
        dev.move_col(4);
        dev.toggle_editing();
        assert!(a.click_mode_ui(88, 396).unwrap());
        assert!(a.mode_status.contains("Bookmarked"), "{}", a.mode_status);
        return;
    }
    assert!(a.click_mode_ui(244, 396).unwrap());
    let dev = &mut a.workspace.interactive.dev;
    assert_eq!(dev.files[dev.selected_file_idx], "src/lib.rs");
    assert_eq!((dev.cursor_line, dev.cursor_col), (1, "pub fn café".len()));
    assert_eq!(dev.search_query, "café");
    assert!(dev.editing);
    dev.insert_char('X');
    a.execute_mode_ui_action(ModeUiAction::DevPrevFile).unwrap();
    assert!(a.handle_event(desktop_studio::win32_host::HostEvent::Close).unwrap());
    a.step_and_render().unwrap();
    assert!(a.handle_event(desktop_studio::win32_host::HostEvent::TextEscape).unwrap());
    assert!(a.click_mode_ui(244, 396).unwrap());
    assert!(a.mode_status.contains("draft"), "{}", a.mode_status);
    a.execute_mode_ui_action(ModeUiAction::DevNextFile).unwrap();
    assert_eq!(
        a.workspace.interactive.dev.edit_lines[1],
        "pub fn caféX() {}"
    );
    let mut fresh = app();
    // Entering Dev scans the workspace and initially selects the manifest.
    let before = fresh.workspace.interactive.dev.clone();
    assert_eq!(before.files[before.selected_file_idx], "Cargo.toml");
    fs::write(path, "// β\npub fn café() {}\n").unwrap();
    assert!(fresh.click_mode_ui(244, 396).unwrap());
    assert!(
        fresh.mode_status.contains("changed"),
        "{}",
        fresh.mode_status
    );
    let after = &fresh.workspace.interactive.dev;
    assert_eq!(after.files, before.files);
    assert_eq!(after.selected_file_idx, before.selected_file_idx);
    assert_eq!(after.edit_lines, before.edit_lines);

    let file = fs::read_dir(&here)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|p| p.extension().is_some_and(|ext| ext == "bookmark"))
        .unwrap();
    let mut data = fs::read(&file).unwrap();
    let index = data.iter().position(|&b| b == b'[').unwrap();
    data[index] ^= 1;
    fs::write(&file, data).unwrap();
    let error = fresh
        .execute_mode_ui_action(ModeUiAction::DevReopen)
        .unwrap_err();
    assert_eq!(error, "Bookmark changed");
    assert_eq!(
        fresh.workspace.interactive.dev.edit_lines,
        before.edit_lines
    );
}
