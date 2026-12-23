//! Tests for the in-app folder list that fills the typed path prompt (W17-I).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use desktop_studio::DesktopStudioApp;
use desktop_studio::file_browser::{
    Activation, FileBrowser, FooterButton, MAX_ENTRIES, RowKind, VISIBLE_ROWS, drive_roots,
    row_rect, system_roots,
};
use desktop_studio::path_requests::PathRequestKind;
use desktop_studio::win32_host::HostEvent;

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "forge_w17i_{}_{}_{label}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create temp dir");
        Self(root)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn file(&self, name: &str) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, b"x").expect("write file");
        path
    }

    fn dir(&self, name: &str) -> PathBuf {
        let path = self.0.join(name);
        fs::create_dir_all(&path).expect("create dir");
        path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn browse(folder: &Path, for_write: bool) -> FileBrowser {
    FileBrowser::open(folder, system_roots(), for_write, "", false)
}

fn names(browser: &FileBrowser) -> Vec<&str> {
    browser
        .rows()
        .iter()
        .filter(|r| matches!(r.kind, RowKind::Folder | RowKind::File))
        .map(|r| r.label.as_str())
        .collect()
}

#[cfg(unix)]
fn select_label(browser: &mut FileBrowser, label: &str) {
    let index = browser.rows().iter().position(|r| r.label == label);
    browser.select(index.expect("row is listed"));
}

fn press(app: &mut DesktopStudioApp, ev: HostEvent) {
    assert!(app.file_browser_event(ev), "browser ignored {ev:?}");
}

fn click(app: &mut DesktopStudioApp, x: i32, y: i32) {
    press(
        app,
        HostEvent::ViewportPointerDown {
            x,
            y,
            right_button: false,
            shift: false,
        },
    );
}

fn app_with_prompt(kind: PathRequestKind, text: &Path) -> DesktopStudioApp {
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.open_path_request(kind, text.to_str().expect("utf-8 temp path"));
    app
}

fn prompt_text(app: &DesktopStudioApp) -> PathBuf {
    PathBuf::from(app.path_requests.text().expect("prompt open"))
}

/// Clicks the visible row labelled `label`.
fn click_row(app: &mut DesktopStudioApp, label: &str) {
    let browser = app.file_browser().expect("browser open");
    let index = browser.rows().iter().position(|r| r.label == label);
    let slot = index.expect("row is listed") - browser.scroll();
    let rect = row_rect(slot);
    click(app, rect.x + 5, rect.y + 5);
}

#[test]
fn folders_sort_before_files_ignoring_case() {
    let tmp = TempDir::new("sort");
    tmp.file("b.txt");
    tmp.file("A.txt");
    tmp.dir("zeta");
    tmp.dir("Alpha");
    let browser = browse(tmp.path(), false);
    assert_eq!(names(&browser), ["Alpha", "zeta", "A.txt", "b.txt"]);
    assert_eq!(browser.selected_row().unwrap().label, "Alpha");
    assert_eq!(browser.rows()[0].kind, RowKind::Parent);
}

#[test]
fn hidden_files_toggle_and_dot_filter() {
    let tmp = TempDir::new("hidden");
    tmp.file(".secret");
    tmp.file("plain.txt");
    let mut browser = browse(tmp.path(), false);
    assert_eq!(names(&browser), ["plain.txt"]);
    browser.toggle_hidden();
    assert_eq!(names(&browser), [".secret", "plain.txt"]);
    assert_eq!(browser.selected_row().unwrap().label, "plain.txt");
    browser.toggle_hidden();
    assert_eq!(names(&browser), ["plain.txt"]);
    browser.push_filter('.');
    assert_eq!(names(&browser), [".secret", "plain.txt"]);
    browser.backspace();
    assert_eq!(names(&browser), ["plain.txt"]);
}

#[test]
fn only_hidden_and_empty_folders_say_so() {
    let tmp = TempDir::new("empty");
    let empty = tmp.dir("empty");
    let dotted = tmp.dir("dotted");
    fs::write(dotted.join(".a"), b"x").unwrap();
    assert_eq!(
        browse(&empty, false).notice().as_deref(),
        Some("Empty folder")
    );
    assert!(
        browse(&dotted, false)
            .notice()
            .unwrap()
            .contains("hidden files")
    );
    let mut browser = browse(&dotted, false);
    browser.push_filter('q');
    assert!(browser.notice().unwrap().contains("filter"));
}

#[test]
fn filter_narrows_and_backspace_then_goes_up() {
    let tmp = TempDir::new("filter");
    let inner = tmp.dir("inner");
    fs::write(inner.join("Model.obj"), b"x").unwrap();
    fs::write(inner.join("notes.txt"), b"x").unwrap();
    let mut browser = browse(&inner, false);
    browser.push_filter('m');
    browser.push_filter('O');
    assert_eq!(names(&browser), ["Model.obj"]);
    assert_eq!(browser.selected_row().unwrap().label, "Model.obj");
    browser.backspace();
    browser.backspace();
    assert_eq!(browser.folder(), Some(inner.as_path()));
    browser.backspace();
    assert_eq!(browser.folder(), Some(tmp.path()));
    assert_eq!(browser.selected_row().unwrap().path, inner);
}

#[test]
fn missing_folder_shows_error_and_can_leave() {
    let tmp = TempDir::new("missing");
    let mut browser = browse(&tmp.path().join("gone"), false);
    assert!(browser.error().unwrap().starts_with("Cannot open"));
    assert!(names(&browser).is_empty());
    assert_eq!(browser.activate(), Activation::Stay);
    assert_eq!(browser.folder(), Some(tmp.path()));
    assert!(browser.error().is_none());
}

#[cfg(unix)]
#[test]
fn unreadable_folder_shows_error_and_can_leave() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = TempDir::new("locked");
    let locked = tmp.dir("locked");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    // Privileged users can read any folder, so there is nothing to refuse.
    let privileged = fs::read_dir(&locked).is_ok();
    let mut browser = browse(tmp.path(), false);
    select_label(&mut browser, "locked");
    browser.open_selected_folder();
    let error = browser.error().map(str::to_string);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(browser.folder(), Some(locked.as_path()));
    if !privileged {
        assert!(error.unwrap().starts_with("Cannot open this folder"));
    }
    browser.go_up();
    assert!(browser.error().is_none());
}

#[cfg(unix)]
#[test]
fn symlinked_folders_open_and_broken_links_list_as_files() {
    use std::os::unix::fs::symlink;
    let tmp = TempDir::new("links");
    let real = tmp.dir("real");
    symlink(&real, tmp.path().join("to_dir")).unwrap();
    symlink(tmp.path().join("nowhere"), tmp.path().join("broken")).unwrap();
    let browser = browse(tmp.path(), false);
    let kind = |name: &str| {
        browser
            .rows()
            .iter()
            .find(|r| r.label == name)
            .unwrap()
            .kind
    };
    assert_eq!(kind("to_dir"), RowKind::Folder);
    assert_eq!(kind("broken"), RowKind::File);
}

#[cfg(target_os = "linux")]
#[test]
fn non_unicode_name_is_refused_not_mangled() {
    use std::os::unix::ffi::OsStrExt;
    let tmp = TempDir::new("bytes");
    let bad = tmp.path().join(std::ffi::OsStr::from_bytes(b"bad\xff.obj"));
    fs::write(bad, b"x").unwrap();
    let mut browser = browse(tmp.path(), false);
    browser.select(usize::MAX);
    assert_eq!(browser.activate(), Activation::Stay);
    assert!(browser.error().unwrap().contains("Unicode"));
}

#[test]
fn large_folder_is_capped_and_paged() {
    let tmp = TempDir::new("large");
    for i in 0..MAX_ENTRIES + 25 {
        tmp.file(&format!("f{i:06}"));
    }
    let mut browser = browse(tmp.path(), false);
    assert!(browser.truncated());
    assert_eq!(names(&browser).len(), MAX_ENTRIES);
    assert!(browser.notice().unwrap().contains("Large folder"));
    browser.select(usize::MAX);
    assert_eq!(browser.selected(), browser.rows().len() - 1);
    assert_eq!(browser.scroll(), browser.rows().len() - VISIBLE_ROWS);
    browser.move_selection(isize::MIN);
    assert_eq!((browser.selected(), browser.scroll()), (0, 0));
}

#[test]
fn a_folder_at_the_cap_is_not_truncated() {
    let tmp = TempDir::new("at_cap");
    for i in 0..MAX_ENTRIES {
        tmp.file(&format!("f{i:06}"));
    }
    let browser = browse(tmp.path(), false);
    assert!(!browser.truncated());
    assert_eq!(names(&browser).len(), MAX_ENTRIES);
}

#[test]
fn drive_roots_lists_existing_letters() {
    let roots = drive_roots(|root| matches!(root, "C:\\" | "Z:\\"));
    assert_eq!(roots, [PathBuf::from("C:\\"), PathBuf::from("Z:\\")]);
    assert!(drive_roots(|_| false).is_empty());
}

#[test]
fn going_up_from_one_of_several_roots_lists_the_drives() {
    let tmp = TempDir::new("drives");
    let c = tmp.dir("c");
    let d = tmp.dir("d");
    fs::write(d.join("on_d.txt"), b"x").unwrap();
    let mut browser = FileBrowser::open(&c, vec![c.clone(), d.clone()], true, "a.stl", false);
    browser.go_up();
    assert_eq!(browser.folder(), None);
    assert!(browser.rows().iter().all(|r| r.kind == RowKind::Root));
    assert_eq!(browser.rows().len(), 2);
    assert_eq!(browser.selected_row().unwrap().path, c);
    browser.go_up();
    assert_eq!(browser.folder(), None);
    browser.move_selection(1);
    assert_eq!(browser.activate(), Activation::Stay);
    assert_eq!(browser.folder(), Some(d.as_path()));
    assert_eq!(names(&browser), ["on_d.txt"]);
}

#[test]
fn the_single_filesystem_root_has_no_parent() {
    let root = if cfg!(windows) {
        system_roots()[0].clone()
    } else {
        PathBuf::from("/")
    };
    let mut browser = FileBrowser::open(&root, vec![root.clone()], false, "", false);
    assert!(browser.rows().iter().all(|r| r.kind != RowKind::Parent));
    browser.go_up();
    assert_eq!(browser.folder(), Some(root.as_path()));
}

#[test]
fn down_opens_at_the_typed_folder_and_enter_fills_an_import_path() {
    let tmp = TempDir::new("import");
    let models = tmp.dir("models");
    let mesh = models.join("cube.obj");
    fs::write(&mesh, b"v 0 0 0\n").unwrap();
    let mut app = app_with_prompt(PathRequestKind::ImportObj, tmp.path());
    assert!(!app.file_browser_event(HostEvent::TextChar('a')));
    press(&mut app, HostEvent::TextCursorMove(1));
    assert_eq!(app.file_browser().unwrap().folder(), Some(tmp.path()));
    press(&mut app, HostEvent::TextEnter);
    assert_eq!(app.file_browser().unwrap().folder(), Some(models.as_path()));
    press(&mut app, HostEvent::TextEnter);
    assert!(app.file_browser().is_none());
    assert_eq!(prompt_text(&app), mesh);
    assert!(app.path_requests.is_active(), "picking must not submit");
}

#[test]
fn saving_keeps_the_suggested_name_in_the_chosen_folder() {
    let tmp = TempDir::new("save");
    let out = tmp.dir("out");
    let mut app = app_with_prompt(PathRequestKind::ExportCadStl, &tmp.path().join("part.stl"));
    assert!(app.open_file_browser());
    click_row(&mut app, "out");
    assert_eq!(
        app.file_browser().unwrap().selected_row().unwrap().kind,
        RowKind::UseFolder
    );
    press(&mut app, HostEvent::TextEnter);
    assert_eq!(prompt_text(&app), out.join("part.stl"));
}

#[test]
fn picking_an_existing_file_still_needs_overwrite_confirmation() {
    let tmp = TempDir::new("overwrite");
    let old = tmp.file("old.stl");
    let mut app = app_with_prompt(PathRequestKind::ExportCadStl, tmp.path());
    assert!(app.open_file_browser());
    click_row(&mut app, "old.stl");
    assert_eq!(prompt_text(&app), old);
    assert!(app.handle_event(HostEvent::TextEnter).unwrap());
    assert!(app.path_requests.is_confirming_overwrite());
    assert_eq!(fs::read(&old).unwrap(), b"x");
    assert!(!app.open_file_browser());
}

#[test]
fn use_this_folder_without_a_name_asks_for_one() {
    let tmp = TempDir::new("noname");
    let mut app = app_with_prompt(PathRequestKind::ProjectSaveAs, tmp.path());
    assert!(app.open_file_browser());
    press(&mut app, HostEvent::TextEnter);
    let text = app.path_requests.text().unwrap();
    assert!(text.ends_with(std::path::MAIN_SEPARATOR), "{text}");
    assert_eq!(prompt_text(&app), tmp.path());
}

#[test]
fn a_typed_path_with_missing_folders_opens_the_nearest_one() {
    let tmp = TempDir::new("nearest");
    let typed = tmp.path().join("no/such/file.step");
    let mut app = app_with_prompt(PathRequestKind::ExportCadStep, &typed);
    assert!(app.open_file_browser());
    assert_eq!(app.file_browser().unwrap().folder(), Some(tmp.path()));
    press(&mut app, HostEvent::TextEnter);
    assert_eq!(prompt_text(&app), tmp.path().join("file.step"));
}

#[test]
fn keys_and_footer_buttons_drive_the_list() {
    let tmp = TempDir::new("keys");
    let sub = tmp.dir("sub");
    tmp.file(".dot");
    let mut app = app_with_prompt(PathRequestKind::ImportGlb, tmp.path());
    assert!(app.open_file_browser());

    let (x, y) = {
        let r = FooterButton::Hidden.rect();
        (r.x + 1, r.y + 1)
    };
    click(&mut app, x, y);
    assert!(app.file_browser().unwrap().show_hidden());
    press(&mut app, HostEvent::TextChar('*'));
    assert!(!app.file_browser().unwrap().show_hidden());
    press(&mut app, HostEvent::TextChar('*'));

    press(&mut app, HostEvent::TextHome);
    press(&mut app, HostEvent::TextCursorMove(1));
    press(&mut app, HostEvent::TextColMove(1));
    assert_eq!(app.file_browser().unwrap().folder(), Some(sub.as_path()));
    press(&mut app, HostEvent::TextColMove(-1));
    assert_eq!(app.file_browser().unwrap().folder(), Some(tmp.path()));

    let up = FooterButton::Parent.rect();
    click(&mut app, up.x + 1, up.y + 1);
    assert_eq!(
        app.file_browser().unwrap().folder(),
        tmp.path().parent(),
        "parent button goes up"
    );

    let cancel = FooterButton::Cancel.rect();
    click(&mut app, cancel.x + 1, cancel.y + 1);
    assert!(app.file_browser().is_none());
    assert_eq!(prompt_text(&app), tmp.path());

    // The hidden setting is remembered for the next opening.
    assert!(app.open_file_browser());
    assert!(app.file_browser().unwrap().show_hidden());
}

#[test]
fn clicks_on_scrolled_rows_use_the_scroll_offset() {
    let tmp = TempDir::new("scroll");
    for i in 0..40 {
        tmp.file(&format!("f{i:02}.obj"));
    }
    let mut app = app_with_prompt(PathRequestKind::ImportObj, tmp.path());
    assert!(app.open_file_browser());
    press(&mut app, HostEvent::TextEnd);
    assert!(app.file_browser().unwrap().scroll() > 0);
    click_row(&mut app, "f35.obj");
    assert_eq!(prompt_text(&app), tmp.path().join("f35.obj"));
}

#[test]
fn escape_and_blank_clicks_leave_the_prompt_alone() {
    let tmp = TempDir::new("escape");
    tmp.file("a.obj");
    let mut app = app_with_prompt(PathRequestKind::ImportObj, tmp.path());
    assert!(app.open_file_browser());
    click(&mut app, 5, 5);
    assert!(app.file_browser().is_some());
    assert!(!app.file_browser_event(HostEvent::Close));
    press(&mut app, HostEvent::TextEscape);
    assert!(app.file_browser().is_none());
    assert!(app.path_requests.is_active());
    assert_eq!(prompt_text(&app), tmp.path());
}

#[test]
fn a_replaced_or_cancelled_request_drops_the_list() {
    let tmp = TempDir::new("stale");
    let mut app = app_with_prompt(PathRequestKind::ImportObj, tmp.path());
    assert!(app.open_file_browser());
    assert!(app.cancel_path_request());
    assert!(app.file_browser().is_none());
    assert!(!app.file_browser_event(HostEvent::TextEnter));
    assert!(!app.open_file_browser());

    app.open_path_request(PathRequestKind::ImportGlb, "");
    assert!(app.file_browser().is_none());
    assert!(!app.file_browser_event(HostEvent::TextEnter));
}

#[test]
fn drawing_changes_the_frame_only_while_open() {
    let tmp = TempDir::new("draw");
    tmp.file("a.obj");
    let mut app = app_with_prompt(PathRequestKind::ImportObj, tmp.path());
    let prompt = app.step_and_render().unwrap();
    assert_eq!(app.draw_file_browser(), prompt);
    assert!(app.open_file_browser());
    assert_ne!(app.draw_file_browser(), prompt);
}
