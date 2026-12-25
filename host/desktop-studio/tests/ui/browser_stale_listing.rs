//! Public prompt and event callers retain immediate listings. Even identical
//! prompt text cannot give a previous request ownership of a file selection.
use crate::scratch;

use desktop_studio::{
    DesktopStudioApp as App, file_browser::RowKind, path_requests::PathRequestKind as Kind,
    win32_host::HostEvent as Event,
};
use std::{fs, path::PathBuf};
use window_input::latency::FakeClock;

struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        Self(scratch::create_dir(
            std::env::temp_dir(),
            "browser stale listing",
        ))
    }
    fn text(&self) -> &str {
        self.0.to_str().unwrap()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn same_kind_and_text_are_a_new_request_even_through_the_public_state() {
    let dir = Folder::new();
    let old = dir.0.join("old.obj");
    fs::write(&old, b"v 1 2 3\n").unwrap();
    let mut app = App::new_cpu_preview();
    app.open_path_request(Kind::ImportObj, dir.text());
    assert!(app.open_file_browser());
    assert_eq!(
        app.file_browser().unwrap().selected_row().unwrap().path,
        old
    );
    fs::rename(&old, dir.0.join("fresh.obj")).unwrap();
    assert!(app.path_requests.cancel());
    app.path_requests.open(Kind::ImportObj, dir.text());
    assert!(
        app.file_browser().is_none(),
        "old prompt's rows were revived"
    );
    assert!(!app.file_browser_event(Event::TextEnter));
    assert_eq!(app.path_requests.text(), Some(dir.text()));
    assert!(app.file_browser_event(Event::TextCursorMove(1)));
    assert_eq!(
        app.file_browser().unwrap().selected_row().unwrap().label,
        "fresh.obj"
    );
}

#[test]
fn editing_away_then_back_cannot_revive_an_old_listing() {
    let dir = Folder::new();
    let mut app = App::new_cpu_preview();
    app.open_path_request(Kind::ProjectSaveAs, dir.text());
    assert!(app.open_file_browser());
    app.path_requests.push_char('x');
    assert!(app.file_browser().is_none());
    app.path_requests.pop_char();
    assert_eq!(app.path_requests.text(), Some(dir.text()));
    assert!(app.file_browser().is_none());
    assert!(!app.file_browser_event(Event::TextEnter));
}

#[test]
fn failed_reload_preserves_the_prompt_and_success_invalidates_prior_rows() {
    let dir = Folder::new();
    let session = dir.0.join("browser.bssession");
    let mut app = App::new_cpu_preview();
    app.save_session_to_path(&session).unwrap();
    app.open_path_request(Kind::ProjectOpen, dir.text());
    assert!(app.open_file_browser());
    assert!(
        app.load_session_from_path(&dir.0.join("missing.bssession"))
            .is_err()
    );
    assert_eq!(
        app.file_browser().unwrap().selected_row().unwrap().path,
        session
    );
    app.load_session_from_path(&session).unwrap();
    assert!(app.file_browser().is_none());
    assert!(!app.file_browser_event(Event::TextEnter));
}

#[test]
fn public_window_event_calls_still_list_and_select_immediately() {
    let dir = Folder::new();
    let models = dir.0.join("models");
    fs::create_dir(&models).unwrap();
    let object = models.join("cube.obj");
    fs::write(&object, b"v 0 0 0\n").unwrap();
    let mut app = App::new_cpu_preview();
    app.open_path_request(Kind::ImportObj, dir.text());
    let clock = FakeClock::new(500);
    assert!(app.handle_window_event(Event::TextCursorMove(1), &clock).0);
    assert_eq!(
        app.file_browser().unwrap().selected_row().unwrap().kind,
        RowKind::Folder
    );
    assert!(app.handle_window_event(Event::TextEnter, &clock).0);
    assert_eq!(
        app.file_browser().unwrap().selected_row().unwrap().path,
        object
    );
    assert!(app.handle_window_event(Event::TextEnter, &clock).0);
    assert_eq!(app.path_requests.text(), object.to_str());
    assert!(app.file_browser().is_none());
    assert_eq!(app.bg_pool.total_count(), 0);
}
