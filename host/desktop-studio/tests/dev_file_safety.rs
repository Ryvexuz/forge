use desktop_studio::studio_shell::DevWorkspaceState;
use std::fs;
use std::path::PathBuf;

fn fixture(label: &str, bytes: &[u8]) -> (PathBuf, PathBuf, DevWorkspaceState) {
    let root = foundation::native::resolve_scratch_dir(None).join(format!(
        "dev-save-{}-{label}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let first = root.join("core/first");
    let second = root.join("platform/second");
    fs::create_dir_all(first.join("src")).unwrap();
    fs::create_dir_all(&second).unwrap();
    for dir in [&first, &second] {
        fs::write(dir.join("Cargo.toml"), "[package]\n").unwrap();
    }
    let path = first.join("src/lib.rs");
    fs::write(&path, bytes).unwrap();
    let mut dev = DevWorkspaceState::default();
    assert_eq!(dev.scan_workspace(&root).unwrap(), 2);
    dev.select_file(1, &root);
    (root, path, dev)
}

#[test]
fn complete_reads_preserve_bytes_and_repeated_saves() {
    for (i, s) in ["", "no newline", "é\r\n世界\r\n", "x\nz\r\nt", "\n\n"]
        .iter()
        .enumerate()
    {
        let (root, path, mut dev) = fixture(&format!("roundtrip-{i}"), s.as_bytes());
        dev.save_current_file(&root).unwrap();
        assert_eq!(fs::read(&path).unwrap(), s.as_bytes());
        for prefix in ["/", "//"] {
            dev.insert_char('/');
            assert_eq!(dev.save_current_file(&root).unwrap(), path);
            assert_eq!(fs::read_to_string(&path).unwrap(), format!("{prefix}{s}"));
            assert!(!dev.dirty);
        }
    }
}

#[test]
fn unreadable_input_never_becomes_source_text() {
    let original = b"// invalid \xff\n";
    let (root, path, mut dev) = fixture("decode", original);
    dev.toggle_editing();
    dev.insert_char('x');
    dev.insert_newline();
    dev.backspace();
    assert!(!dev.editing && !dev.dirty);
    assert!(dev.save_current_file(&root).is_err());
    assert_eq!(fs::read(&path).unwrap(), original);
    fs::write(&path, "repaired").unwrap();
    dev.select_file(1, &root);
    dev.insert_char('!');
    dev.save_current_file(&root).unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"!repaired");
}

#[test]
fn preview_limit_does_not_truncate_and_exact_limit_is_editable() {
    let full = "x\n".repeat(32_768);
    let long = format!("{full}KEEP\n");
    let (root, path, mut dev) = fixture("long", long.as_bytes());
    dev.toggle_editing();
    dev.insert_char('!');
    assert!(dev.save_current_file(&root).is_err());
    assert_eq!(fs::read(&path).unwrap(), long.as_bytes());
    fs::write(&path, &full).unwrap();
    dev.select_file(1, &root);
    dev.insert_char('!');
    dev.save_current_file(&root).unwrap();
    assert_eq!(fs::read_to_string(path).unwrap(), format!("!{full}"));
}

#[test]
fn diagnostic_jump_rescan_and_file_switch_restore_separate_drafts() {
    let (root, path, mut dev) = fixture("drafts", b"one\r\ntwo");
    dev.cursor_end();
    dev.insert_newline();
    dev.insert_char('!');
    dev.last_output_lines = vec![" --> platform/second/Cargo.toml:1:1".into()];
    dev.jump_to_first_error(&root).unwrap();
    assert_eq!(dev.edit_lines[0], "[package]");
    dev.insert_char('#');
    dev.scan_workspace(&root).unwrap();
    assert!(!dev.dirty);
    dev.select_file(1, &root);
    assert!(dev.dirty);
    assert_eq!((dev.cursor_line, dev.cursor_col), (1, 1));
    assert!(dev.undo_edit());
    assert_eq!(dev.edit_lines[1], "");
    assert!(dev.redo_edit());
    dev.save_current_file(&root).unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"one\r\n!\r\ntwo");
    dev.select_crate(1, &root);
    assert!(dev.dirty);
    assert_eq!(dev.edit_lines[0], "#[package]");
    dev.save_current_file(&root).unwrap();
    assert_eq!(
        fs::read(root.join("platform/second/Cargo.toml")).unwrap(),
        b"#[package]\n"
    );
}

#[test]
fn external_change_after_navigation_preserves_both_versions() {
    let (root, path, mut dev) = fixture("external", b"before");
    dev.insert_char('!');
    dev.select_file(0, &root);
    fs::write(&path, "remote").unwrap();
    dev.select_file(1, &root);
    assert!(dev.save_current_file(&root).is_err());
    assert_eq!(fs::read(&path).unwrap(), b"remote");
    assert_eq!(dev.edit_lines[0], "!before");
    assert!(dev.dirty);
    assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
    fs::write(&path, "before").unwrap();
    dev.save_current_file(&root).unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"!before");
}

#[test]
fn undo_to_original_allows_reloading_an_external_change() {
    let (root, path, mut dev) = fixture("reload", b"one");
    dev.insert_char('!');
    fs::write(&path, "two").unwrap();
    assert!(dev.save_current_file(&root).is_err());
    assert!(dev.undo_edit());
    assert!(!dev.dirty);
    dev.select_file(0, &root);
    dev.select_file(1, &root);
    assert_eq!(dev.edit_lines[0], "two");
    assert_eq!(fs::read(path).unwrap(), b"two");
}

#[test]
fn missing_or_retargeted_source_cannot_be_overwritten() {
    let (root, path, mut dev) = fixture("missing", b"[package]\n");
    dev.insert_char('!');
    dev.selected_file_idx = 0;
    assert!(dev.save_current_file(&root).is_err());
    assert_eq!(
        fs::read(root.join("core/first/Cargo.toml")).unwrap(),
        b"[package]\n"
    );
    dev.selected_file_idx = 1;
    let moved = path.with_extension("moved");
    fs::rename(&path, &moved).unwrap();
    assert!(dev.save_current_file(&root).is_err());
    assert!(!path.exists() && dev.dirty);
    assert_eq!(fs::read(moved).unwrap(), b"[package]\n");
}

#[test]
fn backspace_and_undo_preserve_mixed_line_endings() {
    let (root, path, mut dev) = fixture("mixed", b"a\r\nb\nc");
    dev.move_cursor(1);
    dev.backspace();
    dev.save_current_file(&root).unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"ab\nc");
    assert!(dev.undo_edit());
    dev.save_current_file(&root).unwrap();
    assert_eq!(fs::read(path).unwrap(), b"a\r\nb\nc");
}

#[test]
fn read_only_destination_keeps_the_draft_and_allows_retry() {
    let (root, path, mut dev) = fixture("readonly", b"unchanged");
    dev.insert_char('!');
    let permissions = fs::metadata(&path).unwrap().permissions();
    let mut locked = permissions.clone();
    locked.set_readonly(true);
    fs::set_permissions(&path, locked).unwrap();
    let result = dev.save_current_file(&root);
    fs::set_permissions(&path, permissions).unwrap();
    assert!(result.is_err());
    assert_eq!(fs::read(&path).unwrap(), b"unchanged");
    assert!(dev.dirty);
    dev.save_current_file(&root).unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"!unchanged");
}

#[test]
fn same_length_external_edit_keeps_mixed_unicode_draft_and_history() {
    let original = "αβ\r\nδ\n🙂";
    let external = "αβ\r\nε\n🙂";
    let (root, path, mut dev) = fixture("mixed-unicode", original.as_bytes());
    dev.cursor_end();
    dev.backspace();
    dev.insert_char('!');
    dev.select_file(0, &root);
    fs::write(&path, external).unwrap();
    dev.select_file(1, &root);
    let err = dev.save_current_file(&root).unwrap_err();
    assert!(err.contains("changed on disk"), "{err}");
    assert_eq!(fs::read(&path).unwrap(), external.as_bytes());
    assert_eq!(dev.edit_lines, ["α!", "δ", "🙂"]);
    assert!(dev.dirty);
    assert!(dev.undo_edit());
    assert_eq!(dev.edit_lines[0], "α");
    assert!(dev.redo_edit());
    fs::write(&path, original).unwrap();
    dev.save_current_file(&root).unwrap();
    assert_eq!(fs::read(&path).unwrap(), "α!\r\nδ\n🙂".as_bytes());
    assert!(dev.undo_edit() && dev.dirty);
    assert!(dev.redo_edit() && !dev.dirty);
    assert!(dev.undo_edit() && dev.undo_edit());
    dev.save_current_file(&root).unwrap();
    assert_eq!(fs::read(&path).unwrap(), original.as_bytes());
}

#[cfg(windows)]
#[test]
fn sharing_violation_during_replace_leaves_no_partial_file_and_retries() {
    use std::os::windows::fs::OpenOptionsExt;
    let (root, path, mut dev) = fixture("locked", b"one\r\ntwo\n");
    dev.insert_char('#');
    let lock = fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&path)
        .unwrap();
    let err = dev.save_current_file(&root).unwrap_err();
    assert!(err.contains("cannot replace source"), "{err}");
    assert_eq!(fs::read(&path).unwrap(), b"one\r\ntwo\n");
    assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
    assert!(dev.dirty);
    assert_eq!(dev.edit_lines[0], "#one");
    drop(lock);
    dev.save_current_file(&root).unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"#one\r\ntwo\n");
    assert!(dev.undo_edit());
    dev.save_current_file(&root).unwrap();
    assert_eq!(fs::read(path).unwrap(), b"one\r\ntwo\n");
}

#[test]
fn failed_keyboard_and_button_saves_keep_the_window_and_draft_alive() {
    use desktop_studio::DesktopStudioApp;
    use desktop_studio::modes_ui::{DEV_SAVE_BTN, ModeUiAction};
    use desktop_studio::studio_shell::StudioId;
    use desktop_studio::win32_host::HostEvent;

    let (_, path, mut dev) = fixture("events", b"original");
    dev.insert_char('!');
    dev.selected_file_idx = usize::MAX;
    let mut app = DesktopStudioApp::new();
    app.workspace.interactive.dev = dev;
    app.select_studio(StudioId::DevSelfHost);
    assert!(
        app.execute_mode_ui_action(ModeUiAction::DevSaveFile)
            .is_err()
    );
    assert!(app.handle_event(HostEvent::DevSaveFile).unwrap());
    assert!(app.mode_status.starts_with("Save failed"));
    app.workspace.interactive.dev.save_error = None;
    assert!(
        app.click_mode_ui(DEV_SAVE_BTN.x + 2, DEV_SAVE_BTN.y + 2)
            .unwrap()
    );
    let current = &app.workspace.interactive.dev;
    assert!(
        current
            .save_error
            .as_deref()
            .unwrap()
            .starts_with("Save failed")
    );
    assert!(current.dirty);
    assert_eq!(current.edit_lines[0], "!original");
    assert_eq!(fs::read(path).unwrap(), b"original");
}
