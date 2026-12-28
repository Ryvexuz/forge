//! Only a command accepted by the palette can opt in to background packaging.
//! Exercise the window entry points, headless scripts and real MCP transport.
use crate::{client, workspace_bin};

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::mpsc::{Sender, channel},
    thread,
    time::{Duration, Instant},
};

use agent_api::{JsonValue, mcp::json_obj, parse_json};
use client::{AgentSessionClient, Scratch, s};
use desktop_studio::{
    DesktopStudioApp as App, VisBufferSceneSource,
    agent_studio_tools::{TOOL_OPEN_PROJECT, TOOL_SAVE_PROJECT},
    background_actions::BackgroundAction,
    modes_ui::{JOBS_CANCEL_BTN, RUN_ON_DOCUMENT_BTN, UiRect, jobs_panel_buttons},
    session::StudioSessionData,
    studio_shell::StudioId,
    verify_portable_game_package,
    win32_host::{HostEvent, HostKey, translate_key_down},
};
use foundation::sha256::sha256_reader;
use window_input::latency::FakeClock;

const TIMEOUT: Duration = Duration::from_secs(180);
const OBJ: &str = "v 0 0 0\nv 2 0 0\nv 0 3 0\nv 0 0 4\nf 1 3 2\nf 1 2 4\nf 1 4 3\nf 2 3 4\n";
const F9: usize = 0x78;

fn quoted(path: &Path) -> String {
    format!(r#""{}""#, path.display())
}

fn package_job(app: &App) -> Option<u64> {
    app.background_action_job(BackgroundAction::PackageGame)
}

/// Include the player, launcher and both manifests, without buffering them all.
fn verified_files(dir: &Path) -> BTreeMap<PathBuf, (u64, String)> {
    verify_portable_game_package(dir).unwrap();
    let mut files = BTreeMap::new();
    let mut stack = vec![dir.to_owned()];
    while let Some(folder) = stack.pop() {
        for entry in fs::read_dir(folder).unwrap().map(Result::unwrap) {
            let path = entry.path();
            if entry.file_type().unwrap().is_dir() {
                stack.push(path);
            } else {
                let digest = sha256_reader(&mut fs::File::open(&path).unwrap()).unwrap();
                files.insert(path.strip_prefix(dir).unwrap().to_owned(), digest);
            }
        }
    }
    files
}

fn assert_packaged_obj(dir: &Path, name: &str) {
    verify_portable_game_package(dir).unwrap();
    let text = fs::read_to_string(dir.join("export_manifest.json")).unwrap();
    let manifest = parse_json(&text).unwrap();
    let scene = manifest.get("scene").unwrap();
    assert_eq!(
        scene.get("imported_mesh").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        scene
            .get("cli_inputs")
            .unwrap()
            .get("obj")
            .and_then(JsonValue::as_str),
        Some(name)
    );
}

fn saved_mesh(path: &Path) -> String {
    let text = fs::read_to_string(path).unwrap();
    StudioSessionData::from_text(&text)
        .unwrap()
        .studio_doc("imported_mesh")
        .unwrap_or_else(|| panic!("missing mesh in {}", path.display()))
        .to_owned()
}

struct Host {
    app: App,
    clock: FakeClock,
}

impl Host {
    fn new() -> Self {
        // Another test must not replace it while it is packaged.
        workspace_bin::build("game-runtime", "broadsword-game");
        let mut app = App::new_cpu_preview();
        app.select_studio(StudioId::Dcc);
        Self {
            app,
            clock: FakeClock::new(1_000),
        }
    }

    fn send(&mut self, event: HostEvent) {
        assert!(self.app.handle_window_event(event, &self.clock).0);
    }

    fn press(&mut self, vk: usize, ctrl_shift: bool) {
        let key = HostKey {
            vk,
            ctrl: ctrl_shift,
            shift: ctrl_shift,
            captured: self.app.command_palette.is_open() || self.app.jobs_panel.is_open(),
            ..HostKey::default()
        };
        self.send(translate_key_down(key).unwrap());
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

    fn background(&mut self, on: bool) {
        self.press(F9, false);
        assert!(self.app.jobs_panel.is_open());
        let label = if on {
            "BACKGROUND ON"
        } else {
            "BACKGROUND OFF"
        };
        let button = jobs_panel_buttons(self.app.active_studio)
            .find(|b| b.label == label)
            .unwrap();
        self.click(button.rect);
        assert_eq!(self.app.background_ui_actions(), on);
        self.press(F9, false);
        assert!(!self.app.jobs_panel.is_open());
    }

    fn enter(&mut self, verb: &str, args: &str) {
        self.press('P' as usize, true);
        assert!(self.app.command_palette.is_open());
        for c in verb.chars() {
            self.send(HostEvent::TextChar(c));
        }
        self.press(0x09, false);
        assert_eq!(self.app.command_palette.argument_entry(), Some((verb, "")));
        for c in args.chars() {
            self.send(HostEvent::TextChar(c));
        }
        self.press(0x0D, false);
    }

    fn palette(&mut self, verb: &str, args: &str) {
        self.enter(verb, args);
        assert!(
            !self.app.command_palette.is_open(),
            "{}",
            self.app.mode_status
        );
    }

    fn hold_worker(&mut self) -> Sender<()> {
        let (release, wait) = channel();
        self.app.bg_pool.set_max_concurrent(1);
        self.app
            .bg_pool
            .spawn_job("hold worker", move |_| {
                wait.recv_timeout(TIMEOUT).map_err(|e| e.to_string())?;
                Ok("released".into())
            })
            .unwrap();
        release
    }

    fn ready(&self, job: u64) {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let info = self.app.bg_pool.job_info(job).unwrap();
            if info.completed {
                assert!(info.succeeded, "{info:?}");
                return;
            }
            assert!(Instant::now() < deadline, "{info:?}");
            thread::sleep(Duration::from_millis(2));
        }
    }

    fn render_until(&mut self, done: impl Fn(&App) -> bool) {
        let deadline = Instant::now() + TIMEOUT;
        while !done(&self.app) {
            assert!(Instant::now() < deadline, "{}", self.app.mode_status);
            self.app.step_and_render().unwrap();
            thread::sleep(Duration::from_millis(2));
        }
    }
}

#[test]
fn enabled_palette_queues_a_snapshot_and_matches_the_blocking_package_byte_for_byte() {
    let dir = Scratch::new("palette-snapshot");
    let reference = dir.cwd.join("reference package");
    let target = dir.cwd.join("my game #2");
    let mut host = Host::new();
    assert!(!host.app.background_ui_actions());
    host.background(true);
    host.app
        .run_script_text(&format!("package_game {}", quoted(&reference)))
        .unwrap();
    assert_eq!(package_job(&host.app), None);
    let expected = verified_files(&reference);

    let gate = host.hold_worker();
    host.palette(
        "package_game",
        &format!("{} # keep the space", quoted(&target)),
    );
    let job = package_job(&host.app).expect("palette must queue");
    assert_eq!(host.app.bg_pool.queued_count(), 1);
    assert!(!target.exists());
    let original = host.app.active_biome;
    host.palette("set_biome", "volcanic");
    let edited = host.app.active_biome;
    assert_ne!(edited, original);
    gate.send(()).unwrap();
    host.ready(job);
    assert!(!target.exists(), "worker published before a frame");
    host.render_until(|app| package_job(app).is_none());
    assert_eq!(host.app.active_biome, edited);
    assert_eq!(verified_files(&target), expected);
}

#[test]
fn f9_off_waits_and_on_allows_late_cancellation_and_a_clean_retry() {
    let dir = Scratch::new("palette-retry");
    let target = dir.cwd.join("update me");
    let mut host = Host::new();
    host.background(true);
    host.background(false);
    host.palette("package_game", &quoted(&target));
    assert_eq!(package_job(&host.app), None);
    let old = verified_files(&target);
    host.palette("set_biome", "forest");
    host.background(true);
    host.palette("package_game", &quoted(&target));
    let job = package_job(&host.app).expect("enabled palette");
    host.ready(job);

    host.press(F9, false);
    assert!(host.app.jobs_panel.select_job(job));
    assert!(host.app.jobs_panel.job(job).unwrap().is_cancellable());
    host.click(JOBS_CANCEL_BTN);
    assert_eq!(host.app.mode_status, format!("cancelled job #{job}"));
    host.press(F9, false);
    host.render_until(|app| package_job(app).is_none());
    assert_eq!(
        verified_files(&target),
        old,
        "cancel changed the old package"
    );
    host.palette("package_game", &quoted(&target));
    let retry = package_job(&host.app).unwrap();
    assert_ne!(job, retry);
    host.ready(retry);
    host.render_until(|app| package_job(app).is_none());
    assert_ne!(verified_files(&target), old);
    assert_eq!(fs::read_dir(&dir.cwd).unwrap().count(), 1);
}

#[test]
fn palette_errors_use_the_script_parser_and_reject_unverified_destinations() {
    let dir = Scratch::new("palette-errors");
    let mut host = Host::new();
    host.background(true);
    let blocked = dir.cwd.join("my work");
    fs::create_dir(&blocked).unwrap();
    let file = blocked.join("export_manifest.json");
    fs::write(&file, b"mine").unwrap();
    for args in [
        "a b".to_owned(),
        "\"unterminated".to_owned(),
        quoted(&blocked),
    ] {
        let error = host
            .app
            .run_script_text(&format!("package_game {args}"))
            .unwrap_err();
        let message = error.strip_prefix("script line 1: ").unwrap_or(&error);
        host.enter("package_game", &args);
        assert!(host.app.command_palette.is_open());
        assert!(
            host.app.mode_status.contains(message),
            "{}",
            host.app.mode_status
        );
        assert_eq!(package_job(&host.app), None);
        host.press(0x1B, false);
    }
    assert_eq!(fs::read(file).unwrap(), b"mine");
    assert_eq!(fs::read_dir(&blocked).unwrap().count(), 1);
}

#[test]
fn a_bound_command_is_not_a_palette_invocation_and_document_runs_still_queue() {
    let dir = Scratch::new("palette-origin");
    let target = dir.cwd.join("shortcut export");
    let mut host = Host::new();
    host.background(true);
    host.app
        .workspace
        .keymap
        .bind_overwrite("Ctrl+Shift+U", &format!("package_game {}", quoted(&target)))
        .unwrap();
    host.press('U' as usize, true);
    assert_eq!(package_job(&host.app), None);
    verify_portable_game_package(&target).unwrap();

    host.background(false);
    host.app
        .save_project_as(&dir.cwd.join("scene.bssession"))
        .unwrap();
    host.app.select_studio(StudioId::SimAnalysis);
    let gate = host.hold_worker();
    host.press(F9, false);
    host.click(RUN_ON_DOCUMENT_BTN);
    assert!(
        host.app.mode_status.starts_with("Started live run "),
        "{}",
        host.app.mode_status
    );
    assert_eq!(host.app.bg_pool.queued_count(), 1);
    assert!(host.app.artifact_index().unwrap().is_empty());
    gate.send(()).unwrap();
    host.render_until(|app| !app.artifact_index().unwrap().is_empty());
    assert_eq!(host.app.check_project_artifacts().unwrap().intact, 3);
}

#[test]
fn viewport_palette_keeps_its_opt_in_but_script_imports_install_before_save() {
    let dir = Scratch::new("palette-mesh");
    let obj = dir.cwd.join("my tetra.obj");
    fs::write(&obj, OBJ).unwrap();
    let glb = dir.cwd.join("my hero.glb");
    App::new_cpu_preview().export_dcc_hero_glb(&glb).unwrap();
    let mut host = Host::new();
    host.background(true);
    let gate = host.hold_worker();
    host.palette("viewport_mesh", &quoted(&obj));
    let job = host.app.mesh_import_job().expect("interactive import");
    assert_eq!(host.app.bg_pool.queued_count(), 1);
    gate.send(()).unwrap();
    host.ready(job);
    host.render_until(|app| app.mesh_import_job().is_none());
    assert_eq!(
        host.app.vis_scene_source,
        VisBufferSceneSource::ImportedMesh
    );
    for path in [&obj, &glb] {
        let mut app = App::new_cpu_preview();
        let saved = path.with_extension(format!(
            "{}.bssession",
            path.extension().unwrap().to_str().unwrap()
        ));
        app.run_script_text(&format!(
            "background_jobs on\nviewport_mesh {}\nsave_session {}",
            quoted(path),
            quoted(&saved)
        ))
        .unwrap();
        assert_eq!(app.mesh_import_job(), None);
        assert_eq!(app.vis_scene_source, VisBufferSceneSource::ImportedMesh);
        fs::remove_file(path).unwrap();
        let mut cold = App::new_cpu_preview();
        cold.open_project(&saved).unwrap();
        assert_eq!(cold.vis_scene_source, VisBufferSceneSource::ImportedMesh);
        assert_eq!(
            format!("{:?}", cold.imported_dag),
            format!("{:?}", app.imported_dag)
        );
        assert!(!saved_mesh(&saved).is_empty());
    }
}

#[test]
fn a_workflow_entered_in_the_palette_does_not_pass_its_origin_to_the_steps() {
    let dir = Scratch::new("palette-workflow");
    let manifest = dir.cwd.join("workflow with spaces.json");
    // Workflow arguments are single words. Use the packaged fixture relative
    // to the crate so spaces in the checkout or temp directory cannot leak in.
    fs::write(
        &manifest,
        r#"{
        "schema":"forge.workflow.v1","name":"nested","description":"load a cube",
        "steps":[{"id":"load","studio":"dcc","verb":"viewport_mesh",
                  "args":["../../domains/render/render/tests/fixtures/cube.obj"]}]
    }"#,
    )
    .unwrap();
    let mut host = Host::new();
    host.background(true);
    host.palette("workflow_run", &quoted(&manifest));
    assert!(
        host.app.mode_status.contains("Workflow 'nested'"),
        "{}",
        host.app.mode_status
    );
    assert_eq!(host.app.mesh_import_job(), None);
    assert_eq!(
        host.app.vis_scene_source,
        VisBufferSceneSource::ImportedMesh
    );
    assert!(host.app.imported_dag.is_some());
}

#[test]
fn cli_workflow_imports_saves_and_packages_the_mesh_without_rendering() {
    let dir = Scratch::new("palette-cli");
    fs::write(dir.cwd.join("mesh.obj"), OBJ).unwrap();
    fs::write(dir.cwd.join("steps.json"), r#"{
        "schema":"forge.workflow.v1","name":"sequential","description":"ordered exports",
        "steps":[
          {"id":"load","studio":"dcc","verb":"viewport_mesh","args":["mesh.obj"]},
          {"id":"save","studio":"dcc","verb":"save_session","args":["saved.bssession"],"depends_on":["load"]},
          {"id":"export","studio":"dcc","verb":"package_game","args":["game"],"depends_on":["save"]}
        ]
    }"#).unwrap();
    fs::write(
        dir.cwd.join("run.bs"),
        "background_jobs on\nworkflow_run steps.json\n",
    )
    .unwrap();
    let run = Command::new(env!("CARGO_BIN_EXE_broadsword-studio"))
        .current_dir(&dir.cwd)
        .env("FORGE_SCRATCH_DIR", &dir.shared_scratch)
        .args(["--script", "run.bs"])
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let out = String::from_utf8(run.stdout).unwrap();
    assert!(
        out.contains("workflow_run=name=sequential;steps=3"),
        "{out}"
    );
    fs::remove_file(dir.cwd.join("mesh.obj")).unwrap();
    let saved = dir.cwd.join("saved.bssession");
    assert!(!saved_mesh(&saved).is_empty());
    let mut reopened = App::new_cpu_preview();
    reopened.open_project(&saved).unwrap();
    assert_eq!(
        reopened.vis_scene_source,
        VisBufferSceneSource::ImportedMesh
    );
    assert_packaged_obj(&dir.cwd.join("game"), "mesh.obj");
}

#[test]
fn stdio_import_is_saved_before_cold_reopen_and_immediate_agent_packaging() {
    let dir = Scratch::new("palette-stdio");
    workspace_bin::build("game-runtime", "broadsword-game");
    fs::create_dir(&dir.out).unwrap();
    let name = "author mesh.obj";
    fs::write(dir.out.join(name), OBJ).unwrap();
    let spawn = || {
        let mut client = AgentSessionClient::spawn(
            &dir,
            &[
                "--agent",
                "--mcp",
                "--grant",
                "scene_mutate",
                "--out",
                dir.out.to_str().unwrap(),
            ],
        );
        client.initialize();
        assert!(
            client
                .run_verb_reply("background_jobs", &["on"])
                .contains("Background jobs on")
        );
        client
    };
    let mut first = spawn();
    first.run_verb_ok("viewport_mesh", &[name]);
    first.call_tool_ok(
        TOOL_SAVE_PROJECT,
        json_obj(vec![("path", s("saved.bssession"))]),
    );
    first.close();
    fs::remove_file(dir.out.join(name)).unwrap();
    let mut cold = spawn();
    cold.call_tool_ok(
        TOOL_OPEN_PROJECT,
        json_obj(vec![("path", s("saved.bssession"))]),
    );
    cold.run_verb_ok("package_game", &["cold game"]);
    assert_packaged_obj(&dir.out.join("cold game"), name);
    cold.call_tool_ok(
        TOOL_SAVE_PROJECT,
        json_obj(vec![("path", s("again.bssession"))]),
    );
    cold.close();
    assert_eq!(
        saved_mesh(&dir.out.join("saved.bssession")),
        saved_mesh(&dir.out.join("again.bssession"))
    );
    dir.assert_contained_in_out();
}
