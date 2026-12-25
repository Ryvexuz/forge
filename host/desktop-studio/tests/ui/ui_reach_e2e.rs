//! W11-wire: the command palette, jobs panel, path prompts, document runs and
//! rebound shortcuts, driven by the events the Studio window sends.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use desktop_studio::DesktopStudioApp;
use desktop_studio::jobs_panel::JobsPanelTab;
use desktop_studio::modes_ui::{
    ARTIFACTS_TAB_BTN, CAD_EXPORT_STEP_BTN, JOBS_CANCEL_BTN, JOBS_REFRESH_BTN, JOBS_VERIFY_BTN,
    JobsPanelAction, ModeUiAction, RUN_ON_DOCUMENT_BTN, UiRect, document_path_requests,
    palette_row_rect, path_request_btn,
};
use desktop_studio::path_requests::PathRequestKind;
use desktop_studio::studio_shell::StudioId;
use desktop_studio::win32_host::{HostEvent, HostKey, translate_key_down};
use live_link::level::{LevelBiome, LevelEntity, LevelEntityKind, PlayableLevel};
use window_input::latency::FakeClock;

const VK_TAB: usize = 0x09;
const VK_ENTER: usize = 0x0D;
const VK_ESCAPE: usize = 0x1B;
const VK_DOWN: usize = 0x28;
const VK_F1: usize = 0x70;
const VK_F9: usize = 0x78;

/// Temporary folder, removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "forge_w11_wire_{label}_{}_{}",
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
    fn new() -> Self {
        Self {
            app: DesktopStudioApp::new_cpu_preview(),
            clock: FakeClock::new(1_000),
        }
    }

    fn send(&mut self, ev: HostEvent) {
        assert!(
            self.app.handle_window_event(ev, &self.clock).0,
            "{ev:?} closed the window"
        );
    }

    fn capturing(&self) -> bool {
        self.app.project_prompt().is_some()
            || self.app.command_palette.is_open()
            || self.app.jobs_panel.is_open()
    }

    fn press(&mut self, key: HostKey) {
        let key = HostKey {
            captured: self.capturing(),
            ..key
        };
        if let Some(ev) = translate_key_down(key) {
            self.send(ev);
        }
    }

    fn key(&mut self, vk: usize) {
        self.press(HostKey {
            vk,
            ..HostKey::default()
        });
    }

    /// The OS repeating a held key.
    fn hold(&mut self, vk: usize) {
        self.press(HostKey {
            vk,
            repeat: true,
            ..HostKey::default()
        });
    }

    fn ctrl(&mut self, letter: char) {
        self.press(HostKey {
            vk: letter as usize,
            ctrl: true,
            ..HostKey::default()
        });
    }

    fn ctrl_shift(&mut self, letter: char) {
        self.press(HostKey {
            vk: letter as usize,
            ctrl: true,
            shift: true,
            ..HostKey::default()
        });
    }

    fn type_text(&mut self, text: &str) {
        for ch in text.chars() {
            self.send(HostEvent::TextChar(ch));
        }
    }

    fn click(&mut self, rect: UiRect, shift: bool) {
        self.send(HostEvent::ViewportPointerDown {
            x: rect.x + rect.w / 2,
            y: rect.y + rect.h / 2,
            right_button: false,
            shift,
        });
    }

    fn click_file(&mut self, kind: PathRequestKind) {
        let index = document_path_requests(self.app.active_studio)
            .iter()
            .position(|k| *k == kind)
            .expect("the studio offers this file");
        self.click(path_request_btn(index), false);
    }

    fn render(&mut self) -> u64 {
        self.app.step_and_render().expect("render")
    }

    /// Replaces the path the prompt suggests.
    fn enter_path(&mut self, path: &str) {
        let suggested = self.app.path_requests.text().expect("path prompt").len();
        for _ in 0..suggested {
            self.send(HostEvent::TextBackspace);
        }
        self.type_text(path);
    }
}

fn level() -> PlayableLevel {
    let mut level = PlayableLevel::new("courtyard");
    level.player_spawn = [-12.0, 0.0, 12.0];
    level.entities = vec![
        LevelEntity {
            id: 1,
            name: "spawn".into(),
            kind: LevelEntityKind::PlayerSpawn,
            pos: [-12.0, 0.0, 12.0],
            yaw: 0.0,
            speed: 0.0,
        },
        LevelEntity {
            id: 2,
            name: "gem".into(),
            kind: LevelEntityKind::Crystal,
            pos: [9.0, 1.0, -9.0],
            yaw: 0.0,
            speed: 0.0,
        },
    ];
    level
}

#[test]
fn palette_runs_a_command_from_the_keyboard() {
    let mut host = Host::new();
    let closed = host.render();
    host.ctrl_shift('P');
    assert!(host.app.command_palette.is_open());
    assert_ne!(host.render(), closed, "the open palette is drawn");

    // Typing goes to the palette, not to the studio's letter keys.
    let before = (host.app.active_studio, host.app.active_biome);
    host.type_text("set_biome");
    assert_eq!(host.app.command_palette.query(), "set_biome");
    host.key(VK_TAB);
    assert_eq!(
        host.app.command_palette.argument_entry(),
        Some(("set_biome", ""))
    );
    host.type_text("volcanic");
    assert_eq!((host.app.active_studio, host.app.active_biome), before);
    host.key(VK_ENTER);
    assert!(!host.app.command_palette.is_open());
    assert_eq!(host.app.active_biome, LevelBiome::Volcanic);

    // The next opening lists it first, and the arrows move through the rows.
    host.ctrl_shift('P');
    assert_eq!(host.app.command_palette.results()[0].name, "set_biome");
    host.key(VK_DOWN);
    assert_eq!(host.app.command_palette.selected(), 1);
    host.key(VK_ESCAPE);
    assert!(!host.app.command_palette.is_open());

    // The same chord closes it, and a click outside does too.
    host.ctrl_shift('P');
    host.ctrl_shift('P');
    assert!(!host.app.command_palette.is_open());
    host.app
        .execute_mode_ui_action(ModeUiAction::ToggleCommandPalette)
        .unwrap();
    assert!(host.app.command_palette.is_open());
    host.click(UiRect::new(4, 4, 2, 2), false);
    assert!(!host.app.command_palette.is_open());
}

#[test]
fn palette_row_click_picks_that_command() {
    let mut host = Host::new();
    host.ctrl_shift('P');
    host.type_text("set_biome");
    let row = host
        .app
        .command_palette
        .results()
        .iter()
        .position(|item| item.name == "set_biome")
        .unwrap();
    host.click(palette_row_rect(row), false);
    // It needs an argument, so the palette asks for it.
    assert_eq!(
        host.app.command_palette.argument_entry(),
        Some(("set_biome", ""))
    );
}

#[test]
fn palette_failures_stay_in_the_palette() {
    let mut host = Host::new();
    let biome = host.app.active_biome;

    // Nothing matches this name, so Enter has nothing to run.
    host.ctrl_shift('P');
    host.type_text("zzqqxx");
    assert!(host.app.command_palette.results().is_empty());
    host.key(VK_ENTER);
    assert_eq!(host.app.active_biome, biome);
    host.key(VK_ESCAPE);
    assert!(!host.app.command_palette.is_open());

    host.ctrl_shift('P');
    host.type_text("set_biome");
    host.key(VK_TAB);
    host.type_text("nowhere");
    host.key(VK_ENTER);
    assert!(
        host.app.mode_status.starts_with("Command failed: "),
        "{}",
        host.app.mode_status
    );
    assert!(
        host.app.command_palette.is_open(),
        "the palette shows the error"
    );
    assert_eq!(host.app.active_biome, biome);
    host.render();

    // The app keeps working afterwards.
    host.key(VK_ESCAPE);
    host.app.select_studio(StudioId::Geo);
    host.render();
}

#[test]
fn jobs_panel_lists_refreshes_and_cancels() {
    let mut host = Host::new();
    let closed = host.render();
    let id = host
        .app
        .bg_pool
        .spawn_job("wire-e2e", |ctx| {
            while !ctx.is_cancelled() {
                std::thread::sleep(Duration::from_millis(1));
            }
            Err("cancelled".into())
        })
        .unwrap();
    host.key(VK_F9);
    assert!(host.app.jobs_panel.is_open());
    assert_eq!(host.app.jobs_panel.selected_job_id(), Some(id));
    assert_ne!(host.render(), closed, "the open panel is drawn");

    // A job started later appears after a refresh.
    let quick = host
        .app
        .bg_pool
        .spawn_job("wire-e2e-quick", |_| Ok("done".into()))
        .unwrap();
    host.click(JOBS_REFRESH_BTN, false);
    assert!(host.app.jobs_panel.job(quick).is_some());

    assert!(!host.app.jobs_panel.job(id).unwrap().cancel_requested);
    host.click(JOBS_CANCEL_BTN, false);
    assert!(host.app.jobs_panel.job(id).unwrap().cancel_requested);
    let deadline = Instant::now() + Duration::from_secs(30);
    while !host.app.bg_pool.job_info(id).unwrap().completed {
        assert!(Instant::now() < deadline, "the job ignored cancel");
        std::thread::sleep(Duration::from_millis(2));
    }
    // Drawing the panel picks up the finished job without a refresh.
    host.render();
    assert!(!host.app.jobs_panel.job(id).unwrap().status.is_running());

    host.key(VK_TAB);
    assert_eq!(host.app.jobs_panel.active_tab(), JobsPanelTab::Artifacts);
    host.key(VK_ESCAPE);
    assert!(!host.app.jobs_panel.is_open());
}

#[test]
fn artifact_check_reports_status_and_contains_failure() {
    let dir = Scratch::new("artifacts");
    let mut host = Host::new();
    host.key(VK_F9);
    host.click(JOBS_VERIFY_BTN, false);
    assert!(
        host.app.mode_status.starts_with("Jobs panel failed: "),
        "{}",
        host.app.mode_status
    );

    host.app.apply_playable_level(&level()).unwrap();
    host.app
        .save_project_as(&dir.path("demo.bssession"))
        .unwrap();
    host.app
        .run_script_text("dcc_live_bundle arena 30")
        .unwrap();
    host.app
        .execute_mode_ui_action(ModeUiAction::JobsPanel(JobsPanelAction::Verify))
        .unwrap();
    let panel = &host.app.jobs_panel;
    assert_eq!(panel.active_tab(), JobsPanelTab::Artifacts);
    assert!(!panel.artifacts().is_empty());
    assert!(
        panel
            .artifacts()
            .iter()
            .all(|row| row.is_present() && row.verified_hash)
    );

    // A file changed behind the project's back is reported.
    let row = panel.artifacts()[0].clone();
    fs::write(dir.path(&row.path), b"changed").unwrap();
    host.click(ARTIFACTS_TAB_BTN, false);
    host.click(JOBS_VERIFY_BTN, false);
    let row = host.app.jobs_panel.artifact(&row.uri).unwrap();
    assert!(!row.is_present(), "{:?}", row.status);
}

#[test]
fn export_prompt_never_overwrites_while_enter_is_held() {
    let dir = Scratch::new("export");
    let target = dir.path("part.step");
    let text = target.to_str().unwrap();
    let mut host = Host::new();
    host.app.select_studio(StudioId::Cad);

    // From the panel's file buttons.
    host.key(VK_F9);
    host.click_file(PathRequestKind::ExportCadStep);
    assert!(!host.app.jobs_panel.is_open());
    assert_eq!(
        host.app.path_requests.kind(),
        Some(PathRequestKind::ExportCadStep)
    );
    let suggested = host.app.path_requests.text().unwrap();
    assert!(suggested.ends_with(".step"), "{suggested}");
    host.enter_path(text);
    host.key(VK_ENTER);
    assert!(host.app.project_prompt().is_none());
    let exported = fs::read(&target).unwrap();
    assert!(exported.starts_with(b"ISO-10303-21"));

    // From Shift+click on the studio's own button, over an existing file.
    fs::write(&target, b"keep me").unwrap();
    host.click(CAD_EXPORT_STEP_BTN, true);
    host.enter_path(text);
    host.key(VK_ENTER);
    assert!(host.app.path_requests.is_confirming_overwrite());
    for _ in 0..40 {
        host.hold(VK_ENTER);
    }
    assert!(host.app.path_requests.is_confirming_overwrite());
    assert_eq!(fs::read(&target).unwrap(), b"keep me");

    // Pressing Enter again is the confirmation.
    host.key(VK_ENTER);
    assert!(host.app.project_prompt().is_none());
    assert!(fs::read(&target).unwrap().starts_with(b"ISO-10303-21"));
}

#[test]
fn prompts_open_for_every_studio_file() {
    let mut host = Host::new();
    for studio in [
        StudioId::Cad,
        StudioId::Geo,
        StudioId::ImageTexture,
        StudioId::Dcc,
        StudioId::Media,
    ] {
        host.app.select_studio(studio);
        for kind in document_path_requests(studio) {
            host.app
                .execute_mode_ui_action(ModeUiAction::RequestPath(*kind))
                .unwrap();
            assert_eq!(
                host.app.path_requests.kind(),
                Some(*kind),
                "{studio:?}: {}",
                host.app.mode_status
            );
            host.key(VK_ESCAPE);
            assert!(host.app.project_prompt().is_none());
        }
    }
}

#[test]
fn import_prompt_reports_a_missing_file_and_loads_a_real_one() {
    let dir = Scratch::new("import");
    let mut host = Host::new();
    host.app
        .execute_mode_ui_action(ModeUiAction::RequestPath(PathRequestKind::ImportObj))
        .unwrap();
    host.enter_path(dir.path("missing.obj").to_str().unwrap());
    host.key(VK_ENTER);
    assert!(host.app.path_requests.error().is_some());
    assert!(host.app.project_prompt().is_some(), "the path can be fixed");
    host.key(VK_ESCAPE);

    let obj = dir.path("tetra.obj");
    fs::write(
        &obj,
        "v 0 0 0\nv 1 0 0\nv 0 1 0\nv 0 0 1\nf 1 3 2\nf 1 2 4\nf 1 4 3\nf 2 3 4\n",
    )
    .unwrap();
    host.app
        .execute_mode_ui_action(ModeUiAction::RequestPath(PathRequestKind::ImportObj))
        .unwrap();
    host.enter_path(obj.to_str().unwrap());
    host.key(VK_ENTER);
    assert!(
        host.app.project_prompt().is_none(),
        "{:?}",
        host.app.path_requests.error()
    );
    let done = host.app.path_requests.last_completed().unwrap();
    assert_eq!(done.kind, PathRequestKind::ImportObj);
}

#[test]
fn run_on_document_runs_the_live_verb_and_contains_failure() {
    let dir = Scratch::new("run");
    let mut host = Host::new();
    host.app.apply_playable_level(&level()).unwrap();
    host.key(VK_F9);

    // An untitled project has nowhere to put the results.
    host.click(RUN_ON_DOCUMENT_BTN, false);
    assert!(
        host.app.mode_status.starts_with("Document run failed: ")
            && host.app.mode_status.contains("save the project first"),
        "{}",
        host.app.mode_status
    );
    assert!(host.app.jobs_panel.is_open());
    host.render();

    host.app
        .save_project_as(&dir.path("demo.bssession"))
        .unwrap();
    host.click(RUN_ON_DOCUMENT_BTN, false);
    assert!(
        !host.app.mode_status.contains("failed"),
        "{}",
        host.app.mode_status
    );
    // UI live runs finish in the background (W15-A); draw frames until the
    // result is published. Every assertion below is unchanged.
    let deadline = Instant::now() + Duration::from_secs(60);
    while host.app.artifact_index().unwrap().is_empty() {
        assert!(
            Instant::now() < deadline,
            "document run did not publish: {}",
            host.app.mode_status
        );
        host.render();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!host.app.artifact_index().unwrap().is_empty());
    assert_eq!(
        host.app.jobs_panel.artifacts().len(),
        host.app.artifact_index().unwrap().len()
    );
}

#[test]
fn run_on_document_asks_for_the_inputs_it_needs() {
    let mut host = Host::new();
    for (studio, verb) in [
        (StudioId::Eda, "eda_live_thermal"),
        (StudioId::Geo, "geo_live_terrain"),
        (StudioId::Cad, "cad_live_fem"),
    ] {
        host.app.select_studio(studio);
        host.app
            .execute_mode_ui_action(ModeUiAction::RunOnDocument)
            .unwrap();
        let (asked, args) = host.app.command_palette.argument_entry().unwrap();
        assert_eq!(asked, verb);
        assert!(args.ends_with(' '), "{args:?}");
        host.app.command_palette.close();
    }
    host.app.select_studio(StudioId::DevSelfHost);
    host.key(VK_F9);
    host.click(RUN_ON_DOCUMENT_BTN, false);
    assert!(
        host.app.mode_status.starts_with("Document run failed: "),
        "{}",
        host.app.mode_status
    );
}

#[test]
fn rebound_shortcuts_reach_the_app_from_real_keys() {
    let mut host = Host::new();
    let save_as = Some(PathRequestKind::ProjectSaveAs);

    // Unchanged keys keep their meaning, keymap entry or not.
    host.ctrl_shift('S');
    assert_eq!(host.app.path_requests.kind(), save_as);
    host.key(VK_ESCAPE);
    let biome = host.app.active_biome;
    host.key('M' as usize);
    assert_ne!(host.app.active_biome, biome);

    // A moved action answers to the new chord only.
    host.app
        .rebind_shortcut("project_save_as", "Ctrl+K")
        .unwrap();
    host.ctrl('K');
    assert_eq!(host.app.path_requests.kind(), save_as);
    host.key(VK_ESCAPE);
    host.ctrl_shift('S');
    assert!(host.app.project_prompt().is_none());

    // A bound chord replaces the key's built-in action.
    let paused = host.app.paused;
    let biome = host.app.active_biome;
    host.app.bind_shortcut("Space", "cycle_biome").unwrap();
    host.key(' ' as usize);
    assert_ne!(host.app.active_biome, biome);
    assert_eq!(host.app.paused, paused);
    // Holding the key does not repeat it.
    let biome = host.app.active_biome;
    host.hold(' ' as usize);
    assert_eq!(host.app.active_biome, biome);

    // Function keys and script verbs can be bound too.
    host.app.unbind_shortcut("F1").unwrap();
    host.app.bind_shortcut("F1", "set_biome volcanic").unwrap();
    host.key(VK_F1);
    assert_eq!(
        host.app.active_biome,
        LevelBiome::Volcanic,
        "{}",
        host.app.mode_status
    );

    // An action nobody knows is reported.
    host.app.bind_shortcut("Ctrl+J", "no_such_thing").unwrap();
    host.ctrl('J');
    assert!(
        host.app.mode_status.contains("no_such_thing"),
        "{}",
        host.app.mode_status
    );

    host.app.reset_shortcuts();
    host.ctrl_shift('S');
    assert_eq!(host.app.path_requests.kind(), save_as);
}

#[test]
fn text_entry_keeps_rebound_keys_out() {
    let mut host = Host::new();
    host.app.bind_shortcut("K", "cycle_biome").unwrap();
    host.app.bind_shortcut("Ctrl+K", "cycle_biome").unwrap();
    let biome = host.app.active_biome;

    host.ctrl_shift('P');
    host.key('K' as usize);
    host.type_text("k");
    host.ctrl('K');
    assert_eq!(host.app.command_palette.query(), "k");
    assert_eq!(host.app.active_biome, biome);
    host.key(VK_ESCAPE);
    assert!(!host.app.command_palette.is_open());

    host.ctrl('O');
    assert_eq!(
        host.app.path_requests.kind(),
        Some(PathRequestKind::ProjectOpen)
    );
    host.ctrl('K');
    host.ctrl_shift('P');
    assert_eq!(host.app.active_biome, biome);
    assert!(!host.app.command_palette.is_open());
    host.key(VK_ESCAPE);

    host.key('K' as usize);
    assert_ne!(host.app.active_biome, biome);
}

#[test]
fn closed_overlays_leave_the_default_frame_alone() {
    let mut plain = Host::new();
    let mut used = Host::new();
    plain.app.paused = true;
    used.app.paused = true;

    used.ctrl_shift('P');
    used.key(VK_ESCAPE);
    used.key(VK_F9);
    used.key(VK_F9);
    assert!(!used.app.command_palette.is_open() && !used.app.jobs_panel.is_open());
    assert_eq!(used.render(), plain.render());
    assert_eq!(
        used.app.framebuffer().pixels(),
        plain.app.framebuffer().pixels()
    );

    // Each overlay changes the frame while open and only then, whichever key
    // it is bound to.
    used.app.unbind_shortcut("F2").unwrap();
    used.app.bind_shortcut("F2", "command_palette").unwrap();
    for vk in [VK_F9, VK_F1 + 1] {
        for open in [true, false] {
            used.key(vk);
            used.app.frame_index = 0;
            plain.app.frame_index = 0;
            assert_eq!(used.render() != plain.render(), open, "{vk:#x}");
        }
    }
}
