//! DAW user transitions must preserve unplaced input, song bytes and undo.
//! The input fixture is read only by a Linux child with SDL's disk driver.
use crate::scratch;
use foundation::path::Canonical as _;

#[cfg(target_os = "linux")]
use desktop_studio::path_requests::{PathRequestKind, PathRequestOutcome};
use desktop_studio::{
    DesktopStudioApp as App,
    daw_io::RecordState,
    daw_workspace::{DawAction, DawUndoMemoryStats, DawWorkspace},
    document_undo::{DocumentKind, DocumentUndoStatus},
    modes_ui::ModeUiAction,
    path_requests::AuthoringPathKind,
    studio_shell::StudioId,
    win32_host::HostEvent as Event,
};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};
use timeline::time::Time;

const CASE: &str = "STUDIO_TAKE_TRANSITION";
const SONG: &str = "replacement.daw";
const PROJECT: &str = "song.bssession";
const RELOAD: &str = "daw_load replacement.daw";

struct Temp(PathBuf);

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// The commands use simple relative paths. Isolate the cwd and SDL configuration
// from every other test, including those running concurrently.
fn isolated(name: &str, run: impl FnOnce()) {
    if env::var(CASE).as_deref() == Ok(name) {
        assert_eq!(env::var("SDL_AUDIO_DRIVER").as_deref(), Ok("disk"));
        assert_eq!(env::var("SDL_AUDIODRIVER").as_deref(), Ok("disk"));
        assert_eq!(fs::read_to_string("case").unwrap(), name);
        run();
        fs::write("complete", name).unwrap();
        return;
    }
    let dir = Temp(scratch::create_dir(
        foundation::native::resolve_scratch_dir(None),
        "take-transition",
    ));
    let root = dir.0.canonical().unwrap();
    fs::write(root.join("case"), name).unwrap();
    let result = Command::new(env::current_exe().unwrap())
        .args([
            "--exact",
            &crate::child_test::exact(module_path!(), name),
            "--nocapture",
            "--test-threads",
            "1",
        ])
        .current_dir(&root)
        .env(CASE, name)
        .env("FORGE_SCRATCH_DIR", &root)
        .env_remove("SDL_DYNAMIC_API")
        .env_remove("SDL3_DYNAMIC_API")
        .env("SDL_AUDIODRIVER", "disk")
        .env("SDL_AUDIO_DRIVER", "disk")
        .env("SDL_AUDIO_DISK_INPUT_FILE", root.join("input.raw"))
        .env("SDL_AUDIO_DISK_OUTPUT_FILE", root.join("unused.raw"))
        .status()
        .unwrap();
    assert!(result.success(), "isolated {name} failed");
    assert_eq!(fs::read_to_string(root.join("complete")).unwrap(), name);
}

fn song() -> App {
    let mut other = DawWorkspace::new(1.0).unwrap();
    other
        .record_audio_take("Other", Time(0), &[[390, -128]; 96])
        .unwrap();
    other.save_daw_file(Path::new(SONG)).unwrap();
    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::Audio);
    let ws = app.open_daw_workspace().unwrap();
    ws.record_audio_take("Original", Time(0), &[[43, -771]; 128])
        .unwrap();
    ws.set_strip_gain("Original", 0.375).unwrap();
    assert!(ws.undo().unwrap());
    assert!(ws.dirty() && ws.can_undo() && ws.can_redo());
    app
}

struct Song {
    bytes: Vec<u8>,
    path: Option<PathBuf>,
    undo: DocumentUndoStatus,
    memory: DawUndoMemoryStats,
    recording: RecordState,
}

impl Song {
    fn snapshot(app: &App) -> Self {
        let ws = app.daw_workspace().unwrap();
        Self {
            bytes: ws.save_daw_bytes().unwrap(),
            path: ws.path().map(Path::to_owned),
            undo: app.document_undo_status(DocumentKind::Daw),
            memory: app.daw_undo_memory_stats(),
            recording: ws.recording_state(),
        }
    }

    fn unchanged(&self, app: &App) {
        let now = Self::snapshot(app);
        assert!(self.bytes == now.bytes, "song changed on refusal");
        assert_eq!(self.path, now.path);
        assert_eq!(self.undo, now.undo);
        assert_eq!(self.memory, now.memory);
        assert_eq!(self.recording, now.recording);
    }
}

fn send(app: &mut App, event: Event) {
    assert!(app.handle_event(event).unwrap(), "{event:?}");
}

fn press(x: i32, y: i32) -> Event {
    Event::ViewportPointerDown {
        x,
        y,
        shift: false,
        right_button: false,
    }
}

fn back_to_pattern(app: &mut App) {
    // Center of the DAW's BACK TO PATTERN button.
    send(app, Event::Click { x: 170, y: 387 });
    send(app, press(170, 387));
    send(app, Event::ViewportPointerUp);
}

fn refuse_prompt(app: &mut App, reason: &str) {
    app.open_path_request(AuthoringPathKind::OpenDawSong, SONG);
    let error = app.submit_path_request().unwrap_err();
    assert!(error.contains(reason), "{error}");
    assert_eq!(app.project_prompt().unwrap().2, Some(error.as_str()));
    assert!(app.cancel_path_request());
}

#[test]
fn user_close_protects_unsaved_song_until_song_or_project_save() {
    isolated(
        "user_close_protects_unsaved_song_until_song_or_project_save",
        || {
            let mut app = song();
            let prior = Song::snapshot(&app);
            back_to_pattern(&mut app);
            assert!(
                app.mode_status.contains("Save the song"),
                "{}",
                app.mode_status
            );
            prior.unchanged(&app);
            assert_eq!(app.active_undo_document(), Some(DocumentKind::Daw));
            let err = app
                .execute_mode_ui_action(ModeUiAction::AudioDaw(DawAction::Close))
                .unwrap_err();
            assert!(err.contains("Save the song"), "{err}");
            prior.unchanged(&app);
            let err = app.run_script_text("daw_close").unwrap_err();
            assert!(err.contains("Save the song"), "{err}");
            prior.unchanged(&app);

            app.run_script_text("daw_save saved.daw\ndaw_close")
                .unwrap();
            assert_eq!(fs::read("saved.daw").unwrap(), prior.bytes);
            assert_eq!(app.active_undo_document(), Some(DocumentKind::AudioPattern));
            app.run_script_text("daw_load saved.daw\ndaw_track_gain Original 0.5")
                .unwrap();
            app.save_project_as(Path::new(PROJECT)).unwrap();
            assert!(!app.daw_workspace().unwrap().dirty());
            back_to_pattern(&mut app);
            assert!(app.daw_workspace().is_none());
            let mut cold = App::new_cpu_preview();
            cold.open_project(Path::new(PROJECT)).unwrap();
            assert_eq!(
                cold.daw_workspace()
                    .unwrap()
                    .strip_gain("Original")
                    .unwrap(),
                Some(0.5)
            );
        },
    );
}

#[test]
fn rejected_load_preserves_history_and_focus_then_retries_cleanly() {
    isolated(
        "rejected_load_preserves_history_and_focus_then_retries_cleanly",
        || {
            let mut app = song();
            let prior = Song::snapshot(&app);
            refuse_prompt(&mut app, "Save the song");
            prior.unchanged(&app);
            app.select_studio(StudioId::Dcc);
            let err = app.run_script_text(RELOAD).unwrap_err();
            assert!(err.contains("Save the song"), "{err}");
            assert_eq!(app.active_studio, StudioId::Dcc);
            prior.unchanged(&app);

            app.save_project_as(Path::new(PROJECT)).unwrap();
            let saved = Song::snapshot(&app);
            fs::write("bad.daw", b"truncated").unwrap();
            assert!(app.run_script_text("daw_load bad.daw").is_err());
            assert_eq!(app.active_studio, StudioId::Dcc);
            saved.unchanged(&app);
            app.run_script_text(RELOAD).unwrap();
            assert_eq!(app.active_studio, StudioId::Audio);
            let ws = app.daw_workspace().unwrap();
            assert_eq!(ws.track_names(), ["Other"]);
            assert_eq!(ws.save_daw_bytes().unwrap(), fs::read(SONG).unwrap());
            assert!(!ws.can_undo() && !ws.can_redo() && !ws.dirty());
        },
    );
}

#[test]
fn failed_first_load_does_not_leave_an_empty_workspace() {
    isolated(
        "failed_first_load_does_not_leave_an_empty_workspace",
        || {
            let mut app = App::new_cpu_preview();
            app.select_studio(StudioId::Dcc);
            fs::write("bad.daw", b"incomplete").unwrap();
            assert!(app.run_script_text("daw_load bad.daw").is_err());
            assert!(app.daw_workspace().is_none());
            assert_eq!(app.active_studio, StudioId::Dcc);
        },
    );
}

#[test]
fn foreground_reload_guards_a_fresh_edit_after_cold_open() {
    isolated(
        "foreground_reload_guards_a_fresh_edit_after_cold_open",
        || {
            song().save_project_as(Path::new(PROJECT)).unwrap();
            let mut app = App::new_cpu_preview();
            app.open_project(Path::new(PROJECT)).unwrap();
            app.select_studio(StudioId::Audio);
            assert!(!app.daw_workspace().unwrap().dirty());
            app.run_script_text("daw_track_gain Original 0.25").unwrap();
            let dirty = Song::snapshot(&app);
            send(&mut app, Event::QuickLoadSession);
            assert!(
                app.mode_status.contains("Save the song"),
                "{}",
                app.mode_status
            );
            dirty.unchanged(&app);
            assert!(
                app.run_script_text(RELOAD)
                    .unwrap_err()
                    .contains("Save the song")
            );
            dirty.unchanged(&app);
            send(&mut app, Event::Undo);
            assert!(!app.daw_workspace().unwrap().dirty());
            assert!(app.daw_workspace().unwrap().can_redo());
            send(&mut app, Event::QuickLoadSession);
            let saved =
                desktop_studio::StudioSessionData::load_from_path(Path::new(PROJECT)).unwrap();
            let expected = if saved.is_settings_only() {
                "settings only imported"
            } else {
                "(F7)"
            };
            assert!(app.mode_status.contains(expected), "{}", app.mode_status);
            assert!(!app.daw_workspace().unwrap().can_redo());
            app.open_path_request(AuthoringPathKind::OpenDawSong, SONG);
            app.submit_path_request().unwrap();
            assert_eq!(app.daw_workspace().unwrap().track_names(), ["Other"]);
        },
    );
}

#[test]
fn confirmed_discard_and_low_level_close_remain_explicit() {
    isolated(
        "confirmed_discard_and_low_level_close_remain_explicit",
        || {
            let mut app = song();
            let before = Song::snapshot(&app);
            send(&mut app, Event::NewProject);
            assert_eq!(app.project_prompt().unwrap().0, "Discard unsaved changes");
            send(&mut app, Event::TextEscape);
            before.unchanged(&app);
            send(&mut app, Event::NewProject);
            send(&mut app, Event::TextEnter);
            assert!(app.daw_workspace().is_none());

            let mut app = song();
            app.close_daw_workspace().unwrap();
            assert_eq!(app.active_undo_document(), Some(DocumentKind::AudioPattern));
            assert!(app.daw_workspace().is_none());
        },
    );
}

#[cfg(target_os = "linux")]
fn sample(i: usize) -> [i16; 2] {
    // Independent input channel counters, exactly representable as float PCM.
    [(i % 8192) as i16 - 4096, 7013 - (i % 521) as i16]
}

#[cfg(target_os = "linux")]
fn pending_take(app: &mut App) -> usize {
    use std::time::{Duration, Instant};
    let input = env::current_dir().unwrap().join("input.raw");
    assert_eq!(
        PathBuf::from(env::var_os("SDL_AUDIO_DISK_INPUT_FILE").unwrap()),
        input
    );
    let frames = 10 * desktop_studio::daw_workspace::DAW_SAMPLE_RATE as usize;
    let bytes: Vec<u8> = (0..frames)
        .flat_map(sample)
        .flat_map(|v| (f32::from(v) / 32768.).to_le_bytes())
        .collect();
    fs::write(input, bytes).unwrap();
    app.run_script_text("daw_record").unwrap();
    assert_eq!(
        app.mode_status,
        "Requested recording from the default input"
    );
    // Reopening the same workspace is harmless. Replacing it while
    // recording is unsafe even before a take can be placed.
    app.run_script_text("daw_open").unwrap();
    for command in ["daw_close", RELOAD] {
        let error = app.run_script_text(command).unwrap_err();
        assert!(error.contains("recording"), "{command}: {error}");
    }
    let start = Instant::now();
    let ws = app.daw_workspace_mut().unwrap();
    loop {
        match ws.recording_state() {
            RecordState::Recording { frames } if frames >= 8192 => break,
            RecordState::Failed(message) => panic!("{message}"),
            _ => {}
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "no SDL disk capture"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    // The rejected placement must leave every frame available for retry.
    let error = ws.finish_recording("Original").unwrap_err();
    assert!(error.contains("already exists"), "{error}");
    let RecordState::Stopped { frames: kept } = ws.recording_state() else {
        panic!("lost recording")
    };
    assert!((8192..=frames).contains(&kept));
    kept
}

#[cfg(target_os = "linux")]
#[test]
fn unplaced_disk_take_survives_song_project_and_exit_refusals() {
    isolated(
        "unplaced_disk_take_survives_song_project_and_exit_refusals",
        || {
            let mut app = song();
            app.save_project_as(Path::new(PROJECT)).unwrap();
            let frames = pending_take(&mut app);
            let prior = Song::snapshot(&app);
            assert!(!prior.undo.dirty);
            app.run_script_text("daw_open").unwrap();
            prior.unchanged(&app);
            send(&mut app, Event::SaveProject);
            assert!(
                app.mode_status.contains("Saved project"),
                "{}",
                app.mode_status
            );
            prior.unchanged(&app);
            assert!(app.unsaved_documents().contains(&"DAW recording"));
            for command in [RELOAD, "daw_close", "load_session song.bssession"] {
                let err = app.run_script_text(command).unwrap_err();
                assert!(err.contains("recording"), "{command}: {err}");
                prior.unchanged(&app);
            }
            refuse_prompt(&mut app, "recording");
            prior.unchanged(&app);
            back_to_pattern(&mut app);
            assert!(app.mode_status.contains("recording"), "{}", app.mode_status);
            prior.unchanged(&app);

            for studio in [StudioId::Audio, StudioId::Dcc] {
                app.select_studio(studio);
                send(&mut app, Event::QuickLoadSession);
                assert!(app.mode_status.contains("recording"), "{}", app.mode_status);
                prior.unchanged(&app);
            }
            assert!(
                app.open_project(Path::new(PROJECT))
                    .unwrap_err()
                    .contains("recording")
            );
            assert!(app.new_project().unwrap_err().contains("recording"));
            app.open_path_request(PathRequestKind::ProjectOpen, PROJECT);
            assert!(matches!(app.submit_path_request().unwrap(),
                PathRequestOutcome::NeedsDiscardConfirmation { unsaved, .. } if unsaved.contains("DAW recording")
            ));
            send(&mut app, Event::TextEscape);
            send(&mut app, Event::Close);
            app.step_and_render().unwrap();
            send(&mut app, Event::TextEscape);
            prior.unchanged(&app);

            app.select_studio(StudioId::Audio);
            let report = app
                .daw_workspace_mut()
                .unwrap()
                .finish_recording("Recovered")
                .unwrap();
            assert_eq!((report.frames, report.dropped_frames), (frames, 0));
            assert_eq!(report.device_error, None);
            let ws = app.daw_workspace().unwrap();
            assert_eq!(ws.recording_state(), RecordState::Idle);
            assert!(ws.dirty() && ws.can_undo() && !ws.can_redo());
            let expected: Vec<_> = (0..frames).map(sample).collect();
            assert!(ws.take_buffer_handle("Recovered").unwrap().frames() == expected);
            app.save_project().unwrap();
            app.run_script_text("daw_close").unwrap();
            let mut cold = App::new_cpu_preview();
            cold.open_project(Path::new(PROJECT)).unwrap();
            let loaded = cold.daw_workspace().unwrap();
            assert!(loaded.take_buffer_handle("Recovered").unwrap().frames() == expected);
        },
    );
}

#[cfg(target_os = "linux")]
#[test]
fn explicit_project_and_exit_discard_still_require_confirmation() {
    isolated(
        "explicit_project_and_exit_discard_still_require_confirmation",
        || {
            let mut app = song();
            app.save_project_as(Path::new(PROJECT)).unwrap();
            pending_take(&mut app);
            app.open_path_request(PathRequestKind::ProjectOpen, PROJECT);
            assert!(matches!(app.submit_path_request().unwrap(),
                PathRequestOutcome::NeedsDiscardConfirmation { unsaved, .. } if unsaved.contains("DAW recording")
            ));
            assert!(matches!(
                app.submit_path_request().unwrap(),
                PathRequestOutcome::Completed { .. }
            ));
            assert_eq!(
                app.daw_workspace().unwrap().recording_state(),
                RecordState::Idle
            );
            app.select_studio(StudioId::Audio);
            pending_take(&mut app);
            send(&mut app, Event::Close);
            app.step_and_render().unwrap();
            send(&mut app, press(704, 430));
            assert!(!app.handle_event(Event::ViewportPointerUp).unwrap());
        },
    );
}
