//! Save, recover and replace a real source workspace even when a debugger owns the view.
use crate::scratch;

use desktop_studio::{
    DesktopStudioApp as App, StudioDoc,
    debug_panel::LEAVE,
    project_docs::dev_workspace::{self, DOC_KEY, MAX_EDIT_LINES},
    session::recovery::Recovery,
    studio_shell::StudioId,
    win32_host::HostEvent,
};
use std::{fs, path::PathBuf};

const MANIFEST: &str = "[package]\r\nname = \"example\"\n";
const SOURCE: &str = "first\r\nβeta\nneedle";

struct Workspace(PathBuf);

impl Workspace {
    fn new(source: &[u8]) -> Self {
        let root = scratch::create_dir(std::env::temp_dir(), "dev-session");
        let dir = root.join("core/example");
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join("Cargo.toml"), MANIFEST).unwrap();
        fs::write(dir.join("src/lib.rs"), source).unwrap();
        Self(root)
    }

    fn editor(&self) -> App {
        let mut app = App::new_cpu_preview();
        let dev = &mut app.workspace.interactive.dev;
        assert_eq!(dev.scan_workspace(&self.0).unwrap(), 1);
        assert_eq!(dev.files, ["Cargo.toml", "src/lib.rs"]);
        dev.select_file(1, &self.0);
        app.select_studio(StudioId::DevSelfHost);
        app
    }

    fn source(&self) -> PathBuf {
        self.0.join("core/example/src/lib.rs")
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn preview(app: &mut App) {
    // Pin this test's own build and source. No debugger or debuggee is started.
    let program = std::env::current_exe().unwrap();
    let source = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/dev/dev_session_save.rs");
    app.prepare_rust_debug(&program, &source).unwrap();
    assert!(!app.debug_view().unwrap().busy);
    assert!(!app.workspace.interactive.dev.can_edit());
}

fn document(app: &App) -> String {
    dev_workspace::capture(app).unwrap().unwrap()
}

#[test]
fn terminal_cursor_at_the_line_limit_survives_open_and_stashed_roundtrips() {
    let body = "x\r\ny\n".repeat(MAX_EDIT_LINES / 2);
    let work = Workspace::new(body.as_bytes());
    let mut app = work.editor();
    let dev = &mut app.workspace.interactive.dev;
    assert!(dev.can_edit());
    dev.insert_char('!');
    dev.move_cursor(MAX_EDIT_LINES as isize);
    assert_eq!((dev.cursor_line, dev.cursor_col), (MAX_EDIT_LINES, 0));
    assert_eq!(dev.edit_lines[MAX_EDIT_LINES], "");
    let selected = document(&app);
    let project = work.0.join("limit.bssession");
    app.save_project_as(&project).unwrap();
    drop(app);

    let mut reopened = App::new_cpu_preview();
    reopened.open_project(&project).unwrap();
    assert_eq!(document(&reopened), selected);
    reopened.workspace.interactive.dev.select_file(0, &work.0);
    let stashed = document(&reopened);
    reopened.save_project().unwrap();
    drop(reopened);

    let mut restored = App::new_cpu_preview();
    restored.open_project(&project).unwrap();
    assert_eq!(document(&restored), stashed);
    assert_eq!(restored.unsaved_documents(), ["Dev source"]);
    assert_eq!(fs::read_to_string(work.source()).unwrap(), body);
    let dev = &mut restored.workspace.interactive.dev;
    dev.select_file(1, &work.0);
    assert!(dev.dirty && dev.can_edit());
    assert_eq!((dev.cursor_line, dev.cursor_col), (MAX_EDIT_LINES, 0));
    dev.save_current_file(&work.0).unwrap();
    assert_eq!(
        fs::read_to_string(work.source()).unwrap(),
        format!("!{body}")
    );
}

#[test]
fn only_an_empty_terminal_row_can_exceed_the_physical_line_count() {
    let body = "x\n".repeat(MAX_EDIT_LINES);
    let work = Workspace::new(body.as_bytes());
    let mut app = work.editor();
    let dev = &mut app.workspace.interactive.dev;
    dev.insert_char('!');
    for key in ["edit_lines", "lines"] {
        let good = document(&app);
        dev_workspace::prepare(&good).unwrap();
        let start = good.find(&format!("\"{key}\":[")).unwrap();
        let terminal = start + good[start..].find("\"x\",\"\"]").unwrap();
        let mut extra = good.clone();
        extra.insert_str(terminal + "\"x\",\"".len(), "overflow");
        assert!(dev_workspace::prepare(&extra).is_err(), "{key}");
        app.workspace.interactive.dev.select_file(0, &work.0);
    }
}

#[test]
fn oversized_and_undecodable_files_never_become_writable() {
    let work = Workspace::new(b"");
    let mut app = work.editor();
    let dev = &mut app.workspace.interactive.dev;
    for bytes in [
        format!("{}extra", "x\n".repeat(MAX_EDIT_LINES)).into_bytes(),
        b"one\n\xff".to_vec(),
    ] {
        fs::write(work.source(), &bytes).unwrap();
        dev.select_file(1, &work.0);
        dev.toggle_editing();
        dev.insert_char('!');
        assert!(!dev.can_edit() && !dev.editing && !dev.dirty);
        assert!(dev.save_current_file(&work.0).is_err());
        assert_eq!(fs::read(work.source()).unwrap(), bytes);
    }
}

#[test]
fn merging_the_last_match_and_edit_history_invalidate_only_the_match() {
    let work = Workspace::new(SOURCE.as_bytes());
    let mut app = work.editor();
    let dev = &mut app.workspace.interactive.dev;
    assert_eq!(dev.find_next("needle"), Some(2));
    dev.backspace();
    assert_eq!(dev.edit_lines, ["first", "βetaneedle"]);
    assert_eq!(dev.last_match_line, None);
    assert_eq!(dev.search_query, "needle");
    assert_eq!(dev.find_next("needle"), Some(1));
    assert!(dev.undo_edit());
    assert_eq!(dev.last_match_line, None);
    assert_eq!(dev.find_next("needle"), Some(2));
    assert!(dev.redo_edit());
    assert_eq!(dev.last_match_line, None);
    assert_eq!(dev.find_next("needle"), Some(1));
    dev.insert_newline();
    assert_eq!(dev.last_match_line, None);
    assert_eq!(dev.find_next("needle"), Some(2));
    dev.insert_char('!');
    assert_eq!(dev.last_match_line, None);
    assert_eq!(dev.search_query, "needle");
    dev_workspace::prepare(&document(&app)).unwrap();
}

#[test]
fn source_save_replaces_scrolled_output_only_on_success() {
    let work = Workspace::new(SOURCE.as_bytes());
    let mut app = work.editor();
    let dev = &mut app.workspace.interactive.dev;
    dev.insert_char('!');
    dev.last_output_lines = (0..16).map(|i| format!("line {i}")).collect();
    dev.toggle_output_view();
    dev.scroll_output(7);
    fs::write(work.source(), "external").unwrap();
    assert!(dev.save_current_file(&work.0).is_err());
    assert_eq!(dev.output_scroll, 7);
    assert_eq!(dev.last_output_lines[7], "line 7");
    fs::write(work.source(), SOURCE).unwrap();
    dev.save_current_file(&work.0).unwrap();
    assert_eq!(dev.last_output_lines.len(), 1);
    assert_eq!(dev.output_scroll, 0);
    assert_eq!(
        fs::read_to_string(work.source()).unwrap(),
        format!("!{SOURCE}")
    );
    dev_workspace::prepare(&document(&app)).unwrap();
}

#[test]
fn checkpoint_and_save_during_debug_preserve_selection_drafts_and_source_warning() {
    let work = Workspace::new(SOURCE.as_bytes());
    let mut app = work.editor();
    let project = work.0.join("edit.bssession");
    app.save_project_as(&project).unwrap();
    let dev = &mut app.workspace.interactive.dev;
    dev.select_file(0, &work.0);
    dev.insert_char('#');
    dev.select_file(1, &work.0);
    dev.toggle_editing();
    dev.move_cursor(1);
    dev.cursor_end();
    dev.insert_char('!');
    let expected = document(&app);
    let dirty = app.dirty_documents();
    assert!(dirty.contains(&StudioDoc::DevWorkspace));
    preview(&mut app);
    let mut recovery = Recovery::new(&project);
    recovery.checkpoint(&app).unwrap();
    assert_eq!(app.dirty_documents(), dirty);
    assert!(app.unsaved_documents().contains(&"Dev source"));
    app.save_project().unwrap();
    assert!(app.debug_view().is_some());
    assert!(!app.workspace.interactive.dev.can_edit());
    assert_eq!(document(&app), expected);
    assert!(!app.dirty_documents().contains(&StudioDoc::DevWorkspace));
    assert_eq!(app.unsaved_documents(), ["Dev source"]);
    assert!(app.new_project().unwrap_err().contains("Dev source"));
    drop(app);

    for path in [recovery.path().unwrap(), project.as_path()] {
        let mut reopened = App::new_cpu_preview();
        reopened.open_project(path).unwrap();
        assert!(reopened.debug_view().is_none());
        assert_eq!(document(&reopened), expected);
        assert_eq!(reopened.unsaved_documents(), ["Dev source"]);
        let dev = &mut reopened.workspace.interactive.dev;
        assert!(dev.editing && dev.dirty && dev.can_edit());
        assert_eq!(dev.selected_file_idx, 1);
        assert_eq!((dev.cursor_line, dev.cursor_col), (1, "βeta!".len()));
        assert_eq!(fs::read_to_string(work.source()).unwrap(), SOURCE);
        if path == project {
            dev.save_current_file(&work.0).unwrap();
            assert_eq!(
                fs::read_to_string(work.source()).unwrap(),
                "first\r\nβeta!\nneedle"
            );
            dev.select_file(0, &work.0);
            assert!(dev.dirty && dev.can_edit());
            assert_eq!((dev.cursor_line, dev.cursor_col), (0, 1));
            let manifest = dev.save_current_file(&work.0).unwrap();
            assert_eq!(
                fs::read_to_string(manifest).unwrap(),
                format!("#{MANIFEST}")
            );
        }
    }
}

#[test]
fn rejected_load_keeps_debug_view_and_leaving_restores_the_real_editor() {
    let work = Workspace::new(SOURCE.as_bytes());
    let mut app = work.editor();
    app.workspace.interactive.dev.insert_char('!');
    let expected = document(&app);
    preview(&mut app);
    let mut invalid = app.capture_session();
    invalid.set_studio_doc(DOC_KEY, "{}".into()).unwrap();
    assert!(app.apply_session(&invalid).unwrap_err().contains(DOC_KEY));
    assert!(app.debug_view().is_some());
    assert!(!app.workspace.interactive.dev.can_edit());
    let (x, y) = (LEAVE.x + LEAVE.w / 2, LEAVE.y + LEAVE.h / 2);
    for event in [
        HostEvent::Click { x, y },
        HostEvent::ViewportPointerDown {
            x,
            y,
            right_button: false,
            shift: false,
        },
        HostEvent::ViewportPointerUp,
    ] {
        assert!(app.handle_event(event).unwrap());
    }
    assert!(app.debug_view().is_none());
    assert_eq!(document(&app), expected);
    assert!(app.workspace.interactive.dev.undo_edit());
    assert!(!app.workspace.interactive.dev.dirty);
}

#[test]
fn replacing_a_debugged_session_retires_the_previous_editor_before_poll() {
    let a = Workspace::new(SOURCE.as_bytes());
    let b = Workspace::new(b"from B\r\n");
    for has_editor in [true, false] {
        let project = b.0.join(format!("target-{has_editor}.bssession"));
        let mut target = if has_editor {
            b.editor()
        } else {
            App::new_cpu_preview()
        };
        if has_editor {
            target.workspace.interactive.dev.insert_char('/');
        }
        let expected = dev_workspace::capture(&target).unwrap();
        target.save_project_as(&project).unwrap();
        drop(target);
        let mut app = a.editor();
        preview(&mut app);
        app.load_session_from_path(&project).unwrap();
        let retired = app.debug_view().is_none();
        app.select_studio(StudioId::Dcc);
        app.step_and_render().unwrap();
        assert_eq!(dev_workspace::capture(&app).unwrap(), expected);
        assert!(retired && app.debug_view().is_none());
        assert!(!app.dirty_documents().contains(&StudioDoc::DevWorkspace));
        assert_eq!(app.unsaved_documents().contains(&"Dev source"), has_editor);
    }
}
