//! Studio rename review and dead-code listing on an isolated, trusted workspace
//! with no dependencies. Resolved renames need a working `rust-analyzer`;
//! without one these tests fail.
use crate::scratch;
use foundation::path::Canonical as _;

use desktop_studio::{
    DesktopStudioApp as App,
    modes_ui::{
        DEV_DEAD_CODE, DEV_EDIT_BTN, DEV_FILE_NEXT_BTN, DEV_JMP_ERR_BTN, DEV_RENAME, ModeUiAction,
        UiRect, resolve_forge_and_repo_roots,
    },
    project_docs::dev_workspace,
    studio_shell::StudioId,
    win32_host::{HostEvent as Event, HostKey, translate_key_down},
};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

const LIB: &str = "pub fn draw() -> u8 { 7 }\r\npub mod other;\n// é draw remains in comments\r\npub enum Kind { A }";
const MAIN: &str = "fn main() { let _ = widget::draw(); println!(\"draw()\"); }\n";
const OTHER: &str = "pub fn count() -> u8 { let draw = 5; draw }\r\n";
const CHILD: &str = "STUDIO_RENAME_FIXTURE";
const ENTER: usize = 0x0D;
const ESC: usize = 0x1B;
const DOWN: usize = 0x28;

struct Checkout(PathBuf);

impl Drop for Checkout {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// The actual workspace resolver starts at the process's current directory.
// Keep the parent test runner and every other test's checkout untouched.
fn isolated(name: &str, case: impl FnOnce(&Path, &mut App)) {
    isolated_with(name, true, case);
}

// `tools: false` starts the child with an empty PATH, so no rust-analyzer.
fn isolated_with(name: &str, tools: bool, case: impl FnOnce(&Path, &mut App)) {
    if let Some(dir) = env::var_os(CHILD) {
        let root = PathBuf::from(dir).join("projects/forge");
        assert_eq!(resolve_forge_and_repo_roots().unwrap().0, root);
        let src = root.join("core/widget/src");
        assert_original(&src);
        let mut app = App::new_cpu_preview();
        send(&mut app, Event::SelectStudio(StudioId::DevSelfHost));
        click(&mut app, DEV_FILE_NEXT_BTN);
        click(&mut app, DEV_EDIT_BTN);
        assert!(app.is_dev_text_editing());
        key(&mut app, b'F' as usize, true);
        for _ in 0..3 {
            key(&mut app, 0x27, false);
        }
        let dev = &app.workspace.interactive.dev;
        assert_eq!(dev.files[dev.selected_file_idx], "src/lib.rs");
        assert_eq!((dev.cursor_line, dev.cursor_col), (0, 7));
        case(&src, &mut app);
        return;
    }
    let checkout = Checkout(scratch::create_dir(env::temp_dir(), "dev-rename"));
    let dir = checkout.0.canonical().unwrap();
    let root = dir.join("projects/forge");
    let src = root.join("core/widget/src");
    fs::create_dir_all(&src).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"core/widget\"]\nresolver = \"2\"\n",
    )
    .unwrap();
    fs::write(
        src.parent().unwrap().join("Cargo.toml"),
        "[package]\nname = \"widget\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    fs::write(src.join("lib.rs"), LIB).unwrap();
    fs::write(src.join("main.rs"), MAIN).unwrap();
    fs::write(src.join("other.rs"), OTHER).unwrap();
    let mut child = Command::new(env::current_exe().unwrap());
    child
        .current_dir(&dir)
        .env(CHILD, &dir)
        .env("FORGE_SCRATCH_DIR", &dir)
        .env("CARGO_TARGET_DIR", dir.join("target"))
        .args([
            "--exact",
            &crate::child_test::exact(module_path!(), name),
            "--nocapture",
        ]);
    if !tools {
        let empty = dir.join("no-tools");
        fs::create_dir(&empty).unwrap();
        child.env("PATH", empty);
    }
    let status = child.status().unwrap();
    assert!(status.success(), "isolated {name} failed");
}

fn assert_original(src: &Path) {
    for (file, expected) in [("lib.rs", LIB), ("main.rs", MAIN), ("other.rs", OTHER)] {
        assert_eq!(
            fs::read(src.join(file)).unwrap(),
            expected.as_bytes(),
            "{file}"
        );
    }
}

fn send(app: &mut App, event: Event) {
    assert!(app.handle_event(event).unwrap(), "{event:?}");
}

fn click(app: &mut App, rect: UiRect) {
    let (x, y) = (rect.x + rect.w / 2, rect.y + rect.h / 2);
    for event in [
        Event::Click { x, y },
        Event::ViewportPointerDown {
            x,
            y,
            right_button: false,
            shift: false,
        },
        Event::ViewportPointerUp,
    ] {
        send(app, event);
    }
}

fn key(app: &mut App, vk: usize, ctrl: bool) {
    send(
        app,
        translate_key_down(HostKey {
            vk,
            ctrl,
            captured: true,
            ..Default::default()
        })
        .unwrap(),
    );
}

fn type_name(app: &mut App, name: &str) {
    for ch in name.chars() {
        send(app, Event::TextChar(ch));
    }
    key(app, ENTER, false);
}

/// Steps frames until the background planning job has been applied.
fn planned(app: &mut App) {
    let deadline = Instant::now() + Duration::from_secs(120);
    while app.dev_rename_running() {
        assert!(
            Instant::now() < deadline,
            "rename planning hung: {}",
            app.mode_status
        );
        std::thread::sleep(Duration::from_millis(20));
        app.step_and_render().unwrap();
    }
}

/// Types the replacement and waits for what planning answers.
fn plan_name(app: &mut App, name: &str) {
    type_name(app, name);
    planned(app);
}

fn status(app: &App, expected: &str) {
    assert!(
        app.mode_status.contains(expected),
        "expected {expected:?} in {:?}",
        app.mode_status
    );
}

fn preview(app: &mut App) {
    click(app, DEV_RENAME);
    type_name(app, "draw");
    plan_name(app, "render");
    status(app, "2 of 2");
    status(app, "rust-analyzer checked");
    app.step_and_render().unwrap();
}

#[test]
fn button_never_uses_find_and_cancel_preserves_the_editor() {
    isolated(
        "button_never_uses_find_and_cancel_preserves_the_editor",
        |src, app| {
            // Even a valid destination from an earlier search is not authorization.
            app.workspace.interactive.dev.search_query = "wrong_name".into();
            let before = dev_workspace::capture(app).unwrap();
            click(app, DEV_RENAME);
            assert_original(src);
            type_name(app, "draw");
            key(app, b'S' as usize, true);
            key(app, b'J' as usize, true);
            key(app, 0x78, false);
            assert!(!app.jobs_panel.is_open());
            plan_name(app, "render");
            status(app, "2 of 2");
            assert_eq!(dev_workspace::capture(app).unwrap(), before);
            key(app, ESC, false);
            status(app, "cancelled");
            assert_eq!(dev_workspace::capture(app).unwrap(), before);
            assert_original(src);
        },
    );
}

#[test]
fn review_never_lists_unrelated_locals_and_reopens_the_accepted_bytes() {
    isolated(
        "review_never_lists_unrelated_locals_and_reopens_the_accepted_bytes",
        |src, app| {
            let before = dev_workspace::capture(app).unwrap();
            preview(app);
            send(app, Event::TextChar(' '));
            status(app, "definition");
            key(app, DOWN, false);
            send(app, Event::TextChar(' '));
            status(app, "1 of 2");
            send(app, Event::TextChar(' '));
            status(app, "2 of 2");
            key(app, ENTER, false);
            status(app, "Confirm");
            app.step_and_render().unwrap();
            assert_original(src);
            assert_eq!(dev_workspace::capture(app).unwrap(), before);
            key(app, ENTER, false);
            status(app, "renamed draw -> render in 2 file(s)");
            assert_eq!(
                fs::read_to_string(src.join("lib.rs")).unwrap(),
                LIB.replacen("draw", "render", 1)
            );
            assert_eq!(
                fs::read_to_string(src.join("main.rs")).unwrap(),
                MAIN.replacen("draw", "render", 1)
            );
            assert_eq!(fs::read_to_string(src.join("other.rs")).unwrap(), OTHER);
            let dev = &app.workspace.interactive.dev;
            assert!(!dev.dirty && dev.can_edit());
            assert_eq!(dev.edit_lines[0], "pub fn render() -> u8 { 7 }");
            assert_eq!((dev.cursor_line, dev.cursor_col), (0, 7));
            let path = src.join("result.bssession");
            app.save_project_as(&path).unwrap();
            let mut cold = App::new_cpu_preview();
            cold.open_project(&path).unwrap();
            assert_eq!(
                dev_workspace::capture(&cold).unwrap(),
                dev_workspace::capture(app).unwrap()
            );
            assert!(!cold.unsaved_documents().contains(&"Dev source"));
            let root = resolve_forge_and_repo_roots().unwrap().0;
            semantic_index::RustWorkspaceIndex::cargo_check(&root, &root.join("target"), None)
                .unwrap();
        },
    );
}

#[test]
fn changed_source_and_new_draft_each_prevent_confirmation() {
    isolated(
        "changed_source_and_new_draft_each_prevent_confirmation",
        |src, app| {
            preview(app);
            key(app, ENTER, false);
            let external = format!("// someone else\n{MAIN}");
            fs::write(src.join("main.rs"), &external).unwrap();
            key(app, ENTER, false);
            status(app, "changed");
            assert_eq!(fs::read_to_string(src.join("main.rs")).unwrap(), external);
            assert_eq!(fs::read_to_string(src.join("lib.rs")).unwrap(), LIB);
            assert_eq!(fs::read_to_string(src.join("other.rs")).unwrap(), OTHER);
            key(app, ESC, false);
            fs::write(src.join("main.rs"), MAIN).unwrap();
            preview(app);
            key(app, ENTER, false);
            app.workspace.interactive.dev.insert_char('!');
            let draft = dev_workspace::capture(app).unwrap();
            key(app, ENTER, false);
            status(app, "draft");
            assert_eq!(dev_workspace::capture(app).unwrap(), draft);
            assert_original(src);
        },
    );
}

#[test]
fn symbol_errors_and_changed_focus_cannot_publish_a_stale_review() {
    isolated(
        "symbol_errors_and_changed_focus_cannot_publish_a_stale_review",
        |src, app| {
            click(app, DEV_RENAME);
            type_name(app, "other_name");
            plan_name(app, "render");
            status(app, "cursor is on draw");
            key(app, ESC, false);
            click(app, DEV_RENAME);
            type_name(app, "draw");
            plan_name(app, "fn");
            status(app, "keyword");
            key(app, ESC, false);
            preview(app);
            key(app, ENTER, false);
            send(app, Event::SelectStudio(StudioId::Eda));
            send(app, Event::SelectStudio(StudioId::DevSelfHost));
            key(app, ENTER, false);
            assert!(app.workspace.interactive.dev.dirty);
            send(app, Event::Undo);
            for _ in 0..3 {
                key(app, DOWN, false);
            }
            key(app, 0x24, false);
            for _ in 0..9 {
                key(app, 0x27, false);
            }
            click(app, DEV_RENAME);
            type_name(app, "Kind");
            plan_name(app, "Variant");
            status(app, "not supported");
            assert_original(src);
        },
    );
}

#[test]
fn project_replacement_drops_confirmation_and_direct_callers_remain_explicit() {
    isolated(
        "project_replacement_drops_confirmation_and_direct_callers_remain_explicit",
        |src, app| {
            let target = src.join("other.bssession");
            app.save_project_as(&target).unwrap();
            preview(app);
            key(app, ENTER, false);
            app.load_session_from_path(&target).unwrap();
            key(app, ENTER, false);
            assert!(app.workspace.interactive.dev.dirty);
            assert_original(src);
            send(app, Event::Undo);
            app.dev_safe_rename("render").unwrap();
            status(app, "renamed draw -> render in 2 file(s)");
            // The unrelated local `draw` in other.rs was left alone, so taking
            // that name again is refused.
            app.workspace.interactive.dev.search_query = "draw".into();
            let error = app
                .execute_mode_ui_action(ModeUiAction::DevSafeRename)
                .unwrap_err();
            assert!(error.contains("already used"), "{error}");
            app.workspace.interactive.dev.search_query = "paint".into();
            app.execute_mode_ui_action(ModeUiAction::DevSafeRename)
                .unwrap();
            status(app, "renamed render -> paint in 2 file(s)");
            for (file, original) in [("lib.rs", LIB), ("main.rs", MAIN)] {
                assert_eq!(
                    fs::read_to_string(src.join(file)).unwrap(),
                    original.replacen("draw", "paint", 1),
                    "{file}"
                );
            }
            assert_eq!(fs::read_to_string(src.join("other.rs")).unwrap(), OTHER);
        },
    );
}

#[test]
fn without_rust_analyzer_only_an_explicit_labelled_syntax_preview_can_write() {
    isolated_with(
        "without_rust_analyzer_only_an_explicit_labelled_syntax_preview_can_write",
        false,
        |src, app| {
            let error = app.dev_safe_rename("render").unwrap_err();
            assert!(error.contains("rename unverified"), "{error}");
            assert_original(src);
            click(app, DEV_RENAME);
            type_name(app, "draw");
            plan_name(app, "render");
            status(app, "rename unverified");
            status(app, "syntax-only preview");
            app.step_and_render().unwrap();
            assert_original(src);
            key(app, ENTER, false);
            planned(app);
            // Matching by name also proposes the unrelated local and its use.
            status(app, "4 of 4");
            status(app, "syntax only, unverified");
            key(app, DOWN, false);
            key(app, DOWN, false);
            send(app, Event::TextChar(' '));
            key(app, DOWN, false);
            send(app, Event::TextChar(' '));
            status(app, "2 of 4");
            app.step_and_render().unwrap();
            key(app, ENTER, false);
            status(app, "Confirm");
            assert_original(src);
            key(app, ENTER, false);
            status(
                app,
                "renamed draw -> render in 2 file(s) (syntax only, unverified)",
            );
            for (file, original) in [("lib.rs", LIB), ("main.rs", MAIN)] {
                assert_eq!(
                    fs::read_to_string(src.join(file)).unwrap(),
                    original.replacen("draw", "render", 1),
                    "{file}"
                );
            }
            assert_eq!(fs::read_to_string(src.join("other.rs")).unwrap(), OTHER);
        },
    );
}

#[test]
fn dead_code_button_lists_unused_items_with_file_and_line() {
    isolated(
        "dead_code_button_lists_unused_items_with_file_and_line",
        |src, app| {
            let seeded = format!("{OTHER}fn never_called() {{}}\r\n");
            fs::write(src.join("other.rs"), &seeded).unwrap();
            click(app, DEV_DEAD_CODE);
            status(app, "dead code running in background");
            let deadline = Instant::now() + Duration::from_secs(120);
            while app.dev_cargo_running() {
                assert!(Instant::now() < deadline, "dead code inspection hung");
                std::thread::sleep(Duration::from_millis(50));
                app.step_and_render().unwrap();
            }
            status(app, "dead code: 1 unused item(s)");
            let dev = &app.workspace.interactive.dev;
            assert_eq!(dev.last_exit_code, Some(0));
            assert!(dev.show_output);
            assert_eq!(
                dev.last_output_lines,
                [
                    "dead code: 1 unused item(s)",
                    "core/widget/src/other.rs:2  function `never_called` is never used",
                    "  --> core/widget/src/other.rs:2:4",
                ]
            );
            // Inspecting changes no source, and JMP opens the reported line.
            assert_eq!(fs::read_to_string(src.join("other.rs")).unwrap(), seeded);
            click(app, DEV_JMP_ERR_BTN);
            status(app, "jump core/widget/src/other.rs:2:4");
            // A draft would make the reported lines lie.
            if !app.is_dev_text_editing() {
                click(app, DEV_EDIT_BTN);
            }
            app.workspace.interactive.dev.insert_char('!');
            assert!(app.workspace.interactive.dev.dirty);
            assert!(
                app.execute_mode_ui_action(ModeUiAction::DevDeadCode)
                    .is_err()
            );
            assert!(!app.dev_cargo_running());
        },
    );
}

#[test]
fn planning_runs_in_the_background_cancels_and_refuses_files_changed_meanwhile() {
    isolated(
        "planning_runs_in_the_background_cancels_and_refuses_files_changed_meanwhile",
        |src, app| {
            let before = dev_workspace::capture(app).unwrap();
            click(app, DEV_RENAME);
            type_name(app, "draw");
            let started = Instant::now();
            type_name(app, "render");
            // The key press returns at once; frames keep drawing while it plans.
            assert!(started.elapsed() < Duration::from_secs(2));
            assert!(app.dev_rename_running());
            status(app, "Planning rename");
            app.step_and_render().unwrap();
            // Typing and ENTER change nothing while it runs.
            send(app, Event::TextChar('x'));
            key(app, ENTER, false);
            assert!(app.dev_rename_running());
            let error = app.execute_mode_ui_action(ModeUiAction::DevRunCheck);
            assert!(error.is_err() && !app.dev_cargo_running());
            key(app, ESC, false);
            status(app, "cancelled");
            assert!(!app.dev_rename_running());
            app.step_and_render().unwrap();
            assert_eq!(dev_workspace::capture(app).unwrap(), before);
            assert_original(src);

            // A source saved elsewhere while the job runs refuses the plan.
            for file in ["lib.rs", "main.rs"] {
                click(app, DEV_RENAME);
                type_name(app, "draw");
                type_name(app, "render");
                // Save only after the job has read the workspace.
                while !app.mode_status.contains("rust-analyzer") {
                    assert!(app.dev_rename_running(), "{}", app.mode_status);
                    std::thread::sleep(Duration::from_millis(5));
                    app.step_and_render().unwrap();
                }
                let original = fs::read_to_string(src.join(file)).unwrap();
                let external = format!("{original}// saved meanwhile\n");
                fs::write(src.join(file), &external).unwrap();
                planned(app);
                status(app, "changed");
                key(app, ENTER, false);
                planned(app);
                assert_eq!(fs::read_to_string(src.join(file)).unwrap(), external);
                key(app, ESC, false);
                fs::write(src.join(file), original).unwrap();
                assert_original(src);
            }

            // Leaving the Dev workspace drops the job.
            click(app, DEV_RENAME);
            type_name(app, "draw");
            type_name(app, "render");
            send(app, Event::SelectStudio(StudioId::Eda));
            assert!(!app.dev_rename_running());
            send(app, Event::SelectStudio(StudioId::DevSelfHost));
            assert_original(src);
        },
    );
}
