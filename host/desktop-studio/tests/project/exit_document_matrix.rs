//! A Studio session includes some editors' documents, while others keep
//! separate files. Exercise the same save and recovery routes with both.
use crate::scratch;

use daw::{decode_pcm16_wav, project::Project};
use desktop_studio::{
    DesktopStudioApp as App, background_actions::BackgroundAction, habit_editor::Action as Habit,
    modes_ui::ModeUiAction as Ui, motor_panel::MotorAction, orchard::project::Cut,
    session::recovery::Recovery, studio_shell::StudioId, win32_host::HostEvent as Event,
};
use std::{
    fs,
    path::{Path, PathBuf},
};
use timeline::time::{TICKS_PER_SECOND, Time};

const BOOK: &str = "schema=matrix-notebook-v1\n%% input\nx = 42\n";
const SOURCE: &str = "pub fn example() {}\n";
const PCM: &[u8] =
    include_bytes!("../../../../platform/mediaio/tests/fixtures/wav/golden_s16_stereo_48k.wav");
const REEL: &[u8] =
    include_bytes!("../../../../platform/mediaio/tests/fixtures/codec/pattern_256x256_4f.mp4");

struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        Self(scratch::create_dir(
            std::env::temp_dir(),
            "exit-document-matrix",
        ))
    }
    fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn send(app: &mut App, event: Event) {
    assert!(app.handle_event(event).unwrap(), "{event:?}");
}

fn supplied_frames() -> Vec<[i16; 2]> {
    let (rate, pcm) = decode_pcm16_wav(PCM).unwrap();
    assert_eq!(rate, 48000);
    assert!(!pcm.is_empty());
    pcm
}

fn fixture_song(path: &Path) {
    let mut song = Project::new(Time(28 * TICKS_PER_SECOND)).unwrap();
    let pcm = supplied_frames();
    for name in ["KCK", "SNR", "BAS", "LED"] {
        song.record(name, Time(0), &pcm).unwrap();
    }
    fs::write(path, song.save().unwrap()).unwrap();
}

fn cut(app: &mut App, dir: &Folder) {
    // Edit the real cut manifest. This route does not render or play the reels.
    for i in 1..=7 {
        fs::write(dir.file(&format!("{i:02}.mp4")), REEL).unwrap();
    }
    let song = dir.file("cue.daw");
    fixture_song(&song);
    let out = dir.file("cut");
    Cut::new(&dir.0, &song).unwrap().save(&out).unwrap();
    app.select_studio(StudioId::Media);
    app.open_cut(&out).unwrap();
    app.execute_mode_ui_action(Ui::MediaSelectShot(1)).unwrap();
    app.execute_mode_ui_action(Ui::MediaAdjustDissolve(-1))
        .unwrap();
}

fn dev_edit(app: &mut App, dir: &Folder) {
    let root = dir.file("core/example");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("Cargo.toml"), "[package]\nname = \"example\"\n").unwrap();
    fs::write(root.join("src/lib.rs"), SOURCE).unwrap();
    let dev = &mut app.workspace.interactive.dev;
    assert_eq!(dev.scan_workspace(&dir.0).unwrap(), 1);
    dev.select_file(1, &dir.0);
    dev.insert_char('!');
    assert!(dev.dirty);
}

const SEPARATE: [(&str, &str); 8] = [
    ("Level", "Habit level"),
    ("Terrain level", ".bslevel"),
    ("Audio mix", "Audio mix"),
    ("Media cut", "Media cut"),
    ("Motor diagram", "Motor diagram"),
    ("Sim notebook", "Sim notebook"),
    ("Engineering study", "Engineering study"),
    ("Dev source", "Dev source"),
];

fn edit(app: &mut App, dir: &Folder, name: &str) {
    match name {
        "Level" => {
            app.open_trail_folder(&dir.0).unwrap();
            app.execute_mode_ui_action(Ui::Habit(Habit::Place(0, 10)))
                .unwrap();
        }
        "Terrain level" => assert!(app.apply_sculpt_brush(0.5, 0.5, true)),
        "Audio mix" => {
            let path = dir.file("mix.daw");
            fixture_song(&path);
            app.select_studio(StudioId::Audio);
            app.open_mix(&path).unwrap();
            app.execute_mode_ui_action(Ui::AudioToggleMute(1)).unwrap();
        }
        "Media cut" => cut(app, dir),
        "Motor diagram" => {
            app.select_studio(StudioId::SimAnalysis);
            app.execute_mode_ui_action(Ui::Motor(MotorAction::Toggle))
                .unwrap();
            app.execute_mode_ui_action(Ui::Motor(MotorAction::Kp(1)))
                .unwrap();
            app.execute_mode_ui_action(Ui::Motor(MotorAction::Toggle))
                .unwrap();
        }
        "Sim notebook" => {
            let path = dir.file("input.book");
            fs::write(&path, BOOK).unwrap();
            app.select_studio(StudioId::SimAnalysis);
            app.open_notebook(&path).unwrap();
            send(app, Event::TextEnd);
            send(app, Event::TextChar('0'));
        }
        "Engineering study" => {
            app.run_script_text("switch_mode cad\nstudy_new").unwrap();
        }
        "Dev source" => dev_edit(app, dir),
        _ => panic!("unknown editor {name}"),
    }
    assert!(
        app.unsaved_documents().contains(&name),
        "{name}: {:?}",
        app.unsaved_documents()
    );
}

fn expect_names(message: &str, names: &[(&str, &str)]) {
    for (_, notice) in names {
        assert!(message.contains(*notice), "missing {notice} in {message}");
    }
}

fn round_trip(names: &[(&str, &str)]) {
    let dir = Folder::new();
    let project = dir.file("saved.bssession");
    let mut app = App::new_cpu_preview();
    for (name, _) in names {
        edit(&mut app, &dir, name);
    }
    app.select_studio(StudioId::Dcc);
    assert!(app.save_project().unwrap_err().contains("Untitled"));
    app.save_project_as(&project).unwrap();
    assert!(
        app.mode_status.contains("Saved project"),
        "{}",
        app.mode_status
    );
    expect_names(&app.mode_status, names);
    let mut recovery = Recovery::new(&project);
    let fatal = app.recover_before_fatal(Some(&mut recovery), "presentation failed".to_owned());
    assert!(fatal.contains("--session"), "{fatal}");
    expect_names(&fatal, names);
    for (name, _) in names {
        assert!(app.unsaved_documents().contains(name), "{name}");
    }
    for path in [project.as_path(), recovery.path().unwrap()] {
        let mut reopened = App::new_cpu_preview();
        reopened.open_project(path).unwrap();
        if names.iter().any(|(name, _)| *name == "Dev source") {
            let dev = &reopened.workspace.interactive.dev;
            assert!(dev.dirty);
            assert_eq!(dev.edit_lines, app.workspace.interactive.dev.edit_lines);
            assert_eq!(
                fs::read_to_string(dir.file("core/example/src/lib.rs")).unwrap(),
                SOURCE
            );
            assert_eq!(reopened.unsaved_documents(), ["Dev source"]);
        } else {
            assert!(
                reopened.unsaved_documents().is_empty(),
                "{:?}",
                reopened.unsaved_documents()
            );
        }
        assert!(reopened.study_project().is_none());
        assert!(
            reopened
                .export_playable_level("empty")
                .sculpt_stamps
                .is_empty()
        );
    }
    if names.iter().any(|(name, _)| *name == "Sim notebook") {
        assert_eq!(fs::read_to_string(dir.file("input.book")).unwrap(), BOOK);
    }
    send(&mut app, Event::Close);
    app.step_and_render().unwrap();
    send(&mut app, Event::TextEscape);
    assert!(app.new_project().is_err());
    send(&mut app, Event::NewProject);
    assert_eq!(app.project_prompt().unwrap().0, "Discard unsaved changes");
    send(&mut app, Event::TextEscape);
    for (name, _) in names {
        assert!(app.unsaved_documents().contains(name), "{name}");
    }
    if names.len() == SEPARATE.len() {
        check_full_prompt(&mut app, &dir);
    }
}

fn check_full_prompt(app: &mut App, dir: &Folder) {
    use desktop_studio::viewport::{StudioFramebuffer, rgb};
    let obj = dir.file("triangle.obj");
    fs::write(&obj, "v 0 0 0\nv 3 0 0\nv 0 3 0\nf 1 2 3\n").unwrap();
    app.load_obj_from_path(&obj).unwrap();
    app.dcc_stage_toggle_foot_ik().unwrap();
    let editors = &mut app.workspace.interactive;
    editors.cad.cycle_solid();
    assert!(editors.media.split_selected_at_playhead());
    editors
        .ensure_image_doc(64, 64)
        .unwrap()
        .fill_layer_srgb(0, [23, 89, 123, 255])
        .unwrap();
    editors.sim.adjust_load(12.);
    editors.geo.cycle_preset();
    editors.audio.stereo_export = !editors.audio.stereo_export;
    assert!(editors.eda.toggle_trace(4, 3));
    editors.dev.insert_char('?');
    app.run_script_text("math_graph_new\nmath_graph_add math.constant 2.5\nmath_graph_export area 0\ngraph_new\ngraph_add image.gradient 0 0").unwrap();
    let names = app.unsaved_documents();
    assert!(names.contains(&"Math graph") && names.contains(&"Imported mesh"));
    let mut expected = StudioFramebuffer::new(1280, 720);
    let mut last = String::new();
    let mut lines = 1;
    for name in names {
        let name = if name == "Level" { "Habit level" } else { name };
        let next = if last.is_empty() {
            name.to_owned()
        } else {
            format!("{last}  /  {name}")
        };
        if expected.measure_text_w(&next, 1) > 500 {
            lines += 1;
            last = name.to_owned();
        } else {
            last = next;
        }
    }
    assert!(
        lines > 3 && last.contains("Imported mesh"),
        "lines={lines} last={last}"
    );
    expected.clear(rgb(25, 34, 49));
    expected.draw_text(388, 333, 1, &last, rgb(173, 195, 221));
    send(app, Event::Close);
    app.step_and_render().unwrap();
    let actual = app.framebuffer();
    for row in 333..347 {
        let band = (row * 1280 + 388)..(row * 1280 + 888);
        assert!(
            actual.pixels()[band.clone()] == expected.pixels()[band],
            "missing last line {last} at row {row}"
        );
    }
    send(app, Event::TextEscape);
}

#[test]
fn independent_documents_and_dev_source_survive_save_as_and_fatal_rescue() {
    for item in SEPARATE {
        round_trip(&[item]);
    }
}

#[test]
fn combined_hidden_documents_remain_visible_after_save_as_and_rescue() {
    round_trip(&SEPARATE);
}

#[test]
fn uncommitted_study_and_beam_inputs_are_not_the_saved_revision() {
    for study in [false, true] {
        let mut app = App::new_cpu_preview();
        let dir = Folder::new();
        let (action, label) = if study {
            app.run_script_text(&format!(
                "switch_mode cad\nstudy_new\nstudy_save {}",
                dir.file("rail").display()
            ))
            .unwrap();
            (Ui::StudyCommand("study_length 100"), "Pending study edit")
        } else {
            app.select_studio(StudioId::SimAnalysis);
            (Ui::SimAdjustLoad(3.), "Pending Sim edit")
        };
        let project = dir.file("project.bssession");
        app.save_project_as(&project).unwrap();
        assert!(
            app.unsaved_documents().is_empty(),
            "{:?}",
            app.unsaved_documents()
        );
        app.set_background_ui_actions(true);
        app.execute_mode_ui_action(action).unwrap();
        let solve = BackgroundAction::SolveFem;
        assert!(app.background_action_job(solve).is_some());
        assert!(
            app.unsaved_documents().contains(&label),
            "{:?}",
            app.unsaved_documents()
        );
        app.save_project().unwrap();
        assert!(app.mode_status.contains(label), "{}", app.mode_status);
        let mut recovery = Recovery::new(&project);
        let fatal = app.recover_before_fatal(Some(&mut recovery), "test failure".into());
        assert!(fatal.contains(label), "{fatal}");
        assert!(app.new_project().is_err());
        assert!(app.cancel_background_action(solve));
        assert!(!app.unsaved_documents().contains(&label));
        app.new_project().unwrap();
        assert!(app.unsaved_documents().is_empty());
    }
}

#[cfg(target_os = "linux")]
#[test]
fn hidden_active_and_unplaced_audio_are_distinguished_from_the_saved_song_and_math() {
    use desktop_studio::{
        daw_io::RecordState,
        path_requests::{PathRequestKind, PathRequestOutcome},
    };
    use foundation::path::Canonical as _;
    use std::{
        env,
        process::Command,
        time::{Duration, Instant},
    };
    const CASE: &str =
        "hidden_active_and_unplaced_audio_are_distinguished_from_the_saved_song_and_math";
    const MODE: &str = "STUDIO_MATRIX_DISK_INPUT";
    if env::var(MODE).as_deref() != Ok(CASE) {
        let temp = Folder::new();
        let root = temp.0.canonical().unwrap();
        fs::write(root.join("case"), CASE).unwrap();
        // Decode the checked-in fixture once and submit its existing PCM to
        // SDL's disk input in the float format used by the capture worker.
        let bytes: Vec<_> = supplied_frames()
            .into_iter()
            .flatten()
            .flat_map(|sample| (f32::from(sample) / 32768.).to_le_bytes())
            .collect();
        fs::write(root.join("input.raw"), bytes).unwrap();
        let result = Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                &crate::child_test::exact(module_path!(), CASE),
                "--nocapture",
                "--test-threads",
                "1",
            ])
            .current_dir(&root)
            .env(MODE, CASE)
            .env("FORGE_SCRATCH_DIR", &root)
            .env_remove("SDL_DYNAMIC_API")
            .env_remove("SDL3_DYNAMIC_API")
            .env("SDL_AUDIODRIVER", "disk")
            .env("SDL_AUDIO_DRIVER", "disk")
            .env("SDL_AUDIO_DISK_INPUT_FILE", root.join("input.raw"))
            .env("SDL_AUDIO_DISK_OUTPUT_FILE", root.join("unused.raw"))
            .status()
            .unwrap();
        assert!(result.success());
        assert_eq!(fs::read_to_string(root.join("complete")).unwrap(), CASE);
        return;
    }
    assert_eq!(env::var("SDL_AUDIO_DRIVER").as_deref(), Ok("disk"));
    assert_eq!(env::var("SDL_AUDIODRIVER").as_deref(), Ok("disk"));
    assert_eq!(fs::read_to_string("case").unwrap(), CASE);
    assert_eq!(
        PathBuf::from(env::var_os("SDL_AUDIO_DISK_INPUT_FILE").unwrap()),
        env::current_dir().unwrap().join("input.raw")
    );
    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::Audio);
    let original = supplied_frames();
    app.open_daw_workspace()
        .unwrap()
        .record_audio_take("Original", Time(0), &original)
        .unwrap();
    app.select_studio(StudioId::Dcc);
    send(&mut app, Event::QuickSaveSession);
    let project = app.project_path().expect("untitled quicksave");
    app.select_studio(StudioId::Audio);
    app.run_script_text("daw_record").unwrap();
    app.select_studio(StudioId::Dcc);
    assert!(app.unsaved_documents().contains(&"DAW recording"));
    assert!(app.new_project().unwrap_err().contains("DAW recording"));
    assert!(
        app.open_project(&project)
            .unwrap_err()
            .contains("DAW recording")
    );
    send(&mut app, Event::QuickSaveSession);
    assert!(
        app.mode_status.contains("Saved project") && app.mode_status.contains("DAW recording"),
        "{}",
        app.mode_status
    );
    let ws = app.daw_workspace_mut().unwrap();
    let started = Instant::now();
    loop {
        match ws.recording_state() {
            RecordState::Recording { frames } if frames >= original.len() => break,
            RecordState::Failed(error) => panic!("{error}"),
            _ => {}
        }
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "SDL disk input did not arrive"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        ws.finish_recording("Original")
            .unwrap_err()
            .contains("already exists")
    );
    let stopped = ws.recording_state();
    assert!(matches!(stopped,RecordState::Stopped{frames} if frames>=original.len()));
    let song = ws.save_daw_bytes().unwrap();
    let named = Path::new("song.bssession");
    app.save_project_as(named).unwrap();
    assert!(
        app.mode_status.contains("DAW recording"),
        "{}",
        app.mode_status
    );
    let saved = fs::read(named).unwrap();
    let mut recovery = Recovery::new(named);
    recovery.checkpoint(&app).unwrap();
    let slot = recovery.path().unwrap().to_owned();
    let prior = fs::read(&slot).unwrap();
    let refused = recovery.finish(&app).unwrap_err();
    assert!(refused.contains("unplaced take"), "{refused}");
    assert_eq!(fs::read(&slot).unwrap(), prior);
    assert_eq!(app.daw_workspace().unwrap().recording_state(), stopped);
    app.run_script_text(
        "math_graph_new\nmath_graph_add math.constant 2.5\nmath_graph_export area 0",
    )
    .unwrap();
    let math = app
        .run_script_text("query math_graph")
        .unwrap()
        .queries
        .remove(0)
        .1;
    assert!(app.save_project().unwrap_err().contains("math_graph_save"));
    assert_eq!(fs::read(named).unwrap(), saved);
    let fatal = app.recover_before_fatal(Some(&mut recovery), "presentation failed".into());
    assert!(
        fatal.contains("DAW recording") && fatal.contains("--session"),
        "{fatal}"
    );
    let mut cold = App::new_cpu_preview();
    cold.open_project(recovery.path().unwrap()).unwrap();
    assert_eq!(
        cold.run_script_text("query math_graph")
            .unwrap()
            .queries
            .remove(0)
            .1,
        math
    );
    assert_eq!(
        cold.daw_workspace().unwrap().save_daw_bytes().unwrap(),
        song
    );
    assert_eq!(
        cold.daw_workspace().unwrap().recording_state(),
        RecordState::Idle
    );
    assert!(app.project_doc("math_graph").is_none());
    let refused = app
        .run_script_text("load_session song.bssession")
        .unwrap_err();
    assert!(
        refused.contains("Math graph") && refused.contains("DAW recording"),
        "{refused}"
    );
    send(&mut app, Event::QuickLoadSession);
    assert!(
        app.mode_status.contains("Math graph") && app.mode_status.contains("DAW recording"),
        "{}",
        app.mode_status
    );
    assert!(app.open_project(named).is_err());
    assert!(app.new_project().is_err());
    app.open_path_request(PathRequestKind::ProjectOpen, "song.bssession");
    assert!(matches!(app.submit_path_request().unwrap(),
        PathRequestOutcome::NeedsDiscardConfirmation{unsaved,..} if unsaved.contains("DAW recording") && unsaved.contains("Math graph")
    ));
    send(&mut app, Event::TextEscape);
    send(&mut app, Event::NewProject);
    assert_eq!(app.project_prompt().unwrap().0, "Discard unsaved changes");
    send(&mut app, Event::TextEscape);
    send(&mut app, Event::Close);
    app.step_and_render().unwrap();
    send(&mut app, Event::TextEscape);
    app.select_studio(StudioId::Audio);
    send(&mut app, Event::Click { x: 170, y: 387 });
    send(
        &mut app,
        Event::ViewportPointerDown {
            x: 170,
            y: 387,
            right_button: false,
            shift: false,
        },
    );
    send(&mut app, Event::ViewportPointerUp);
    assert!(app.mode_status.contains("recording"), "{}", app.mode_status);
    assert!(
        app.run_script_text("daw_close")
            .unwrap_err()
            .contains("recording")
    );
    assert_eq!(app.daw_workspace().unwrap().recording_state(), stopped);
    assert_eq!(app.daw_workspace().unwrap().save_daw_bytes().unwrap(), song);
    assert_eq!(
        app.run_script_text("query math_graph")
            .unwrap()
            .queries
            .remove(0)
            .1,
        math
    );
    app.run_script_text("math_graph_save").unwrap();
    let ws = app.daw_workspace_mut().unwrap();
    ws.finish_recording("Placed").unwrap();
    let placed = ws.take_buffer_handle("Placed").unwrap().frames().to_vec();
    assert_eq!(&placed[..original.len()], original.as_slice());
    app.save_project().unwrap();
    assert!(!app.mode_status.contains("DAW recording"));
    assert!(
        app.unsaved_documents().is_empty(),
        "{:?}",
        app.unsaved_documents()
    );
    let mut reopened = App::new_cpu_preview();
    reopened.open_project(named).unwrap();
    assert_eq!(
        reopened
            .daw_workspace()
            .unwrap()
            .take_buffer_handle("Placed")
            .unwrap()
            .frames(),
        placed.as_slice()
    );
    assert!(!app.handle_event(Event::Close).unwrap());
    fs::write("complete", CASE).unwrap();
}

#[test]
fn finishing_keeps_the_prior_checkpoint_until_the_level_is_saved() {
    let dir = Folder::new();
    let project = dir.file("scene.bssession");
    let mut app = App::new_cpu_preview();
    app.save_project_as(&project).unwrap();
    let mut recovery = Recovery::new(&project);
    app.set_project_doc("notes", "prior".into()).unwrap();
    recovery.checkpoint(&app).unwrap();
    let backup = recovery.path().unwrap().to_owned();
    let prior = fs::read(&backup).unwrap();
    app.set_project_doc("notes", "latest".into()).unwrap();
    assert!(app.apply_sculpt_brush(0.5, 0.5, true));
    let error = recovery.finish(&app).unwrap_err();
    assert!(error.contains("Terrain level"), "{error}");
    assert_eq!(recovery.path(), Some(backup.as_path()));
    assert_eq!(fs::read(&backup).unwrap(), prior);
    let mut reopened = App::new_cpu_preview();
    reopened.open_project(&project).unwrap();
    assert_eq!(reopened.project_doc("notes").as_deref(), Some("latest"));
    assert!(app.unsaved_documents().contains(&"Terrain level"));
    let authored = app.export_playable_level("level");
    let file = dir.file("level.bslevel");
    app.export_level_to_path(&file).unwrap();
    let loaded = live_link::level::PlayableLevel::load_from_path(&file).unwrap();
    assert_eq!(loaded.sculpt_stamps, authored.sculpt_stamps);
    recovery.finish(&app).unwrap();
    assert!(!backup.exists());
    assert!(recovery.path().is_none());
    app.save_project().unwrap();
    assert!(!app.handle_event(Event::Close).unwrap());
}

#[test]
fn an_unassigned_graph_does_not_hide_settings_or_dirty_an_embedded_layer_mesh_and_song() {
    use desktop_studio::project_docs::image_doc;
    let dir = Folder::new();
    let project = dir.file("scene.bssession");
    let obj = dir.file("triangle.obj");
    fs::write(&obj, "v 0 0 0\nv 3 0 0\nv 0 3 0\nf 1 2 3\n").unwrap();
    let mut app = App::new_cpu_preview();
    app.load_obj_from_path(&obj).unwrap();
    let image = &mut app.workspace.interactive;
    image.ensure_image_doc(64, 64).unwrap();
    image
        .image_doc
        .as_mut()
        .unwrap()
        .fill_layer_srgb(0, [10, 200, 30, 255])
        .unwrap();
    let layer = image_doc::capture(&app).unwrap().unwrap();
    app.select_studio(StudioId::Audio);
    let song = app.open_daw_workspace().unwrap();
    song.record_audio_take("Plate", Time(0), &supplied_frames())
        .unwrap();
    let song = song.save_daw_bytes().unwrap();
    app.select_studio(StudioId::Dcc);
    app.run_script_text("graph_new\ngraph_add image.gradient 0 0")
        .unwrap();
    app.sun_angle_idx = 1;
    let before = app.unsaved_documents();
    for name in [
        "Project settings",
        "Image layers",
        "DAW workspace",
        "Imported mesh",
        "Graph draft",
    ] {
        assert!(before.contains(&name), "missing {name} in {before:?}");
    }
    app.save_project_as(&project).unwrap();
    assert_eq!(app.unsaved_documents(), ["Graph draft"]);
    let expected = desktop_studio::StudioSessionData::load_from_path(&project).unwrap();
    let mesh = expected.studio_doc("imported_mesh").unwrap();
    let mut recovery = Recovery::new(&project);
    fs::remove_file(obj).unwrap();
    let fatal = app.recover_before_fatal(Some(&mut recovery), "presentation failed".into());
    assert!(
        fatal.contains("Graph draft") && fatal.contains("unassigned"),
        "{fatal}"
    );
    for file in [project.as_path(), recovery.path().unwrap()] {
        let mut cold = App::new_cpu_preview();
        cold.open_project(file).unwrap();
        assert_eq!(cold.unsaved_documents(), ["Graph draft"]);
        assert_eq!(cold.sun_angle_idx, 1);
        assert_eq!(
            image_doc::capture(&cold).unwrap().as_deref(),
            Some(layer.as_str())
        );
        assert_eq!(
            cold.daw_workspace().unwrap().save_daw_bytes().unwrap(),
            song
        );
        cold.run_script_text("graph_abort").unwrap();
        assert_eq!(
            cold.capture_project().unwrap().studio_doc("imported_mesh"),
            Some(mesh)
        );
        assert!(
            cold.unsaved_documents().is_empty(),
            "{:?}",
            cold.unsaved_documents()
        );
    }
}

#[test]
fn missing_folder_and_failed_math_rescue_keep_the_last_good_copy_retryable() {
    let dir = Folder::new();
    let named = dir.file("missing/recovery.bssession");
    assert!(!named.parent().unwrap().exists());
    let mut recovery = Recovery::new(&named);
    let mut app = App::new_cpu_preview();
    edit(&mut app, &dir, "Sim notebook");
    app.run_script_text(
        "math_graph_new\nmath_graph_add math.constant 2.5\nmath_graph_export area 0",
    )
    .unwrap();
    let fatal = app.recover_before_fatal(Some(&mut recovery), "presentation failed".into());
    assert!(
        fatal.contains("Sim notebook")
            && fatal.contains("Math graph")
            && fatal.contains("--session"),
        "{fatal}"
    );
    let backup = recovery.path().unwrap().to_owned();
    let prior = fs::read(&backup).unwrap();
    assert!(app.project_path().is_none() && !named.exists());
    app.run_script_text("math_graph_add math.add").unwrap();
    let refused = app.recover_before_fatal(Some(&mut recovery), "presentation failed".into());
    for phrase in [
        "presentation failed",
        "Recovery also failed",
        "Math graph",
        "Sim notebook",
    ] {
        assert!(refused.contains(phrase), "{refused}");
    }
    assert!(!refused.contains("Open the recovery copy"), "{refused}");
    assert_eq!(fs::read(&backup).unwrap(), prior);
    app.run_script_text("graph_abort kind=math").unwrap();
    app.set_project_doc("notes", "retry".into()).unwrap();
    recovery.checkpoint(&app).unwrap();
    assert_eq!(recovery.path(), Some(backup.as_path()));
    let data = desktop_studio::StudioSessionData::load_from_path(&backup).unwrap();
    assert_eq!(data.studio_doc("notes"), Some("retry"));
    assert!(data.studio_doc("math_graph").is_none());
    assert!(app.unsaved_documents().contains(&"Sim notebook"));
    assert_eq!(fs::read_to_string(dir.file("input.book")).unwrap(), BOOK);
}

#[test]
fn accepted_beam_without_another_input_event_reaches_the_next_checkpoint() {
    use std::time::{Duration, Instant};

    let dir = Folder::new();
    let project = dir.file("beam.bssession");
    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::SimAnalysis);
    let before = app.workspace.interactive.sim.load_kn;
    app.save_project_as(&project).unwrap();
    let original = fs::read(&project).unwrap();
    app.set_background_ui_actions(true);
    app.execute_mode_ui_action(Ui::SimAdjustLoad(3.)).unwrap();
    let job = app
        .background_action_job(BackgroundAction::SolveFem)
        .unwrap();
    let mut recovery = Recovery::new(&project);
    let now = Instant::now();
    recovery.update(&app, now, true).unwrap();
    let mut cold = App::new_cpu_preview();
    cold.open_project(recovery.path().unwrap()).unwrap();
    assert_eq!(cold.workspace.interactive.sim.load_kn, before);
    drop(cold);

    let until = Instant::now() + Duration::from_secs(120);
    while !app.bg_pool.job_info(job).unwrap().completed {
        assert!(Instant::now() < until, "FEM job {job} did not finish");
        std::thread::sleep(Duration::from_millis(2));
    }
    app.step_and_render().unwrap();
    assert_eq!(app.workspace.interactive.sim.load_kn, before + 3.);
    assert!(app.unsaved_documents().contains(&"Sim analysis"));
    assert!(!app.unsaved_documents().contains(&"Pending Sim edit"));
    recovery
        .update(&app, now + Duration::from_secs(3), false)
        .unwrap();
    let mut cold = App::new_cpu_preview();
    cold.open_project(recovery.path().unwrap()).unwrap();
    assert_eq!(cold.workspace.interactive.sim.load_kn, before + 3.);
    assert_eq!(fs::read(&project).unwrap(), original);
    assert!(app.unsaved_documents().contains(&"Sim analysis"));
}
