//! W17-wire: the Wave 17 features reached the way a user or a script reaches
//! them: window events, panel buttons, the typed path prompt with its file
//! list, and script verbs.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use desktop_studio::background_actions::BackgroundAction;
use desktop_studio::file_browser::{FooterButton, row_rect};
use desktop_studio::modes_ui::{
    ModeUiAction, PATH_BROWSE_BTN, RUN_ON_DOCUMENT_BTN, SIM_SOLVE_BTN, UiRect, ViewportAction,
    ViewportMaterial, authoring_path_btn, document_buttons, document_path_requests,
    jobs_panel_buttons, path_request_btn,
};
use desktop_studio::path_requests::{AuthoringPathKind, PathKind, PathRequestKind};
use desktop_studio::studio_shell::StudioId;
use desktop_studio::win32_host::{HostEvent, HostKey, translate_key_down};
use desktop_studio::{DesktopStudioApp, VisBufferSceneSource};
use mediaio::exr::{
    ExrBounds, ExrChannel, ExrCompression, ExrImage, ExrLayer, ExrLayout, ExrSamples, encode_exr,
};
use window_input::latency::FakeClock;

const VK_BACK: usize = 0x08;
const VK_ENTER: usize = 0x0D;
const VK_ESCAPE: usize = 0x1B;
const VK_DOWN: usize = 0x28;
const VK_F9: usize = 0x78;

const TIMEOUT: Duration = Duration::from_secs(180);
const TETRA: &str = "v 0 0 0\nv 1 0 0\nv 0 1 0\nv 0 0 1\nf 1 3 2\nf 1 2 4\nf 1 4 3\nf 2 3 4\n";

/// Temporary folder, removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "forge_w17_wire_{label}_{}_{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create scratch dir");
        Self(dir)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn file(&self, name: &str, content: impl AsRef<[u8]>) -> PathBuf {
        let path = self.path(name);
        fs::write(&path, content).expect("write file");
        path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// The app behind the same key translation and event entry the window uses.
struct Host {
    app: DesktopStudioApp,
    clock: FakeClock,
}

impl Host {
    fn over(app: DesktopStudioApp) -> Self {
        Self {
            app,
            clock: FakeClock::new(1_000),
        }
    }

    fn new() -> Self {
        Self::over(DesktopStudioApp::new_cpu_preview())
    }

    /// Opens on `studio` with the project saved in `dir`.
    fn with_project(studio: StudioId, dir: &Scratch) -> Self {
        let mut host = Self::new();
        host.app
            .save_project_as(&dir.path("demo.bssession"))
            .expect("save project");
        host.app.select_studio(studio);
        host
    }

    fn send(&mut self, ev: HostEvent) {
        assert!(
            self.app.handle_window_event(ev, &self.clock).0,
            "{ev:?} closed the window"
        );
    }

    fn press(&mut self, key: HostKey) {
        let captured = self.app.project_prompt().is_some()
            || self.app.command_palette.is_open()
            || self.app.jobs_panel.is_open();
        if let Some(ev) = translate_key_down(HostKey { captured, ..key }) {
            self.send(ev);
        }
    }

    fn key(&mut self, vk: usize) {
        self.press(HostKey {
            vk,
            ..HostKey::default()
        });
    }

    fn ctrl(&mut self, letter: char, shift: bool) {
        self.press(HostKey {
            vk: letter as usize,
            ctrl: true,
            shift,
            ..HostKey::default()
        });
    }

    fn type_text(&mut self, text: &str) {
        for ch in text.chars() {
            self.send(HostEvent::TextChar(ch));
        }
    }

    fn click(&mut self, rect: UiRect) {
        self.send(HostEvent::ViewportPointerDown {
            x: rect.x + rect.w / 2,
            y: rect.y + rect.h / 2,
            right_button: false,
            shift: false,
        });
        self.send(HostEvent::ViewportPointerUp);
    }

    fn status(&self, want: &str) {
        let status = &self.app.mode_status;
        assert!(status.contains(want), "want {want:?}, got {status:?}");
    }

    fn render(&mut self) -> u64 {
        self.app.step_and_render().expect("render")
    }

    /// Renders and returns the pixels of `rect`. The studio around an overlay
    /// moves from frame to frame, so whole frames never compare equal.
    fn render_part(&mut self, rect: UiRect) -> Vec<u32> {
        self.render();
        let fb = self.app.framebuffer();
        (rect.y..rect.y + rect.h)
            .flat_map(|y| {
                let start = y as usize * fb.width() + rect.x as usize;
                fb.pixels()[start..start + rect.w as usize].to_vec()
            })
            .collect()
    }

    /// Clicks a button of the F9 panel, opening the panel first if needed.
    fn panel_button(&mut self, label: &str) {
        if !self.app.jobs_panel.is_open() {
            self.key(VK_F9);
        }
        let studio = self.app.active_studio;
        let rect = jobs_panel_buttons(studio)
            .find(|button| button.label == label)
            .unwrap_or_else(|| panic!("no {label} button in {studio:?}"))
            .rect;
        self.click(rect);
    }

    /// Opens the prompt for `kind` from the F9 file list.
    fn file_list(&mut self, kind: impl Into<PathKind>) {
        let studio = self.app.active_studio;
        let rect = match kind.into() {
            PathKind::Studio(kind) => document_path_requests(studio)
                .iter()
                .position(|listed| *listed == kind)
                .map(path_request_btn),
            PathKind::Authoring(kind) => authoring_path_btn(studio, kind),
        };
        self.key(VK_F9);
        self.click(rect.expect("the studio lists this file"));
        assert!(self.app.path_requests.is_active());
    }

    /// Replaces the path the prompt suggests.
    fn type_path(&mut self, path: &Path) {
        let suggested = self.app.path_requests.text().expect("path prompt");
        for _ in 0..suggested.chars().count() {
            self.key(VK_BACK);
        }
        self.type_text(path.to_str().expect("utf-8 path"));
    }

    fn enter_path(&mut self, path: &Path) {
        self.type_path(path);
        self.key(VK_ENTER);
    }

    fn prompt_text(&self) -> String {
        self.app.path_requests.text().expect("prompt open").into()
    }

    /// Draws frames until `done`.
    fn wait(&mut self, what: &str, done: impl Fn(&DesktopStudioApp) -> bool) {
        let deadline = Instant::now() + TIMEOUT;
        while !done(&self.app) {
            assert!(
                Instant::now() < deadline,
                "{what} did not finish: {}",
                self.app.mode_status
            );
            self.render();
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// The reply of a one-line script.
    fn script(&mut self, line: &str) -> String {
        let out = self
            .app
            .run_script_text(line)
            .unwrap_or_else(|e| panic!("{line}: {e}"));
        out.queries
            .last()
            .map(|(_, v)| v.clone())
            .unwrap_or_default()
    }

    fn script_error(&mut self, line: &str) -> String {
        match self.app.run_script_text(line) {
            Ok(_) => panic!("{line} should fail"),
            Err(error) => error,
        }
    }

    fn browser_labels(&self) -> Vec<&str> {
        let browser = self.app.file_browser().expect("file list open");
        browser.rows().iter().map(|r| r.label.as_str()).collect()
    }
}

fn l_bracket() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../domains/sim/fem/tests/fixtures/l_bracket.msh")
}

/// A small panorama with a bright top half.
fn sky_exr() -> Vec<u8> {
    let (width, height) = (16_u32, 8_u32);
    let channel = |name: &str, scale: f32| ExrChannel {
        name: name.into(),
        samples: ExrSamples::F32Bits(
            (0..width * height)
                .map(|i| (if i / width < height / 2 { 4.0 } else { 0.2 } * scale).to_bits())
                .collect(),
        ),
    };
    let image = ExrImage {
        display_window: ExrBounds {
            min_x: 0,
            min_y: 0,
            width,
            height,
        },
        layers: vec![ExrLayer {
            name: None,
            data_position: (0, 0),
            width,
            height,
            compression: ExrCompression::None,
            layout: ExrLayout::Scanlines,
            channels: vec![channel("R", 1.0), channel("G", 0.8), channel("B", 0.5)],
        }],
    };
    encode_exr(&image).expect("encode EXR")
}

#[test]
fn browse_button_fills_the_prompt_and_the_import_runs() {
    let dir = Scratch::new("browse");
    dir.file("tetra.obj", TETRA);
    fs::create_dir(dir.path("meshes")).unwrap();
    let mut host = Host::with_project(StudioId::Dcc, &dir);

    host.file_list(PathRequestKind::ImportObj);
    // Inside the prompt's panel, which hides the moving studio behind it.
    let panel = UiRect::new(320, 240, 640, 210);
    let plain = host.render_part(panel);
    assert_eq!(host.render_part(panel), plain, "the prompt stands still");
    let suggested = host.prompt_text();
    host.click(PATH_BROWSE_BTN);
    assert_ne!(host.render_part(panel), plain, "the file list is drawn");
    assert_eq!(
        host.app.file_browser().unwrap().folder(),
        Some(dir.0.as_path())
    );
    assert!(host.browser_labels().contains(&"tetra.obj"));

    // Escape goes back one level at a time.
    host.key(VK_ESCAPE);
    assert!(host.app.file_browser().is_none());
    assert_eq!(host.prompt_text(), suggested);
    assert_eq!(host.render_part(panel), plain, "the prompt looks as before");

    // Down opens it too. A click on the file fills the prompt.
    host.key(VK_DOWN);
    let row = host
        .browser_labels()
        .iter()
        .position(|label| *label == "tetra.obj")
        .unwrap();
    host.click(row_rect(row));
    assert!(host.app.file_browser().is_none());
    assert!(host.prompt_text().ends_with("tetra.obj"));
    assert_ne!(
        host.app.vis_scene_source,
        VisBufferSceneSource::ImportedMesh,
        "picking a file does not import it yet"
    );
    host.key(VK_ENTER);
    assert!(host.app.project_prompt().is_none());
    assert_eq!(
        host.app.vis_scene_source,
        VisBufferSceneSource::ImportedMesh
    );
    host.status("obj tetra.obj");
}

#[test]
fn file_list_takes_every_key_until_it_closes() {
    let dir = Scratch::new("modal");
    dir.file("tango.obj", TETRA);
    dir.file("other.obj", TETRA);
    let mut host = Host::with_project(StudioId::Dcc, &dir);
    let paused = host.app.paused;
    let mode = host.app.viewport_inspector.quality_mode;

    host.file_list(PathRequestKind::ImportObj);
    let suggested = host.prompt_text();
    host.key(VK_DOWN);

    // Letters filter the list. They reach neither the prompt nor the studio.
    host.type_text("tan");
    assert_eq!(host.app.file_browser().unwrap().filter(), "tan");
    assert!(!host.browser_labels().contains(&"other.obj"));
    assert_eq!(host.prompt_text(), suggested);

    // Shortcuts of the other overlays and of the studio do nothing.
    host.ctrl('P', true);
    host.key(VK_F9);
    host.ctrl('O', false);
    host.ctrl('S', false);
    assert!(!host.app.command_palette.is_open());
    assert!(!host.app.jobs_panel.is_open());
    assert!(host.app.file_browser().is_some());
    assert_eq!(
        host.app.path_requests.kind(),
        Some(PathRequestKind::ImportObj)
    );
    // Clicks on what the list covers do nothing either.
    host.click(PATH_BROWSE_BTN);
    host.click(RUN_ON_DOCUMENT_BTN);
    assert_eq!(host.app.paused, paused);
    assert_eq!(host.app.viewport_inspector.quality_mode, mode);

    // A cancelled prompt takes its list along.
    if host.app.file_browser().is_some() {
        host.click(FooterButton::Cancel.rect());
    }
    host.key(VK_ESCAPE);
    assert!(host.app.project_prompt().is_none());
    host.file_list(PathRequestKind::ImportObj);
    assert!(host.app.file_browser().is_none());
    host.key(VK_ESCAPE);

    // The palette keeps Down and its letters for itself.
    host.ctrl('P', true);
    host.key(VK_DOWN);
    host.type_text("t");
    assert_eq!(host.app.command_palette.query(), "t");
    assert!(host.app.file_browser().is_none());
    assert_eq!(host.app.viewport_inspector.quality_mode, mode);
}

#[test]
fn authoring_prompts_browse_too_and_overwrites_still_need_confirmation() {
    let dir = Scratch::new("authoring");
    let old = dir.file("old.model", "KEEP ME");
    let mut host = Host::with_project(StudioId::Dcc, &dir);
    host.script("model_new");
    host.file_list(AuthoringPathKind::SaveModel);
    host.key(VK_DOWN);
    assert_eq!(host.browser_labels()[0], "[use this folder]");
    host.type_text("old");
    host.key(VK_ENTER);
    assert_eq!(host.prompt_text(), old.display().to_string());
    host.key(VK_ENTER);
    assert!(host.app.path_requests.is_confirming_overwrite());

    // The confirmation shows no BROWSE button, and Down is not one.
    host.click(PATH_BROWSE_BTN);
    host.key(VK_DOWN);
    assert!(host.app.file_browser().is_none());
    assert!(host.app.path_requests.is_confirming_overwrite());
    assert_eq!(fs::read(&old).unwrap(), b"KEEP ME");
    host.key(VK_ESCAPE);
    assert_eq!(fs::read(&old).unwrap(), b"KEEP ME");
}

#[test]
fn typed_project_extension_is_kept() {
    let dir = Scratch::new("extension");
    let mut host = Host::new();
    host.ctrl('S', true);
    host.enter_path(&dir.path("scene.bs"));
    assert_eq!(host.app.project_path(), Some(dir.path("scene.bs")));
    assert!(dir.path("scene.bs").is_file());
    assert!(!dir.path("scene.bs.bssession").exists());
}

#[test]
fn background_button_moves_imports_packages_and_solves_off_the_window() {
    let dir = Scratch::new("background");
    let tetra = dir.file("tetra.obj", TETRA);
    let mut host = Host::with_project(StudioId::Dcc, &dir);
    assert!(!host.app.background_ui_actions());
    host.panel_button("BACKGROUND ON");
    host.status("Background jobs on");
    assert!(host.app.background_ui_actions());
    host.key(VK_F9);

    // The prompt closes at once. A later frame shows the mesh.
    let before = host.app.vis_scene_source;
    host.file_list(PathRequestKind::ImportObj);
    host.enter_path(&tetra);
    assert!(host.app.project_prompt().is_none());
    assert!(host.app.mesh_import_job().is_some());
    assert_eq!(host.app.vis_scene_source, before);
    host.wait("mesh import", |app| app.mesh_import_job().is_none());
    assert_eq!(
        host.app.vis_scene_source,
        VisBufferSceneSource::ImportedMesh
    );
    host.status("obj tetra.obj");

    // A package started from the prompt can be cancelled and leaves nothing.
    let package = dir.path("game");
    host.file_list(AuthoringPathKind::ExportGamePackage);
    host.enter_path(&package);
    let running = |app: &DesktopStudioApp| app.background_action_job(BackgroundAction::PackageGame);
    assert!(running(&host.app).is_some(), "{}", host.app.mode_status);
    host.script("background_cancel package");
    host.wait("package", |app| running(app).is_none());
    host.status("Cancelled Game package");
    assert!(!package.exists());
    assert!(
        host.script_error("background_cancel package")
            .contains("no game package is running")
    );

    // SOLVE on the Sim panel.
    host.app.select_studio(StudioId::SimAnalysis);
    let solved = host.app.workspace.interactive.sim.solve_count;
    host.click(SIM_SOLVE_BTN);
    assert_eq!(host.app.workspace.interactive.sim.solve_count, solved);
    host.wait("solve", |app| {
        app.background_action_job(BackgroundAction::SolveFem)
            .is_none()
    });
    assert_eq!(host.app.workspace.interactive.sim.solve_count, solved + 1);

    // Off again, the same prompt waits for the mesh.
    host.panel_button("BACKGROUND OFF");
    host.key(VK_F9);
    host.app.select_studio(StudioId::Dcc);
    host.file_list(PathRequestKind::ImportObj);
    host.enter_path(&tetra);
    assert!(host.app.mesh_import_job().is_none());
    host.status("obj tetra.obj");
}

#[test]
fn background_mp4_from_the_prompt_keeps_the_old_file_until_it_is_done() {
    let dir = Scratch::new("mp4");
    let movie = dir.file("reel.mp4", "OLD");
    let mut host = Host::with_project(StudioId::Media, &dir);
    assert_eq!(host.script("background_jobs on"), host.app.mode_status);
    host.file_list(AuthoringPathKind::ExportMediaMp4);
    host.enter_path(&movie);
    assert!(host.app.path_requests.is_confirming_overwrite());
    assert_eq!(
        host.app.background_action_job(BackgroundAction::ExportMp4),
        None,
        "nothing starts before the overwrite is confirmed"
    );
    host.key(VK_ENTER);
    assert!(host.app.project_prompt().is_none());
    let running = |app: &DesktopStudioApp| app.background_action_job(BackgroundAction::ExportMp4);
    assert!(running(&host.app).is_some(), "{}", host.app.mode_status);
    host.script("background_cancel mp4");
    host.wait("MP4 export", |app| running(app).is_none());
    assert_eq!(fs::read(&movie).unwrap(), b"OLD");
    assert!(
        host.script_error("background_jobs maybe")
            .contains("expected on|off")
    );
}

#[test]
fn sim_runs_its_open_case_from_the_panel_and_a_script() {
    let dir = Scratch::new("sim");
    let mut host = Host::with_project(StudioId::SimAnalysis, &dir);
    host.key(VK_F9);
    host.click(RUN_ON_DOCUMENT_BTN);
    host.status("Started live run sim/sim");
    host.wait("sim run", |app| !app.artifact_index().unwrap().is_empty());
    assert!(dir.path("demo_artifacts/live/sim/sim").is_dir());

    let reply = host.script("sim_live_case checked check_mesh");
    assert!(
        reply.contains("dir=demo_artifacts/live/sim/checked"),
        "{reply}"
    );
    let usage = host.script_error("sim_live_case checked check_mesh again");
    assert!(usage.contains("usage: sim_live_case"), "{usage}");
}

#[test]
fn geo_live_terrain_runs_without_naming_a_dem() {
    let dir = Scratch::new("geo");
    let mut host = Host::with_project(StudioId::Geo, &dir);
    let reply = host.script("geo_live_terrain hills");
    assert!(
        reply.contains("dir=demo_artifacts/live/geo/hills"),
        "{reply}"
    );
    assert!(!host.app.artifact_index().unwrap().is_empty());
}

#[test]
fn msh_study_goes_from_the_sim_panel_through_the_palette_to_artifacts() {
    let dir = Scratch::new("msh");
    // A name that needs quoting and is no valid run name.
    let mesh = dir.path("l bracket's.msh");
    fs::copy(l_bracket(), &mesh).unwrap();
    let bad = dir.file("bad.msh", "not a mesh");
    let mut host = Host::with_project(StudioId::SimAnalysis, &dir);

    let button = document_buttons(StudioId::SimAnalysis)
        .iter()
        .find(|button| button.label == "MSH")
        .expect("MSH button");
    host.click(button.rect);
    host.enter_path(&bad);
    assert!(
        host.app.path_requests.error().is_some(),
        "the path can be fixed"
    );
    assert!(!host.app.command_palette.is_open());

    host.enter_path(&mesh);
    assert!(host.app.project_prompt().is_none());
    let (verb, args) = host.app.command_palette.argument_entry().expect("palette");
    assert_eq!(verb, "sim_live_msh");
    assert!(args.starts_with("l_bracket_s \""), "{args}");
    assert!(args.contains("unit=mm"), "{args}");

    // The fixture is in metres. Editing the line changes the study.
    host.ctrl('U', false);
    host.type_text(&format!(
        "bracket \"{}\" steel unit=m fix=x_min x_max=0:-250:0",
        mesh.display()
    ));
    host.key(VK_ENTER);
    assert!(
        !host.app.command_palette.is_open(),
        "{}",
        host.app.mode_status
    );
    host.status("Started live run msh/bracket");
    host.wait("mesh study", |app| {
        !app.artifact_index().unwrap().is_empty()
    });
    let files: Vec<_> = fs::read_dir(dir.path("demo_artifacts/live/msh/bracket"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(files.len(), 2, "{files:?}");

    let quoted = format!("\"{}\"", mesh.display());
    let reply = host.script(&format!(
        "sim_live_msh again {quoted} steel unit=m fix=x_min x_max=0:-250:0"
    ));
    assert!(reply.contains("max_displacement_mm="), "{reply}");
    for (args, want) in [
        ("steel fix=x_min x_max=0:-250:0", "no length unit"),
        ("steel unit=m x_max=0:-250:0", "support"),
        ("steel unit=m fix=x_min", "load"),
        ("steel unit=m fix=left x_max=0:-250:0", "bad side"),
        ("steel unit=m fix=x_min x_max=0:-250", "fx:fy:fz"),
        ("wood unit=m fix=x_min x_max=0:-250:0", "bad material"),
    ] {
        let error = host.script_error(&format!("sim_live_msh again {quoted} {args}"));
        assert!(error.contains(want), "{args}: {error}");
    }
    let error = host.script_error("sim_live_msh x nowhere.msh steel unit=m fix=x_min x_max=0:1:0");
    assert!(error.contains("No MSH file"), "{error}");
}

#[test]
fn song_history_is_reached_by_keys_buttons_and_verbs() {
    let mut host = Host::new();
    host.app.select_studio(StudioId::Audio);
    host.script("daw_open");
    host.script("daw_add_take");
    let undos = |host: &Host| host.app.daw_workspace().unwrap().undo_len();
    let edited = undos(&host);
    assert!(edited > 0);

    host.ctrl('Z', false);
    assert_eq!(undos(&host), edited - 1);
    host.ctrl('Y', false);
    assert_eq!(undos(&host), edited);

    // F9 opens over the DAW workspace, and its buttons edit the song.
    host.panel_button("UNDO");
    assert_eq!(undos(&host), edited - 1, "{}", host.app.mode_status);
    host.status("DAW undo");
    // Ctrl+Z belongs to the open panel now, not to the song behind it.
    host.ctrl('Y', false);
    assert_eq!(undos(&host), edited - 1);
    host.panel_button("REDO");
    assert_eq!(undos(&host), edited);
    host.key(VK_F9);

    host.script("daw_undo");
    assert_eq!(undos(&host), edited - 1);
    host.script("daw_redo");
    assert_eq!(undos(&host), edited);
}

#[test]
fn viewport_verbs_and_buttons_report_what_they_cannot_do() {
    let dir = Scratch::new("viewport");
    let obj = dir.file("tetra.obj", TETRA);
    let bad = dir.file("bad.exr", "not an exr");
    let mut host = Host::with_project(StudioId::Dcc, &dir);
    let untouched = "path_traced=false;scene=none;environment=default;material=default";
    assert_eq!(host.script("query viewport"), untouched);

    host.panel_button("IMAGE MAT");
    host.status("Viewport failed: Import a mesh");
    host.panel_button("DEFAULT LIGHT");
    host.status("No EXR light is loaded");
    host.panel_button("EXR LIGHT");
    assert!(!host.app.jobs_panel.is_open());
    host.enter_path(&bad);
    assert!(host.app.path_requests.error().is_some());
    host.key(VK_ESCAPE);

    host.script(&format!("viewport_mesh '{}'", obj.display()));
    assert_eq!(
        host.app.vis_scene_source,
        VisBufferSceneSource::ImportedMesh
    );
    // This session has no GPU viewport, so a mesh cannot be path traced.
    host.key('T' as usize);
    host.status("Path tracing failed: ");
    host.panel_button("PATH TRACE");
    host.status("Viewport failed: ");
    assert!(
        host.script_error("viewport_path_trace on")
            .contains("GPU viewport")
    );
    assert_eq!(host.script("query viewport"), untouched);

    for (line, want) in [
        ("viewport_path_trace perhaps", "expected on|off"),
        ("viewport_material gold", "expected image|lookdev|default"),
        ("viewport_mesh picture.png", "not an .obj or .glb file"),
        ("viewport_mesh missing.obj", "missing.obj"),
        ("viewport_env missing.exr", "missing.exr"),
        ("viewport_env", "usage: viewport_env"),
    ] {
        let error = host.script_error(line);
        assert!(error.contains(want), "{line}: {error}");
    }
}

#[test]
fn model_is_path_traced_with_a_captured_sky_and_project_materials() {
    let dir = Scratch::new("gpu");
    let sky = dir.file("sky.exr", sky_exr());
    let mut app = DesktopStudioApp::new();
    app.paused = true;
    app.hero_anim_playing = false;
    let mut host = Host::over(app);
    host.app.select_studio(StudioId::Dcc);
    host.script("model_new");

    // T works over the model preview.
    host.key('T' as usize);
    assert!(
        host.script("query viewport")
            .starts_with("path_traced=true;scene=Model;"),
        "{}",
        host.app.mode_status
    );
    host.render();

    host.panel_button("EXR LIGHT");
    host.enter_path(&sky);
    assert!(
        host.app.project_prompt().is_none(),
        "{}",
        host.app.mode_status
    );
    host.status("EXR light 16x8");
    assert!(
        host.script("query viewport")
            .contains("environment=sky.exr")
    );
    host.render();

    host.panel_button("LOOKDEV MAT");
    host.status("Viewport material: lookdev");
    assert!(host.script("query viewport").ends_with("material=project"));
    host.render();
    host.app
        .execute_mode_ui_action(ModeUiAction::Viewport(ViewportAction::Material(
            ViewportMaterial::Default,
        )))
        .unwrap();
    assert!(host.script("query viewport").ends_with("material=default"));
    host.script("viewport_env_clear");
    host.key(VK_F9);
    host.key('T' as usize);
    assert_eq!(
        host.script("query viewport"),
        "path_traced=false;scene=Model;environment=default;material=default"
    );
    host.render();
}

#[test]
fn help_describes_the_new_verbs() {
    let mut host = Host::new();
    assert!(host.script("help").contains("viewport (5)"));
    let area = host.script("help viewport");
    for verb in ["viewport_mesh", "viewport_env", "viewport_material"] {
        assert!(area.contains(verb), "{area}");
    }
    assert!(host.script("help sim_live_msh").contains("<mesh.msh>"));
    assert!(host.script("help geo_live_terrain").contains("[dem.tif]"));
    assert!(host.script("help daw").contains("daw_undo, daw_redo"));
}
