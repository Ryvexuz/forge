//! Broadsword Studio desktop application host (`groups/shell/desktop-studio`).

pub mod viewport;
pub mod win32_host;

use std::collections::BTreeSet;
use std::time::Duration;

use studio_shell::{
    StudioId, StudioMode, StudioPreset, StudioWorkspace, WorkflowOutcome, all_studio_presets,
    execute_studio_preset,
};
use viewport::{
    STUDIO_ORDER, StudioFramebuffer, VIEWPORT_HEIGHT, VIEWPORT_WIDTH, ViewportRenderState,
    hit_test_tab, render_studio_frame,
};
use win32_host::{HostEvent, Placement, Win32Window};

pub struct DesktopStudioApp {
    pub workspace: StudioWorkspace,
    pub active_studio: StudioId,
    pub presets: Vec<StudioPreset>,
    pub last_outcome: Option<WorkflowOutcome>,
    pub orbit_yaw: f32,
    pub orbit_pitch: f32,
    pub paused: bool,
    pub frame_index: u64,
    framebuffer: StudioFramebuffer,
    corrupt_mode: bool,
}

impl Default for DesktopStudioApp {
    fn default() -> Self {
        Self::new()
    }
}

impl DesktopStudioApp {
    pub fn new() -> Self {
        Self::with_corrupt(false)
    }

    pub fn with_corrupt(corrupt_mode: bool) -> Self {
        let presets = all_studio_presets();
        let initial = StudioId::Dcc;
        let initial_mode = presets
            .iter()
            .find(|p| p.id == initial)
            .map(|p| p.default_mode)
            .unwrap_or(StudioMode::Model);
        Self {
            workspace: StudioWorkspace::new(initial_mode),
            active_studio: initial,
            presets,
            last_outcome: None,
            orbit_yaw: 0.45,
            orbit_pitch: 0.28,
            paused: false,
            frame_index: 0,
            framebuffer: StudioFramebuffer::new(VIEWPORT_WIDTH, VIEWPORT_HEIGHT),
            corrupt_mode,
        }
    }

    pub fn active_preset(&self) -> &StudioPreset {
        self.presets
            .iter()
            .find(|p| p.id == self.active_studio)
            .expect("all 9 studio presets registered")
    }

    pub fn framebuffer(&self) -> &StudioFramebuffer {
        &self.framebuffer
    }

    pub fn select_studio(&mut self, studio: StudioId) {
        let mode = self
            .presets
            .iter()
            .find(|p| p.id == studio)
            .map(|p| p.default_mode)
            .expect("valid studio preset");
        self.workspace.switch_mode(mode);
        self.active_studio = studio;
    }

    pub fn run_active_preset(&mut self) -> Result<WorkflowOutcome, String> {
        let outcome = execute_studio_preset(&mut self.workspace, self.active_studio)?;
        self.last_outcome = Some(outcome.clone());
        self.verify_invariants()?;
        Ok(outcome)
    }

    pub fn handle_click(&mut self, x: i32, y: i32) -> Option<StudioId> {
        let hit = hit_test_tab(x, y)?;
        self.select_studio(hit);
        Some(hit)
    }

    /// Processes a single window host event. Returns `Ok(false)` when close is requested.
    pub fn handle_event(&mut self, ev: HostEvent) -> Result<bool, String> {
        match ev {
            HostEvent::Close => return Ok(false),
            HostEvent::SelectStudio(studio) => {
                self.select_studio(studio);
            }
            HostEvent::Click { x, y } => {
                let _ = self.handle_click(x, y);
            }
            HostEvent::OrbitDelta { dyaw, dpitch } => {
                self.orbit_yaw += dyaw;
                self.orbit_pitch = (self.orbit_pitch + dpitch).clamp(-1.25, 1.25);
            }
            HostEvent::RunPreset => {
                let _ = self.run_active_preset()?;
            }
            HostEvent::TogglePause => {
                self.paused = !self.paused;
            }
        }
        Ok(true)
    }

    pub fn verify_invariants(&self) -> Result<(), String> {
        if self.workspace.context.core_copies != 0 {
            return Err(format!(
                "zero-copy studio invariant failed: core_copies={} (expected 0)",
                self.workspace.context.core_copies
            ));
        }
        let expected_mode = self.active_preset().default_mode;
        if self.workspace.active_mode != expected_mode {
            return Err(format!(
                "studio mode mismatch: active_mode={:?} expected={:?}",
                self.workspace.active_mode, expected_mode
            ));
        }
        Ok(())
    }

    pub fn step_and_render(&mut self) -> Result<u64, String> {
        if self.corrupt_mode {
            self.workspace.context.core_copies += 1;
        }
        self.verify_invariants()?;
        if !self.paused {
            self.orbit_yaw += 0.04;
        }
        self.frame_index += 1;

        let preset = self
            .presets
            .iter()
            .find(|p| p.id == self.active_studio)
            .expect("preset exists")
            .clone();
        let mounted = self.workspace.mounted_modes();
        let state = ViewportRenderState {
            active_studio: self.active_studio,
            active_mode: self.workspace.active_mode,
            preset: &preset,
            asset_count: self.workspace.context.doc.db.asset_count(),
            core_copies: self.workspace.context.core_copies,
            mounted_modes: &mounted,
            last_outcome: self.last_outcome.as_ref(),
            orbit_yaw: self.orbit_yaw,
            orbit_pitch: self.orbit_pitch,
            paused: self.paused,
            frame_index: self.frame_index,
        };
        render_studio_frame(&mut self.framebuffer, &state);
        Ok(self.framebuffer.fnv1a_hash())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SmokeReport {
    pub frames: usize,
    pub studios_visited: usize,
    pub distinct_hashes: usize,
    pub core_copies: usize,
    pub last_uri: String,
}

/// Runs an off-screen Win32 window smoke session cycling through all 9 studios.
pub fn run_smoke_session(frames: usize, corrupt: bool) -> Result<SmokeReport, String> {
    if frames == 0 {
        return Err("smoke session requires frames >= 1".to_string());
    }
    let mut window = Win32Window::open(
        "Broadsword Studio (Smoke)",
        VIEWPORT_WIDTH,
        VIEWPORT_HEIGHT,
        Placement::OffScreen,
    )?;
    let mut app = DesktopStudioApp::with_corrupt(corrupt);
    let mut hashes = BTreeSet::new();
    let mut studios = BTreeSet::new();

    for i in 0..frames {
        for ev in window.pump() {
            if !app.handle_event(ev)? {
                return Err("smoke window closed prematurely".to_string());
            }
        }
        let studio = STUDIO_ORDER[i % STUDIO_ORDER.len()];
        app.select_studio(studio);
        let outcome = app.run_active_preset()?;
        if outcome.studio != studio {
            return Err(format!(
                "workflow studio mismatch: got {:?}, expected {:?}",
                outcome.studio, studio
            ));
        }
        let hash = app.step_and_render()?;
        window.present(app.framebuffer())?;
        hashes.insert(hash);
        studios.insert(studio);
    }

    app.verify_invariants()?;
    let last_uri = app
        .last_outcome
        .as_ref()
        .map(|o| o.artifact_uri.clone())
        .unwrap_or_default();
    Ok(SmokeReport {
        frames,
        studios_visited: studios.len(),
        distinct_hashes: hashes.len(),
        core_copies: app.workspace.context.core_copies,
        last_uri,
    })
}

/// Opens the interactive visible `1280 x 720` Broadsword Studio desktop window.
pub fn run_interactive() -> Result<(), String> {
    let mut window = Win32Window::open(
        "Broadsword Studio",
        VIEWPORT_WIDTH,
        VIEWPORT_HEIGHT,
        Placement::Normal,
    )?;
    let mut app = DesktopStudioApp::new();
    let _ = app.run_active_preset()?;

    while window.is_open() {
        for ev in window.pump() {
            if !app.handle_event(ev)? {
                return Ok(());
            }
        }
        let _ = app.step_and_render()?;
        window.present(app.framebuffer())?;
        std::thread::sleep(Duration::from_millis(16));
    }
    Ok(())
}
