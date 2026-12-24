//! Studio rename review on an isolated, trusted workspace with no dependencies.
mod scratch;

use desktop_studio::{
    DesktopStudioApp as App,
    modes_ui::{
        DEV_EDIT_BTN, DEV_FILE_NEXT_BTN, DEV_RENAME, ModeUiAction, UiRect,
        resolve_forge_and_repo_roots,
    },
    project_docs::dev_workspace,
    studio_shell::StudioId,
    win32_host::{HostEvent as Event, HostKey, translate_key_down},
};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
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
    let dir = checkout.0.canonicalize().unwrap();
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
    let status = Command::new(env::current_exe().unwrap())
        .current_dir(&dir)
        .env(CHILD, &dir)
        .env("FORGE_SCRATCH_DIR", &dir)
        .args(["--exact", name, "--nocapture"])
        .status()
        .unwrap();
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
    type_name(app, "render");
    status(app, "4 of 4");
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
            type_name(app, "render");
            status(app, "4 of 4");
            assert_eq!(dev_workspace::capture(app).unwrap(), before);
            key(app, ESC, false);
            status(app, "cancelled");
            assert_eq!(dev_workspace::capture(app).unwrap(), before);
            assert_original(src);
        },
    );
}

#[test]
fn review_excludes_unrelated_locals_and_reopens_the_accepted_bytes() {
    isolated(
        "review_excludes_unrelated_locals_and_reopens_the_accepted_bytes",
        |src, app| {
            let before = dev_workspace::capture(app).unwrap();
            preview(app);
            send(app, Event::TextChar(' '));
            status(app, "definition");
            key(app, DOWN, false);
            key(app, DOWN, false);
            send(app, Event::TextChar(' '));
            key(app, DOWN, false);
            send(app, Event::TextChar(' '));
            status(app, "2 of 4");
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
            type_name(app, "render");
            status(app, "draw");
            key(app, ESC, false);
            click(app, DEV_RENAME);
            type_name(app, "draw");
            type_name(app, "fn");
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
            type_name(app, "Variant");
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
            status(app, "renamed draw -> render in 3 file(s)");
            app.workspace.interactive.dev.search_query = "draw".into();
            app.execute_mode_ui_action(ModeUiAction::DevSafeRename)
                .unwrap();
            status(app, "renamed render -> draw in 3 file(s)");
            assert_original(src);
        },
    );
}
