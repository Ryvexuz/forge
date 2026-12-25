//! W14-B: one person's whole Studio session, driven only by the events the
//! Studio window sends: create, paint, run a live bridge, export, save, close
//! and reopen. App state is read to check results and never written.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use asset_db::sha256_hex;
use desktop_studio::DesktopStudioApp;
use desktop_studio::jobs_panel::{JobStatus, JobsPanelTab};
use desktop_studio::modes_ui::{
    IMG_CANVAS_RECT, IMG_COLOR_BTN, IMG_EXPORT_PNG_BTN, IMG_LAYER_ADD_BTN, IMG_LAYER_MODE_BTN,
    JOBS_VERIFY_BTN, ModeUiFrame, RUN_ON_DOCUMENT_BTN, UiRect,
};
use desktop_studio::path_requests::PathRequestKind;
use desktop_studio::pbr_texture_bridge::{MANIFEST_FILE_NAME, MANIFEST_SCHEMA};
use desktop_studio::studio_shell::StudioId;
use desktop_studio::viewport::studio_by_index;
use desktop_studio::win32_host::{HostEvent, HostKey, translate_key_down};
use foundation::json::{JsonValue, parse_json};
use texture_author::decode_rgba8_png;
use window_input::latency::FakeClock;

const VK_TAB: usize = 0x09;
const VK_ENTER: usize = 0x0D;
const VK_ESCAPE: usize = 0x1B;
const VK_F9: usize = 0x78;

const JOB_TIMEOUT: Duration = Duration::from_secs(60);

/// Temporary folder, removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "forge_w14b_{label}_{}_{}",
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

/// A person at the Studio window. Every change to `app` goes through [`Self::send`];
/// everything else only reads it or draws a frame.
struct User {
    app: DesktopStudioApp,
    clock: FakeClock,
}

impl User {
    /// Starts Studio and waits for its first frame.
    fn start() -> Self {
        let mut user = Self {
            app: DesktopStudioApp::new_cpu_preview(),
            clock: FakeClock::new(1_000),
        };
        user.render();
        user
    }

    /// Sends one window event. Returns `false` when Studio closes.
    fn send(&mut self, ev: HostEvent) -> bool {
        self.app.handle_window_event(ev, &self.clock).0
    }

    fn press(&mut self, key: HostKey) -> bool {
        let captured = self.app.project_prompt().is_some()
            || self.app.command_palette.is_open()
            || self.app.jobs_panel.is_open();
        let ev = translate_key_down(HostKey { captured, ..key }).expect("the key does something");
        self.send(ev)
    }

    fn key(&mut self, vk: usize) {
        assert!(self.press(HostKey {
            vk,
            ..HostKey::default()
        }));
    }

    fn ctrl(&mut self, letter: char) {
        assert!(self.press(HostKey {
            vk: letter as usize,
            ctrl: true,
            ..HostKey::default()
        }));
    }

    /// Presses the number key of a studio's tab.
    fn open_studio(&mut self, studio: StudioId) {
        let index = (0..9)
            .find(|&index| studio_by_index(index) == Some(studio))
            .expect("the studio has a tab");
        self.key('1' as usize + index);
        assert_eq!(self.app.active_studio, studio);
    }

    fn type_text(&mut self, text: &str) {
        for ch in text.chars() {
            assert!(self.send(HostEvent::TextChar(ch)));
        }
    }

    fn pointer_down(&mut self, x: i32, y: i32, shift: bool) {
        assert!(self.send(HostEvent::ViewportPointerDown {
            x,
            y,
            right_button: false,
            shift,
        }));
    }

    fn click_at(&mut self, rect: UiRect, shift: bool) {
        self.pointer_down(rect.x + rect.w / 2, rect.y + rect.h / 2, shift);
        assert!(self.send(HostEvent::ViewportPointerUp));
    }

    /// Where a mode panel control is on screen.
    fn on_screen(&self, rect: UiRect) -> UiRect {
        ModeUiFrame::from_layout(self.app.framebuffer().layout()).rect(rect)
    }

    fn click_panel(&mut self, rect: UiRect, shift: bool) {
        self.click_at(self.on_screen(rect), shift);
    }

    /// Drags the brush across the canvas from left to right.
    fn paint_stroke(&mut self) {
        let canvas = self.on_screen(IMG_CANVAS_RECT);
        let y = canvas.y + canvas.h / 2;
        let from = canvas.x + canvas.w / 4;
        let step = canvas.w / 16;
        self.pointer_down(from, y, false);
        for i in 1..=8 {
            assert!(self.send(HostEvent::ViewportPointerDrag {
                x: from + i * step,
                y,
                dx: step,
                dy: 0,
                right_button: false,
                shift: false,
            }));
        }
        assert!(self.send(HostEvent::ViewportPointerUp));
    }

    /// Replaces the path the open prompt suggests and presses Enter.
    fn submit_path(&mut self, kind: PathRequestKind, path: &Path) {
        assert_eq!(
            self.app.path_requests.kind(),
            Some(kind),
            "{}",
            self.status()
        );
        let suggested = self.app.path_requests.text().expect("path prompt");
        for _ in 0..suggested.chars().count() {
            self.send(HostEvent::TextBackspace);
        }
        self.type_text(path.to_str().expect("UTF-8 scratch path"));
        self.key(VK_ENTER);
        assert!(
            self.app.project_prompt().is_none(),
            "{:?}",
            self.app.project_prompt()
        );
    }

    fn render(&mut self) {
        self.app.step_and_render().expect("render");
    }

    fn status(&self) -> &str {
        &self.app.mode_status
    }

    /// Draws a frame and returns the pixels shown in the paint canvas.
    fn visible_canvas(&mut self) -> Vec<u32> {
        self.render();
        let rect = self.on_screen(IMG_CANVAS_RECT);
        let fb = self.app.framebuffer();
        let width = fb.width();
        (rect.y..rect.y + rect.h)
            .flat_map(|y| {
                let row = y as usize * width + rect.x as usize;
                fb.pixels()[row..row + rect.w as usize].iter().copied()
            })
            .collect()
    }

    /// The flattened image document.
    fn painting(&self) -> Vec<[u8; 4]> {
        self.app
            .workspace
            .interactive
            .image_doc
            .as_ref()
            .expect("the layered image is open")
            .composite_rgba8_pixels()
            .expect("composite")
    }

    /// Opens the jobs panel and draws frames until `label` has finished.
    fn wait_for_job(&mut self, label: &str) {
        if !self.app.jobs_panel.is_open() {
            self.key(VK_F9);
        }
        let deadline = Instant::now() + JOB_TIMEOUT;
        loop {
            self.render();
            let panel = &self.app.jobs_panel;
            let job = panel
                .jobs()
                .iter()
                .find(|job| job.label == label)
                .unwrap_or_else(|| panic!("no job '{label}' in {:?}", panel.jobs()));
            if job.status.is_terminal() {
                assert_eq!(job.status, JobStatus::Completed, "{job:?}");
                return;
            }
            assert!(Instant::now() < deadline, "{job:?} did not finish");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Presses Verify in the jobs panel. Returns `(uri, path)` of every
    /// artifact after requiring that all of them match the project's records.
    fn verified_artifacts(&mut self) -> Vec<(String, String)> {
        if !self.app.jobs_panel.is_open() {
            self.key(VK_F9);
        }
        self.click_at(JOBS_VERIFY_BTN, false);
        self.render();
        let panel = &self.app.jobs_panel;
        assert_eq!(panel.active_tab(), JobsPanelTab::Artifacts);
        for row in panel.artifacts() {
            assert!(row.is_present() && row.verified_hash, "{row:?}");
        }
        let rows = panel
            .artifacts()
            .iter()
            .map(|row| (row.uri.clone(), row.path.clone()))
            .collect();
        self.key(VK_ESCAPE);
        assert!(!self.app.jobs_panel.is_open());
        rows
    }
}

/// Checks a baked material folder: its manifest, and an albedo map that shows
/// `painting`. Returns the bytes of the three maps.
fn check_material(dir: &Path, painting: &[[u8; 4]]) -> Vec<Vec<u8>> {
    let manifest = fs::read_to_string(dir.join(MANIFEST_FILE_NAME)).expect("read manifest");
    let manifest = parse_json(&manifest).expect("manifest is JSON");
    assert_eq!(
        manifest.get("schema").and_then(JsonValue::as_str),
        Some(MANIFEST_SCHEMA)
    );
    let maps: Vec<Vec<u8>> = ["albedo.png", "normal.png", "orm.png"]
        .iter()
        .map(|name| fs::read(dir.join(name)).unwrap_or_else(|e| panic!("{name}: {e}")))
        .collect();
    for png in &maps {
        let (w, h, _) = decode_rgba8_png(png).expect("map is a PNG");
        assert_eq!(w * h, painting.len());
    }
    let (_, _, albedo) = decode_rgba8_png(&maps[0]).unwrap();
    for (i, (baked, painted)) in albedo.iter().zip(painting).enumerate() {
        let off = (0..3).map(|c| baked[c].abs_diff(painted[c])).max();
        assert!(
            off <= Some(1),
            "texel {i}: baked {baked:?}, painted {painted:?}"
        );
    }
    maps
}

#[test]
fn a_project_survives_create_paint_bridge_export_save_and_reopen() {
    let dir = Scratch::new("journey");
    let project = dir.path("journey.bssession");
    let export = dir.path("painted.png");

    // Create: Ctrl+N, then Ctrl+S asks for a name.
    let mut user = User::start();
    user.ctrl('N');
    assert_eq!(user.status(), "New untitled project");
    assert!(user.app.project_path().is_none());
    user.ctrl('S');
    user.submit_path(PathRequestKind::ProjectSaveAs, &project);
    assert_eq!(user.app.project_path().as_deref(), Some(project.as_path()));
    assert!(!user.app.project_is_dirty());
    let empty_project = fs::read(&project).expect("saved project");

    // Edit: paint on a new layer in the Image studio.
    user.open_studio(StudioId::ImageTexture);
    user.render();
    user.click_panel(IMG_LAYER_MODE_BTN, false);
    user.render();
    user.click_panel(IMG_LAYER_ADD_BTN, false);
    user.click_panel(IMG_COLOR_BTN, false);
    let blank = user.painting();
    let blank_view = user.visible_canvas();
    user.paint_stroke();
    let painted = user.painting();
    let painted_view = user.visible_canvas();
    assert_ne!(painted, blank, "the stroke changed the image");
    assert_ne!(painted_view, blank_view, "the stroke is on screen");
    user.ctrl('Z');
    assert_eq!(user.painting(), blank);
    assert_eq!(user.visible_canvas(), blank_view);
    user.ctrl('Y');
    assert_eq!(user.painting(), painted);
    assert_eq!(user.visible_canvas(), painted_view);
    assert!(user.app.project_is_dirty());

    // Run a live bridge on that painting from the command palette.
    assert!(user.press(HostKey {
        vk: 'P' as usize,
        ctrl: true,
        shift: true,
        ..HostKey::default()
    }));
    user.type_text("image_live_pbr");
    user.key(VK_TAB);
    assert_eq!(
        user.app.command_palette.argument_entry(),
        Some(("image_live_pbr", ""))
    );
    user.type_text("journey");
    user.key(VK_ENTER);
    assert!(!user.app.command_palette.is_open(), "{}", user.status());
    user.wait_for_job("live-image-journey");
    let artifacts = user.verified_artifacts();
    assert_eq!(artifacts.len(), 4, "three maps and a manifest");
    let material = artifacts
        .iter()
        .find(|(_, path)| path.ends_with(MANIFEST_FILE_NAME))
        .map(|(_, path)| dir.path(path).parent().unwrap().to_path_buf())
        .expect("the manifest is indexed");
    let maps = check_material(&material, &painted);

    // Export: Shift+click on the export button asks where to write the PNG.
    user.click_panel(IMG_EXPORT_PNG_BTN, true);
    user.submit_path(PathRequestKind::ExportImagePng, &export);
    let exported = fs::read(&export).expect("exported PNG");
    let (w, h, pixels) = decode_rgba8_png(&exported).expect("export is a PNG");
    assert_eq!(pixels.len(), w * h);
    let canvas = &user.app.workspace.interactive.paint;
    assert_eq!(pixels, canvas.pixels);
    assert!(
        pixels.iter().any(|px| *px != pixels[0]),
        "the stroke is in the exported image"
    );

    // Save in place, then close. Nothing is unsaved, so nothing is asked.
    assert_eq!(fs::read(&project).unwrap(), empty_project);
    user.ctrl('S');
    assert!(user.app.project_prompt().is_none());
    assert!(
        user.status().contains("Saved project journey.bssession"),
        "{}",
        user.status()
    );
    assert_ne!(fs::read(&project).unwrap(), empty_project);
    assert_eq!(user.app.unsaved_documents(), Vec::<&str>::new());
    assert!(
        !user.press(HostKey {
            vk: VK_ESCAPE,
            ..HostKey::default()
        }),
        "Studio closes"
    );
    drop(user);

    // Reopen in a new Studio with Ctrl+O.
    let mut user = User::start();
    user.ctrl('O');
    user.submit_path(PathRequestKind::ProjectOpen, &project);
    assert_eq!(user.app.project_path().as_deref(), Some(project.as_path()));
    user.open_studio(StudioId::ImageTexture);
    assert_eq!(user.painting(), painted);
    let doc = user.app.workspace.interactive.image_doc.as_ref().unwrap();
    assert_eq!(doc.layer_count(), 2);
    assert_eq!(user.visible_canvas(), painted_view);
    assert_eq!(user.app.unsaved_documents(), Vec::<&str>::new());

    // The bridge's files are still linked, and still what it wrote.
    assert_eq!(user.verified_artifacts(), artifacts);
    assert_eq!(check_material(&material, &painted), maps);
    assert_eq!(
        sha256_hex(&fs::read(&export).unwrap()),
        sha256_hex(&exported)
    );

    // The reopened painting is live: "Run on document" bakes the same maps.
    user.key(VK_F9);
    user.click_at(RUN_ON_DOCUMENT_BTN, false);
    user.wait_for_job("live-image-paint");
    let rerun = user.verified_artifacts();
    assert_eq!(rerun.len(), 8);
    let again = rerun
        .iter()
        .find(|entry| entry.1.ends_with(MANIFEST_FILE_NAME) && !artifacts.contains(entry))
        .map(|(_, path)| dir.path(path).parent().unwrap().to_path_buf())
        .expect("the second manifest is indexed");
    assert_eq!(check_material(&again, &user.painting()), maps);
}
