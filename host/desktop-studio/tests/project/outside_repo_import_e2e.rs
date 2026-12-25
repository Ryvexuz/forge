//! W21-D: Studio run from a folder outside the repository whose name has a space,
//! with files imported by relative path, then restarted.
//!
//! Each window "launch" is a new process of this test binary whose working
//! directory is that folder. It turns on per-user settings the way the windowed
//! binary's startup does, then acts only through window events: key presses,
//! typed text and clicks, translated as the real window translates them. The
//! Rust API is used only to write the input files and to read results back.
//!
//! The compiled `broadsword-studio` is run from the same kind of folder for the
//! script verbs, and, when there is a display, as a real window.
//!
//! These tests need the native FFmpeg libraries for footage.

use crate::scratch;

use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use desktop_studio::modes_ui::{
    MEDIA_CLIP_BTN, UiRect, authoring_path_btn, document_buttons, document_path_requests,
    path_request_btn,
};
use desktop_studio::path_requests::{AuthoringPathKind, PathKind, PathRequestKind};
use desktop_studio::studio_settings::{
    SETTINGS_PATH_ENV, default_user_settings_path, enable_user_settings_on_this_thread,
};
use desktop_studio::studio_shell::{StudioId, StudioTheme};
use desktop_studio::viewport::{STUDIO_ORDER, tab_rect};
use desktop_studio::win32_host::{HostEvent, HostKey, translate_key_down};
use desktop_studio::{DesktopStudioApp, VisBufferSceneSource};
use window_input::latency::FakeClock;

const STUDIO_BIN: &str = env!("CARGO_BIN_EXE_broadsword-studio");
const LAUNCH_ENV: &str = "W21D_LAUNCH";

const VK_BACKSPACE: usize = 0x08;
const VK_ENTER: usize = 0x0D;
const VK_F9: usize = 0x78;

/// Relative to the folder Studio is started in. Every part has a space.
const CONFIG_DIR: &str = "my config";
const MESH: &str = "in coming/small tetra.obj";
const PICTURE: &str = "in coming/red card.png";
const TAKE: &str = "in coming/vocal take.wav";
const MUSIC: &str = "in coming/film music.wav";
const PROJECT: &str = "my work/my project.bssession";
const SONG: &str = "my work/my song.daw";
const VERB_PROJECT: &str = "my work/verb project.bssession";
/// What the first launch saw on screen, for the second to compare against.
const SEEN_PALETTE: &str = "seen palette.txt";

const TETRA: &str = "v 0 0 0\nv 1 0 0\nv 0 1 0\nv 0 0 1\nf 1 3 2\nf 1 2 4\nf 1 4 3\nf 2 3 4\n";

/// A new folder outside any Forge checkout, with spaces in its name. Removed on drop.
struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        let dir = scratch::create_dir(std::env::temp_dir(), "forge w21d my studio folder");
        assert!(
            dir.ancestors().all(|d| !d.join("forge.toml").exists()),
            "{} is inside a Forge checkout",
            dir.display()
        );
        for sub in ["in coming", "my work", CONFIG_DIR] {
            fs::create_dir(dir.join(sub)).unwrap();
        }
        Self(dir)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn settings_file(&self) -> PathBuf {
        self.path(CONFIG_DIR).join("broadsword").join("studio.settings")
    }

    fn write_inputs(&self) {
        fs::write(self.path(MESH), TETRA).unwrap();
        let pixels = [220_u8, 30, 20, 255].repeat(64 * 32);
        fs::write(
            self.path(PICTURE),
            mediaio::export_rgba_png_bytes(64, 32, &pixels).unwrap(),
        )
        .unwrap();
        for name in [TAKE, MUSIC] {
            let samples = vec![6_000_i16; 48_000 * 2];
            fs::write(
                self.path(name),
                mediaio::encode_pcm16_stereo_wav_bytes(48_000, &samples),
            )
            .unwrap();
        }
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// `program` started from `folder`, with the folder's own config directory as the
/// user's and nothing that points back into the source tree.
fn started_in(program: impl AsRef<std::ffi::OsStr>, folder: &Folder) -> Command {
    let mut command = Command::new(program);
    command.current_dir(&folder.0);
    for (key, _) in std::env::vars_os() {
        let name = key.to_string_lossy();
        if name.starts_with("CARGO") || name.starts_with("BROADSWORD_") {
            command.env_remove(&key);
        }
    }
    command
        .env("XDG_CONFIG_HOME", folder.path(CONFIG_DIR))
        .env("APPDATA", folder.path(CONFIG_DIR));
    command
}

/// Runs one window launch of this test binary inside `folder` to completion.
fn launch(folder: &Folder, which: &str) {
    let mut command = started_in(std::env::current_exe().unwrap(), folder);
    // The launch is a test binary: it still needs Cargo's library path to start.
    let output = command
        .args(["--exact", &crate::child_test::exact(module_path!(), "window_launch"), "--ignored", "--nocapture"])
        .env(LAUNCH_ENV, which)
        .output()
        .expect("start a launch");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains(&format!("launch {which} finished")),
        "launch {which}: {:?}\n{stdout}\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// The app behind the key translation and event entry the window uses.
struct Window {
    app: DesktopStudioApp,
    clock: FakeClock,
}

impl Window {
    /// Starts as the windowed binary does: opt in to the per-user settings, build
    /// the app, draw frames. The first frame queues the load and the second runs
    /// it, both before a user could act.
    fn start() -> Self {
        let settings = default_user_settings_path(|key| std::env::var_os(key))
            .expect("a per-user settings path");
        let cwd = std::env::current_dir().unwrap();
        assert!(
            settings.starts_with(&cwd) && cwd.to_str().unwrap().contains(' '),
            "{}",
            settings.display()
        );
        enable_user_settings_on_this_thread(settings);
        let mut window = Self {
            app: DesktopStudioApp::new_cpu_preview(),
            clock: FakeClock::new(1_000),
        };
        window.render();
        window.render();
        assert!(window.app.user_settings_path().is_some());
        assert_eq!(window.app.user_settings_notice(), None);
        window
    }

    fn render(&mut self) {
        self.app.step_and_render().expect("render");
    }

    #[track_caller]
    fn send(&mut self, ev: HostEvent) {
        assert!(
            self.app.handle_window_event(ev, &self.clock).0,
            "{ev:?} closed the window"
        );
        self.render();
    }

    #[track_caller]
    fn press(&mut self, vk: usize, ctrl: bool, shift: bool) {
        let captured = self.app.project_prompt().is_some()
            || self.app.command_palette.is_open()
            || self.app.jobs_panel.is_open();
        let key = HostKey {
            vk,
            ctrl,
            shift,
            captured,
            ..HostKey::default()
        };
        let ev = translate_key_down(key).expect("the window sends this key");
        self.send(ev);
    }

    #[track_caller]
    fn key(&mut self, vk: usize) {
        self.press(vk, false, false);
    }

    #[track_caller]
    fn type_text(&mut self, text: &str) {
        for ch in text.chars() {
            self.send(HostEvent::TextChar(ch));
        }
    }

    #[track_caller]
    fn click(&mut self, rect: UiRect) {
        self.send(HostEvent::ViewportPointerDown {
            x: rect.x + rect.w / 2,
            y: rect.y + rect.h / 2,
            right_button: false,
            shift: false,
        });
        self.send(HostEvent::ViewportPointerUp);
    }

    #[track_caller]
    fn tab(&mut self, studio: StudioId) {
        let index = STUDIO_ORDER.iter().position(|&s| s == studio).unwrap();
        let (x, y, w, h) = tab_rect(index);
        self.send(HostEvent::Click {
            x: x + w / 2,
            y: y + h / 2,
        });
        assert_eq!(self.app.active_studio, studio);
    }

    /// Clicks the button drawn with `label` in the current studio.
    #[track_caller]
    fn button(&mut self, label: &str) {
        let studio = self.app.active_studio;
        let button = document_buttons(studio)
            .iter()
            .find(|button| button.label == label)
            .unwrap_or_else(|| panic!("{studio:?} has no {label} button"));
        self.click(button.rect);
    }

    /// Runs a verb from the command palette.
    #[track_caller]
    fn palette(&mut self, verb: &str, args: &str) {
        self.press('P' as usize, true, true);
        assert!(self.app.command_palette.is_open());
        self.type_text(verb);
        self.key(VK_ENTER);
        let entry = self.app.command_palette.argument_entry();
        assert_eq!(entry.map(|(open, _)| open), Some(verb));
        self.type_text(args);
        self.key(VK_ENTER);
        assert!(
            !self.app.command_palette.is_open(),
            "{verb} {args}: {}",
            self.app.mode_status
        );
    }

    /// Opens the F9 file list and clicks the entry of `kind`.
    #[track_caller]
    fn file_list(&mut self, kind: impl Into<PathKind>) {
        self.key(VK_F9);
        assert!(self.app.jobs_panel.is_open());
        let studio = self.app.active_studio;
        let rect = match kind.into() {
            PathKind::Studio(kind) => document_path_requests(studio)
                .iter()
                .position(|&listed| listed == kind)
                .map(path_request_btn),
            PathKind::Authoring(kind) => authoring_path_btn(studio, kind),
        };
        self.click(rect.expect("the studio lists this file"));
    }

    /// Replaces the open prompt's text with the relative `path` and presses Enter.
    #[track_caller]
    fn enter_path(&mut self, kind: impl Into<PathKind>, path: &str) {
        let kind = kind.into();
        assert_eq!(
            self.app.path_requests.path_kind(),
            Some(kind),
            "no prompt: {}",
            self.app.mode_status
        );
        let typed = self.app.path_requests.text().unwrap().chars().count();
        for _ in 0..typed {
            self.key(VK_BACKSPACE);
        }
        self.type_text(path);
        self.key(VK_ENTER);
        assert!(
            self.app.project_prompt().is_none(),
            "{kind:?} {path}: {:?}",
            self.app.path_requests.error()
        );
    }

    /// Ctrl+O, the project's relative path, Enter.
    #[track_caller]
    fn open_project(&mut self, path: &str) {
        self.press('O' as usize, true, false);
        self.enter_path(PathRequestKind::ProjectOpen, path);
        let opened = self.app.project_path().expect("a project is open");
        assert!(opened.ends_with(path), "{}", opened.display());
    }

    fn palette_colours(&self) -> String {
        format!("{:?}", self.app.framebuffer().palette())
    }

    /// Imports [`MESH`] through the Dcc file list.
    #[track_caller]
    fn import_mesh(&mut self) {
        self.tab(StudioId::Dcc);
        self.file_list(PathRequestKind::ImportObj);
        self.enter_path(PathRequestKind::ImportObj, MESH);
        assert_eq!(
            self.app.vis_scene_source,
            VisBufferSceneSource::ImportedMesh,
            "{}",
            self.app.mode_status
        );
    }

    #[track_caller]
    fn assert_picture_layer(&self) {
        let doc = self.app.workspace.interactive.image_doc.as_ref();
        let doc = doc.expect("layered image");
        let names: Vec<&str> = (0..doc.layer_count())
            .map(|i| doc.layer(i).unwrap().name.as_str())
            .collect();
        assert!(
            names.iter().any(|name| name.contains("red card")),
            "{names:?}"
        );
    }

    #[track_caller]
    fn assert_footage(&self) {
        let footage = self.app.media_footage();
        assert_eq!(footage.len(), 1, "{}", self.app.mode_status);
        assert_eq!(footage[0].problem, None);
    }

    #[track_caller]
    fn song_tracks(&self) -> Vec<String> {
        self.app.daw_workspace().expect("open song").track_names()
    }
}

/// First launch: change theme and a shortcut, import four files, save.
fn first_launch(folder_settings: &Path) {
    let mut window = Window::start();
    assert_eq!(
        window.app.active_theme().preset(),
        Some(StudioTheme::DarkForge)
    );
    let default_colours = window.palette_colours();

    // Ctrl+M does nothing until it is bound.
    let studio = window.app.active_studio;
    assert_ne!(studio, StudioId::Media);
    window.press('M' as usize, true, false);
    assert_eq!(window.app.active_studio, studio);
    assert!(!folder_settings.exists(), "nothing was changed yet");

    window.palette("set_theme", "daylight_cad");
    assert_eq!(
        window.app.active_theme().preset(),
        Some(StudioTheme::DaylightCad)
    );
    assert_ne!(window.palette_colours(), default_colours);
    window.palette("rebind_key", "Ctrl+M switch_media");
    let saved = fs::read_to_string(folder_settings).expect("settings written");
    assert!(saved.contains("theme=daylight_cad"), "{saved}");
    assert!(saved.contains("switch_media"), "{saved}");
    fs::write(SEEN_PALETTE, window.palette_colours()).unwrap();

    window.import_mesh();

    window.tab(StudioId::ImageTexture);
    window.button("IMPORT");
    window.enter_path(AuthoringPathKind::ImportPicture, PICTURE);
    assert!(
        window.app.mode_status.contains("64x32"),
        "{}",
        window.app.mode_status
    );
    window.assert_picture_layer();

    window.tab(StudioId::Media);
    let selected_track = |window: &Window| {
        let media = &window.app.workspace.interactive.media;
        media.clips[media.selected_clip_idx].track
    };
    for _ in 0..window.app.workspace.interactive.media.clips.len() {
        if selected_track(&window) == 1 {
            break;
        }
        window.click(MEDIA_CLIP_BTN);
    }
    assert_eq!(selected_track(&window), 1, "an audio clip");
    window.button("IMPORT");
    window.enter_path(AuthoringPathKind::ImportFootage, MUSIC);
    window.assert_footage();

    window.press('S' as usize, true, true);
    window.enter_path(PathRequestKind::ProjectSaveAs, PROJECT);
    assert!(Path::new(PROJECT).is_file(), "{}", window.app.mode_status);

    window.tab(StudioId::Audio);
    window.button("IMPORT WAV");
    window.enter_path(AuthoringPathKind::ImportDawWav, TAKE);
    assert_eq!(window.song_tracks(), ["vocal take"]);
    window.file_list(AuthoringPathKind::SaveDawSong);
    window.enter_path(AuthoringPathKind::SaveDawSong, SONG);
    assert!(Path::new(SONG).is_file(), "{}", window.app.mode_status);
}

/// Second launch: the settings are in force before anything is pressed, and what
/// the first launch saved opens again.
fn second_launch(folder_settings: &Path) {
    let mut window = Window::start();
    let saved = fs::read_to_string(folder_settings).unwrap();
    assert_eq!(
        window.app.active_theme().preset(),
        Some(StudioTheme::DaylightCad),
        "{saved}"
    );
    assert_eq!(
        window.palette_colours(),
        fs::read_to_string(SEEN_PALETTE).unwrap()
    );

    assert_ne!(window.app.active_studio, StudioId::Media);
    window.press('M' as usize, true, false);
    assert_eq!(window.app.active_studio, StudioId::Media, "Ctrl+M was kept");

    window.open_project(PROJECT);
    // Opening replaces the app; the settings must follow into the new one.
    assert_eq!(
        window.app.active_theme().preset(),
        Some(StudioTheme::DaylightCad)
    );
    window.assert_picture_layer();
    window.assert_footage();
    window.tab(StudioId::Dcc);
    window.press('M' as usize, true, false);
    assert_eq!(window.app.active_studio, StudioId::Media);

    window.tab(StudioId::Audio);
    window.button("OPEN");
    window.enter_path(AuthoringPathKind::OpenDawSong, SONG);
    assert_eq!(window.song_tracks(), ["vocal take"]);

    assert_eq!(
        fs::read_to_string(folder_settings).unwrap(),
        saved,
        "using the settings does not rewrite them"
    );
}

/// Imports only a mesh and saves the project.
fn mesh_save_launch() {
    let mut window = Window::start();
    window.import_mesh();
    window.press('S' as usize, true, true);
    window.enter_path(PathRequestKind::ProjectSaveAs, PROJECT);
    assert!(
        window.app.mode_status.starts_with("Saved project"),
        "{}",
        window.app.mode_status
    );
}

fn mesh_open_launch() {
    let mut window = Window::start();
    window.open_project(PROJECT);
    assert_eq!(
        window.app.vis_scene_source,
        VisBufferSceneSource::ImportedMesh,
        "the project was saved after importing {MESH}, but opened without it"
    );
}

/// Opens the project the compiled binary's script saved.
fn verb_project_launch() {
    let mut window = Window::start();
    window.open_project(VERB_PROJECT);
    window.assert_picture_layer();
}

/// Not a test on its own: the body of one launched process. See [`launch`].
#[test]
#[ignore = "run by the journeys in this file, in their own folder"]
fn window_launch() {
    let Some(which) = std::env::var_os(LAUNCH_ENV) else {
        return;
    };
    let settings = PathBuf::from(std::env::var_os("XDG_CONFIG_HOME").unwrap_or_default())
        .join("broadsword/studio.settings");
    match which.to_str() {
        Some("first") => first_launch(&settings),
        Some("second") => second_launch(&settings),
        Some("verb-project") => verb_project_launch(),
        Some("mesh-save") => mesh_save_launch(),
        Some("mesh-open") => mesh_open_launch(),
        _ => panic!("unknown launch {which:?}"),
    }
    println!("launch {} finished", which.display());
}

#[test]
fn imports_and_settings_survive_a_restart() {
    let folder = Folder::new();
    folder.write_inputs();
    launch(&folder, "first");
    assert!(folder.settings_file().is_file());
    assert!(folder.path(PROJECT).is_file());
    launch(&folder, "second");
}

/// Fails on this base: the project file has no section for an imported mesh, so
/// a saved and reopened project shows the terrain again, without any warning.
#[test]
fn an_imported_mesh_survives_a_restart() {
    let folder = Folder::new();
    folder.write_inputs();
    launch(&folder, "mesh-save");
    launch(&folder, "mesh-open");
}

/// Runs the compiled binary in `folder` and returns its standard output.
#[track_caller]
fn studio(folder: &Folder, settings: &Path, args: &[&str]) -> String {
    let output = started_in(STUDIO_BIN, folder)
        .env(SETTINGS_PATH_ENV, settings)
        .args(args)
        .output()
        .expect("start broadsword-studio");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(
        output.status.success(),
        "{args:?}: {stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    stdout
}

#[test]
fn script_verbs_import_by_relative_path_and_leave_settings_alone() {
    let folder = Folder::new();
    folder.write_inputs();
    // A script that reads this would report it; one that writes would change it.
    let settings = folder.path("my settings.txt");
    let untouched = "schema=1\ntheme=high_contrast\n";
    fs::write(&settings, untouched).unwrap();
    fs::write(
        folder.path("import files.bs"),
        format!(
            "image_import \"{PICTURE}\"\n\
             daw_open\n\
             daw_import \"{TAKE}\"\n\
             daw_export \"my work/verb stems\"\n\
             set_theme daylight_cad\n\
             project_save_as \"{VERB_PROJECT}\"\n"
        ),
    )
    .unwrap();

    let stdout = studio(&folder, &settings, &["--script", "import files.bs"]);
    assert!(stdout.contains("script_ok"), "{stdout}");
    assert!(folder.path(VERB_PROJECT).is_file(), "{stdout}");
    assert!(
        folder
            .path("my work/verb stems/stem-vocal_take.wav")
            .is_file(),
        "{stdout}"
    );
    assert_eq!(fs::read_to_string(&settings).unwrap(), untouched);
    assert!(!folder.settings_file().exists());

    launch(&folder, "verb-project");
}

fn has_display() -> bool {
    ["WAYLAND_DISPLAY", "DISPLAY"]
        .iter()
        .any(|key| std::env::var_os(key).is_some_and(|v: OsString| !v.is_empty()))
}

/// The real window reads the per-user file under a folder with a space in its
/// name. A damaged file is the one thing it reports on its error stream, so it
/// shows which file was read. Skips without a display, like `linux_studio_window`.
#[test]
fn the_window_reads_the_per_user_settings_file() {
    if cfg!(target_os = "linux") && !has_display() {
        println!("SKIP the_window_reads_the_per_user_settings_file: no display");
        return;
    }
    let folder = Folder::new();
    let settings = folder.settings_file();
    fs::create_dir(settings.parent().unwrap()).unwrap();
    fs::write(&settings, "not a settings file\n").unwrap();

    let mut child = started_in(STUDIO_BIN, &folder)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start the window");
    let stderr = BufReader::new(child.stderr.take().unwrap());
    let (send, lines) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        for line in stderr.lines().map_while(Result::ok) {
            if send.send(line).is_err() {
                break;
            }
        }
    });
    let deadline = Instant::now() + Duration::from_secs(120);
    let mut seen = Vec::new();
    let found = loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match lines.recv_timeout(left) {
            Ok(line) if line.contains("is damaged") => break Some(line),
            Ok(line) => seen.push(line),
            Err(_) => break None,
        }
    };
    let _ = child.kill();
    let _ = child.wait();
    drop(lines);
    reader.join().unwrap();

    let found = found.unwrap_or_else(|| panic!("no settings message: {seen:?}"));
    assert!(found.contains(settings.to_str().unwrap()), "{found}");
    assert_eq!(
        fs::read_to_string(&settings).unwrap(),
        "not a settings file\n"
    );
}
