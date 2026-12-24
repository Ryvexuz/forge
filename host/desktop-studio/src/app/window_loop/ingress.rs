//! Capture text once per native pump. Route each event through the live modal
//! state, including prompts opened earlier in that same batch.
use super::{DesktopStudioApp, HostEvent, Win32Window, recovery_after_event};
use crate::{pen_input::PaintedSample, session::recovery::Recovery};
use window_input::latency::Clock;

pub(super) struct FrameInput {
    /// Count the native batch even if a close request ends dispatch early.
    pub(super) received: u64,
    pub(super) painted: Vec<PaintedSample>,
    pub(super) keep_running: bool,
}

fn capture_text(app: &DesktopStudioApp) -> bool {
    app.confirming_close()
        || app.project_prompt_active()
        || app.dev_rename_open()
        || app.is_dev_text_editing()
        || app.showing_notebook()
}

impl FrameInput {
    fn new(count: usize) -> Self {
        Self {
            received: count as u64,
            painted: Vec::new(),
            keep_running: true,
        }
    }

    fn dispatch(&mut self, app: &mut DesktopStudioApp, event: HostEvent, clock: &impl Clock) {
        app.file_browser.window_input = true;
        let (keep_running, dab) = app.handle_window_event(event, clock);
        app.file_browser.window_input = false;
        self.keep_running = keep_running;
        if let Some(dab) = dab {
            self.painted.push(dab);
        }
    }
}

pub(super) fn pump(
    app: &mut DesktopStudioApp,
    window: &mut Win32Window,
    recovery: &mut Option<Recovery>,
) -> FrameInput {
    window.set_text_capture(capture_text(app));
    let events = app.trail_events(window);
    let mut input = FrameInput::new(events.len());
    for event in events {
        input.dispatch(app, event, window.clock());
        if event == HostEvent::Close && input.keep_running {
            window.cancel_close();
        }
        // A later event in this pump may close a newly installed project.
        if let Err(message) = recovery_after_event(app, recovery, input.keep_running) {
            app.show_ui_error("Recovery failed", &message);
        }
        if !input.keep_running {
            break;
        }
    }
    if input.keep_running {
        app.poll_file_browser();
    }
    input
}

#[cfg(test)]
mod tests {
    use super::{DesktopStudioApp, FrameInput, HostEvent as E, capture_text};
    use crate::studio_shell::StudioId;
    use window_input::{
        latency::FakeClock,
        pen::{PenPhase, PenSample, PenTimeSource},
    };

    #[test]
    fn prompts_own_queued_events_and_a_cancelled_stroke_does_not_resume() {
        let mut app = DesktopStudioApp::new_cpu_preview();
        app.select_studio(StudioId::ImageTexture);
        app.mark_startup_baseline();
        let clock = FakeClock::new(200);
        let tip = PenSample {
            id: 13,
            phase: PenPhase::Down,
            x: 33,
            y: 145,
            pressure: 0.5,
            tilt_x: -30,
            tilt_y: 46,
            rotation: 0,
            t0_us: 100,
            source: PenTimeSource::Synthetic,
        };
        let mut input = FrameInput::new(7);
        assert!(!capture_text(&app));
        input.dispatch(&mut app, E::SaveProjectAs, &clock);
        assert!(capture_text(&app));
        input.dispatch(&mut app, E::Pen(tip), &clock);
        assert!(input.painted.is_empty());
        input.dispatch(&mut app, E::TextEscape, &clock);
        assert!(!capture_text(&app));
        input.dispatch(&mut app, E::Pen(tip), &clock);
        input.dispatch(&mut app, E::PointerCancel, &clock);
        input.dispatch(
            &mut app,
            E::Pen(PenSample {
                phase: PenPhase::Move,
                x: 95,
                t0_us: 120,
                ..tip
            }),
            &clock,
        );
        assert_eq!(input.painted.len(), 1);
        assert_eq!(input.painted[0].sample, tip);
        assert_eq!(input.painted[0].painted_us, 200);
        input.dispatch(&mut app, E::Close, &clock);
        assert!(input.keep_running && capture_text(&app) && app.confirming_close());
        app.step_and_render().unwrap();
        let mut next = FrameInput::new(2);
        next.dispatch(&mut app, E::SelectStudio(StudioId::Cad), &clock);
        assert_eq!(app.active_studio, StudioId::ImageTexture);
        next.dispatch(&mut app, E::TextEscape, &clock);
        assert!(next.keep_running && !capture_text(&app) && app.project_is_dirty());
    }
}

#[cfg(test)]
mod browser_listing {
    use super::{DesktopStudioApp as App, FrameInput, HostEvent as E};
    use crate::{file_browser::RowKind, path_requests::PathRequestKind as Kind};
    use std::{
        fs,
        path::{Path, PathBuf},
        sync::mpsc,
    };
    use window_input::latency::FakeClock;

    struct Folder(PathBuf);
    impl Folder {
        fn new() -> Self {
            Self(crate::scratch::create_dir(
                std::env::temp_dir(),
                "browser-window",
            ))
        }
    }
    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn event(app: &mut App, event: E) {
        let mut frame = FrameInput::new(1);
        frame.dispatch(app, event, &FakeClock::new(1_000));
        assert!(frame.keep_running);
    }

    fn open(app: &mut App, path: &Path) {
        app.open_path_request(Kind::ImportObj, path.to_str().unwrap());
        event(app, E::TextCursorMove(1));
    }

    /// Occupy the real worker slot so the filesystem can change deterministically
    /// after input but before a queued request is allowed to resolve.
    fn occupy(app: &mut App) -> mpsc::Sender<()> {
        app.bg_pool.set_max_concurrent(1);
        let (tx, rx) = mpsc::channel();
        app.bg_pool
            .spawn_job("other work", move |_| {
                let _ = rx.recv();
                Ok("done".into())
            })
            .unwrap();
        tx
    }

    fn finish(app: &mut App) {
        app.bg_pool.join_all();
        app.poll_file_browser();
    }

    #[test]
    fn resolves_the_initial_path_off_thread_and_preserves_edits_while_waiting() {
        let dir = Folder::new();
        let later = dir.0.join("made after dispatch");
        let mut app = App::new_cpu_preview();
        let release = occupy(&mut app);
        open(&mut app, &later);
        assert_eq!(app.bg_pool.queued_count(), 1);
        let loading = app.file_browser().unwrap();
        assert_eq!(loading.folder(), None);
        assert!(loading.rows().is_empty());
        assert!(loading.notice().unwrap().contains("Reading"));
        for e in [E::TextChar('*'), E::TextChar('w'), E::TextEnter] {
            event(&mut app, e);
        }
        app.poll_file_browser();
        assert!(app.file_browser().unwrap().rows().is_empty());
        assert_eq!(app.path_requests.text(), later.to_str());
        fs::create_dir(&later).unwrap();
        let wanted = later.join(".wanted.obj");
        fs::write(&wanted, b"v 1 2 3\n").unwrap();
        fs::write(later.join("another.obj"), b"v 4 5 6\n").unwrap();
        drop(release);
        app.bg_pool.join_all();
        // The worker completed during an input batch. The unseen first row
        // cannot consume Enter before adoption at the end of the batch.
        event(&mut app, E::TextEnter);
        assert_eq!(app.path_requests.text(), later.to_str());
        app.poll_file_browser();
        let loaded = app.file_browser().unwrap();
        assert_eq!(loaded.folder(), Some(later.as_path()));
        assert!(loaded.show_hidden());
        assert_eq!(loaded.filter(), "w");
        assert_eq!(loaded.selected_row().unwrap().path, wanted);
        assert!(!loaded.rows().iter().any(|row| row.label == "another.obj"));
        event(&mut app, E::TextEnter);
        assert_eq!(app.path_requests.text(), wanted.to_str());
        assert!(app.file_browser().is_none());
    }

    #[test]
    fn a_second_up_discards_a_completed_but_unseen_directory_and_reselects_the_child() {
        let dir = Folder::new();
        let middle = dir.0.join("middle");
        let child = middle.join("child");
        fs::create_dir_all(&child).unwrap();
        fs::write(middle.join("stale.obj"), b"v 1 2 3\n").unwrap();
        fs::create_dir(dir.0.join("aaa")).unwrap();
        let mut app = App::new_cpu_preview();
        open(&mut app, &child);
        finish(&mut app);
        event(&mut app, E::TextColMove(-1));
        app.bg_pool.join_all();
        assert_eq!(app.file_browser().unwrap().folder(), Some(middle.as_path()));
        let release = occupy(&mut app);
        event(&mut app, E::TextColMove(-1));
        app.poll_file_browser();
        assert_eq!(app.bg_pool.queued_count(), 1);
        assert!(app.file_browser().unwrap().rows().is_empty());
        drop(release);
        finish(&mut app);
        let result = app.file_browser().unwrap();
        assert_eq!(result.folder(), Some(dir.0.as_path()));
        assert_eq!(result.selected_row().unwrap().path, middle);
        assert!(!result.rows().iter().any(|row| row.label == "stale.obj"));
    }

    #[test]
    fn queued_visits_are_retired_on_escape_replacement_and_successful_session_load() {
        let dir = Folder::new();
        let session = dir.0.join("reload.bssession");
        let mut app = App::new_cpu_preview();
        app.save_session_to_path(&session).unwrap();
        let release = occupy(&mut app);
        open(&mut app, &dir.0);
        event(&mut app, E::TextEscape);
        assert!(app.file_browser().is_none());
        assert_eq!(app.bg_pool.queued_count(), 0);
        assert_eq!(app.path_requests.text(), dir.0.to_str());
        open(&mut app, &dir.0);
        app.open_path_request(Kind::ImportObj, dir.0.to_str().unwrap());
        assert_eq!(app.bg_pool.queued_count(), 0);
        assert!(app.file_browser().is_none());
        open(&mut app, &dir.0);
        assert_eq!(app.bg_pool.queued_count(), 1);
        app.load_session_from_path(&session).unwrap();
        assert!(app.file_browser().is_none());
        app.poll_file_browser();
        assert_eq!(app.bg_pool.queued_count(), 0);
        drop(release);
        finish(&mut app);
        assert!(app.file_browser().is_none());
    }

    #[test]
    fn missing_volume_is_reported_in_place_and_back_can_recover() {
        let dir = Folder::new();
        let volume = dir.0.join("detachable");
        fs::create_dir(&volume).unwrap();
        let mut app = App::new_cpu_preview();
        open(&mut app, &dir.0);
        finish(&mut app);
        let release = occupy(&mut app);
        event(&mut app, E::TextEnter);
        assert!(app.file_browser().unwrap().rows().is_empty());
        fs::remove_dir(&volume).unwrap();
        drop(release);
        finish(&mut app);
        let failed = app.file_browser().unwrap();
        assert_eq!(failed.folder(), Some(volume.as_path()));
        assert!(failed.error().unwrap().contains("Cannot open"));
        assert!(failed.rows().iter().all(|r| r.kind == RowKind::Parent));
        event(&mut app, E::TextBackspace);
        finish(&mut app);
        assert_eq!(app.file_browser().unwrap().folder(), Some(dir.0.as_path()));
        assert!(app.file_browser().unwrap().error().is_none());
    }

    #[cfg(unix)]
    #[test]
    fn a_non_unicode_row_from_a_worker_cannot_change_the_prompt() {
        use std::os::unix::ffi::OsStringExt;
        let dir = Folder::new();
        let invalid = dir
            .0
            .join(std::ffi::OsString::from_vec(b"broken-\xff.obj".to_vec()));
        fs::write(&invalid, b"v 1 2 3\n").unwrap();
        let mut app = App::new_cpu_preview();
        open(&mut app, &dir.0);
        finish(&mut app);
        assert_eq!(
            app.file_browser().unwrap().selected_row().unwrap().path,
            invalid
        );
        event(&mut app, E::TextEnter);
        assert!(
            app.file_browser()
                .unwrap()
                .error()
                .unwrap()
                .contains("Unicode")
        );
        assert_eq!(app.path_requests.text(), dir.0.to_str());
    }
}
