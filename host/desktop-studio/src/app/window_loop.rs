//! Smoke and interactive window loops, contained UI failures, recovery before a
//! fatal exit, and the play-in-editor chimes the loop plays.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use foundation::trace;
use window_input::latency::{Clock, LatencyRecorder, QpcClock};

use crate::modes_ui::resolve_scratch_file;
use crate::session::{LatencyCsvLogger, recovery::Recovery};
use crate::studio_audio::StudioAudioOut;
use crate::studio_shell::StudioId;
use crate::viewport::{
    AdaptiveVizMode, STUDIO_ORDER, VIEWPORT_HEIGHT, VIEWPORT_RECT, VIEWPORT_WIDTH,
};
use crate::win32_host::{HostEvent, Placement, Win32Window};
use crate::{DesktopStudioApp, ZOOM_MAX, win32_host};

mod ingress;

/// Target spacing between interactive frames.
const FRAME_INTERVAL_US: u64 = 16_000;

/// Paces frames against absolute deadlines, so frame work and late wake-ups
/// come out of the next sleep instead of accumulating as drift.
struct FramePacer {
    interval_us: u64,
    deadline_us: u64,
}

impl FramePacer {
    /// The first frame is due one interval from now.
    fn new(clock: &impl Clock, interval_us: u64) -> Self {
        Self {
            interval_us,
            deadline_us: clock.now_us().saturating_add(interval_us),
        }
    }

    /// Call once per finished frame. Returns how long to sleep until the
    /// frame's deadline and schedules the next one. A frame that overran drops
    /// the missed deadlines and restarts the schedule from now, so no burst of
    /// unpaced catch-up frames follows.
    fn finish_frame(&mut self, clock: &impl Clock) -> Duration {
        let now_us = clock.now_us();
        let (sleep_us, base_us) = match self.deadline_us.checked_sub(now_us) {
            Some(remaining_us) => (remaining_us, self.deadline_us),
            None => (0, now_us),
        };
        self.deadline_us = base_us.saturating_add(self.interval_us);
        Duration::from_micros(sleep_us)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SmokeReport {
    pub frames: usize,
    pub studios_visited: usize,
    pub distinct_hashes: usize,
    pub core_copies: usize,
    pub adaptive_source_tris: usize,
    pub max_far_voxels: usize,
    pub sculpt_refits: u64,
    pub gpu_active: bool,
    pub window_backend: String,
    pub presenter_mode: String,
    pub presenter_adapter: String,
    pub ui_composite_us: u64,
    pub frame_p50_us: u64,
    pub frame_p95_us: u64,
    pub frame_p99_us: u64,
    pub last_uri: String,
}

/// Runs an off-screen Win32 window smoke session cycling through all 9 studios
/// while exercising GPU VisBuffer rendering, `U` CPU/GPU toggling, live terrain
/// sculpting (`apply_sculpt_brush`), and `camera_zoom` (near -> mid -> far).
pub fn run_smoke_session(frames: usize, corrupt: bool) -> Result<SmokeReport, String> {
    run_smoke_session_with_options(None, None, None, false, frames, corrupt)
}

/// Runs a headless or Win32 smoke session with optional packaged `.bslevel`, `.glb`, `.bssession`, and `--play`.
pub fn run_smoke_session_with_options(
    level_path: Option<&Path>,
    glb_path: Option<&Path>,
    session_path: Option<&Path>,
    start_playtest: bool,
    frames: usize,
    corrupt: bool,
) -> Result<SmokeReport, String> {
    if frames == 0 {
        return Err("smoke session requires frames >= 1".to_string());
    }
    let custom_scene =
        level_path.is_some() || glb_path.is_some() || session_path.is_some() || start_playtest;
    let smoke_placement = if cfg!(target_os = "linux") {
        Placement::Headless
    } else {
        Placement::OffScreen
    };
    let mut window = Win32Window::open(
        "Broadsword Studio (Smoke)",
        VIEWPORT_WIDTH,
        VIEWPORT_HEIGHT,
        smoke_placement,
    )?;
    let mut app = DesktopStudioApp::with_corrupt(corrupt);
    let mut hashes = BTreeSet::new();
    let mut studios = BTreeSet::new();
    let mut max_far_voxels = 0usize;
    let frame_clock = QpcClock::new();
    let mut frame_recorder = LatencyRecorder::new();
    let mut ui_recorder = LatencyRecorder::new();
    let viz_cycle = [
        AdaptiveVizMode::LitGi,
        AdaptiveVizMode::ClusterIds,
        AdaptiveVizMode::VoxelFarField,
    ];

    if !corrupt && custom_scene {
        if let Some(p) = session_path {
            let _ = app.load_session_from_path(p)?;
        }
        if let Some(p) = level_path {
            let _ = app.load_level_from_path(p)?;
        }
        if let Some(p) = glb_path {
            let _ = app.load_glb_from_path(p)?;
        }
        if start_playtest {
            let _ = app.toggle_playtest();
        }
    }

    // Exercise live interactive sculpt + partial dirty-cluster GPU upload with pixel-change check.
    if !corrupt && !custom_scene {
        app.paused = true;
        app.camera_zoom = 0.65;
        let _ = app.run_active_preset()?;
        let _ = app.step_and_render()?;
        let pre_vp: Vec<u32> = {
            let fb = app.framebuffer();
            let w = fb.width();
            let px = fb.pixels();
            let (vx, vy, vw, vh) = (
                VIEWPORT_RECT.0 as usize,
                VIEWPORT_RECT.1 as usize,
                VIEWPORT_RECT.2 as usize,
                (VIEWPORT_RECT.3 - 36).max(1) as usize,
            );
            (vy..vy + vh)
                .flat_map(|row| px[row * w + vx..row * w + vx + vw].iter().copied())
                .collect()
        };
        assert!(app.handle_event(HostEvent::ToggleSculptMode)?);
        if !app.sculpt_mode {
            return Err("S key toggle did not enable sculpt_mode".to_string());
        }
        if !app.apply_sculpt_brush(0.5, 0.5, true) {
            return Err("sculpt brush failed to intersect terrain center".to_string());
        }
        let _ = app.step_and_render()?;
        let changed_vp = {
            let fb = app.framebuffer();
            let w = fb.width();
            let px = fb.pixels();
            let (vx, vy, vw, vh) = (
                VIEWPORT_RECT.0 as usize,
                VIEWPORT_RECT.1 as usize,
                VIEWPORT_RECT.2 as usize,
                (VIEWPORT_RECT.3 - 36).max(1) as usize,
            );
            (vy..vy + vh)
                .flat_map(|row| px[row * w + vx..row * w + vx + vw].iter().copied())
                .zip(pre_vp.iter().copied())
                .filter(|(a, b)| a != b)
                .count()
        };
        if changed_vp < 50 {
            return Err(format!(
                "sculpt brush refit did not visibly change 3D viewport pixels (changed={changed_vp})"
            ));
        }
        assert!(app.handle_event(HostEvent::ToggleSculptMode)?);
        app.paused = false;
    }

    for i in 0..frames {
        for ev in window.pump() {
            if !app.handle_event(ev)? {
                return Err("smoke window closed prematurely".to_string());
            }
        }
        if (i == 1 || i == 2) && app.gpu_vis.is_some() && !custom_scene {
            // Frame 1: Toggle U -> CPU fallback; Frame 2: Toggle U -> back to GPU VisBuffer.
            let _ = app.handle_event(HostEvent::ToggleGpuVisBuffer)?;
        }

        if custom_scene {
            let t0 = frame_clock.now_us();
            if start_playtest {
                let _ = app.step_playtest(0.35, 0.0, 1.0 / 60.0);
            }
            let hash = trace::scope("smoke_frame", || app.step_and_render())?;
            window.present(app.framebuffer())?;
            let t1 = frame_clock.now_us();
            frame_recorder.record(t0, t1);
            let ui_us = (app.last_ui_composite_ms() * 1000.0).round().max(0.0) as u64;
            ui_recorder.record(0, ui_us);
            hashes.insert(hash);
            studios.insert(app.active_studio);
            max_far_voxels = max_far_voxels.max(app.last_cut.voxel_bricks.len());
            continue;
        }

        let studio = STUDIO_ORDER[i % STUDIO_ORDER.len()];
        app.select_studio(studio);
        let t = if frames > 1 {
            i as f32 / (frames - 1) as f32
        } else {
            0.0
        };
        app.camera_zoom = 0.6_f32 * (ZOOM_MAX / 0.6_f32).powf(t);
        app.adaptive_viz = viz_cycle[i % viz_cycle.len()];

        let t0 = frame_clock.now_us();
        let outcome = app.run_active_preset()?;
        if outcome.studio != studio {
            return Err(format!(
                "workflow studio mismatch: got {:?}, expected {:?}",
                outcome.studio, studio
            ));
        }
        let hash = trace::scope("smoke_frame", || app.step_and_render())?;
        window.present(app.framebuffer())?;
        let t1 = frame_clock.now_us();
        frame_recorder.record(t0, t1);
        let ui_us = (app.last_ui_composite_ms() * 1000.0).round().max(0.0) as u64;
        ui_recorder.record(0, ui_us);
        hashes.insert(hash);
        studios.insert(studio);
        max_far_voxels = max_far_voxels.max(app.last_cut.voxel_bricks.len());
    }

    if !custom_scene && app.sculpt_refit_count == 0 {
        return Err("expected sculpt_refit_count > 0 after smoke session".to_string());
    }
    app.verify_invariants()?;
    let last_uri = app
        .last_outcome
        .as_ref()
        .map(|o| o.artifact_uri.clone())
        .unwrap_or_default();
    let frame_summary = frame_recorder.summary();
    let frame_p95_us = {
        let mut sorted = frame_recorder.samples().to_vec();
        if sorted.is_empty() {
            0
        } else {
            sorted.sort_unstable();
            let idx = (sorted.len() - 1) * 95 / 100;
            sorted[idx]
        }
    };
    let ui_composite_us = ui_recorder.summary().map(|s| s.p50_us).unwrap_or(0);
    Ok(SmokeReport {
        frames,
        studios_visited: studios.len(),
        distinct_hashes: hashes.len(),
        core_copies: app.workspace.context.core_copies,
        adaptive_source_tris: app.mutable_grid.dag.source_tri_count,
        max_far_voxels,
        sculpt_refits: app.sculpt_refit_count,
        gpu_active: app.use_gpu_visbuffer,
        window_backend: window.backend_name().to_string(),
        presenter_mode: window.presenter_mode().as_str().to_string(),
        presenter_adapter: window
            .presenter_adapter_name()
            .unwrap_or(match window.presenter_mode() {
                win32_host::PresenterMode::GdiFallback => "gdi-stretchdibits",
                other => other.as_str(),
            })
            .to_string(),
        ui_composite_us,
        frame_p50_us: frame_summary.map(|s| s.p50_us).unwrap_or(0),
        frame_p95_us,
        frame_p99_us: frame_summary.map(|s| s.p99_us).unwrap_or(0),
        last_uri,
    })
}

/// Opens the interactive visible `1280 x 720` Broadsword Studio desktop window.
pub fn run_interactive() -> Result<(), String> {
    run_interactive_with_args(None, None)
}

/// Opens the interactive `1280 x 720` Broadsword Studio window, optionally preloading a `.bslevel`.
pub fn run_interactive_with_level(level_path: Option<&Path>) -> Result<(), String> {
    run_interactive_with_args(level_path, None)
}

/// Opens the interactive `1280 x 720` Broadsword Studio window, optionally preloading a `.bslevel` and/or `.obj`.
pub fn run_interactive_with_args(
    level_path: Option<&Path>,
    obj_path: Option<&Path>,
) -> Result<(), String> {
    run_interactive_with_options(level_path, obj_path, None, false)
}

/// Recovery copies follow the current project through New, Open and Save As.
fn follow_project_recovery(app: &mut DesktopStudioApp, recovery: &mut Option<Recovery>) {
    let current = app.project_path();
    if recovery.as_ref().map(|r| r.project()) == current.as_deref() {
        return;
    }
    if let Some(r) = recovery
        && let Err(message) = r.retire()
    {
        app.mode_status = format!("Recovery failed  /  {message}");
    }
    *recovery = current.as_deref().map(|path| Recovery::watching(path, app));
    if let Some((copy, older)) = recovery.as_ref().and_then(Recovery::previous_copies) {
        app.mode_status = format!(
            "Recovery available. Open with --session \"{}\"",
            copy.display()
        );
        if let Some(path) = older {
            app.mode_status.push_str(&format!(
                ". Older copy with imported mesh at \"{}\"",
                path.display()
            ));
        }
        eprintln!("{}", app.mode_status);
    }
}

fn step_with_recovery(
    app: &mut DesktopStudioApp,
    recovery: &mut Option<Recovery>,
    input: bool,
    playback: Option<(&mut crate::media_workspace::MediaPlayback, Duration)>,
) -> Result<(), String> {
    // A browser result can install a project after the last window event.
    follow_project_recovery(app, recovery);
    let session = app.session_identity.clone();
    let rendered = match playback {
        Some((player, now)) => app.step_and_render_interactive(player, now),
        None => app.step_and_render(),
    };
    if session != app.session_identity {
        follow_project_recovery(app, recovery);
    }
    if let Err(error) = rendered {
        return Err(app.recover_failed_frame(recovery.as_mut(), error));
    }
    checkpoint_after_frame(app, recovery.as_mut(), Instant::now(), input);
    Ok(())
}

/// Both completion drains and any paint commit must precede the revision
/// sample. A ready worker still awaiting publication has no durable result.
fn checkpoint_after_frame(
    app: &mut DesktopStudioApp,
    recovery: Option<&mut Recovery>,
    now: Instant,
    input: bool,
) {
    let Some(recovery) = recovery else { return };
    match recovery.update_after_frame(app, now, input) {
        Ok(None) => {}
        Ok(Some(notice)) => app.mode_status = format!("Recovery warning  /  {notice}"),
        Err(message) => app.mode_status = format!("Recovery failed  /  {message}"),
    }
}

/// Runs after every window event. New, Open and Save As switch the recovery
/// copy at once, so a Close later in the same batch never acts on the
/// previous project. The window closes only when nothing is unsaved or the
/// user chose Discard: either way the project file stays as it is on disk
/// and only our own recovery copy is removed.
pub(crate) fn recovery_after_event(
    app: &mut DesktopStudioApp,
    recovery: &mut Option<Recovery>,
    keep_running: bool,
) -> Result<(), String> {
    follow_project_recovery(app, recovery);
    if !keep_running && let Some(r) = recovery {
        r.retire()?;
    }
    Ok(())
}

impl DesktopStudioApp {
    /// Show a contained failure in the status line and on stderr. A failure
    /// that repeats on every event is printed once.
    pub(crate) fn show_ui_error(&mut self, what: &str, message: &str) {
        let status = format!("{what}: {message}");
        if self.mode_status != status {
            eprintln!("broadsword_studio: {status}");
            self.mode_status = status;
        }
    }

    /// The latency trace is a diagnostic. Losing it must not close the window.
    fn log_latency(
        &mut self,
        logger: &mut Option<LatencyCsvLogger>,
        write: impl FnOnce(&mut LatencyCsvLogger, u64) -> Result<(), String>,
    ) {
        if let Some(log) = logger
            && let Err(message) = write(log, self.input_latency_samples)
        {
            *logger = None;
            self.show_ui_error("Latency log stopped", &message);
        }
    }

    /// The window is about to exit on a render or present failure. Write a
    /// recovery copy first and return `error` with the outcome appended.
    /// An untitled project, or one whose folder cannot be written, is copied
    /// to the scratch folder, then to the system temp folder. A failing or
    /// panicking copy never hides `error`.
    pub fn recover_before_fatal(&self, recovery: Option<&mut Recovery>, error: String) -> String {
        const UNTITLED: &str = "studio-untitled.bssession";
        let checkpoint = |r: &mut Recovery| -> Result<(PathBuf, Option<String>), String> {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                r.checkpoint(self)?;
                let path = r
                    .path()
                    .map(Path::to_path_buf)
                    .ok_or_else(|| "missing recovery copy".to_string())?;
                Ok((path, r.omission_warning()))
            }))
            .unwrap_or_else(|_| Err("the recovery writer panicked".into()))
        };
        let mut failures = Vec::new();
        let mut result = None;
        if let Some(r) = recovery {
            match checkpoint(r) {
                Ok(path) => result = Some(path),
                Err(message) => failures.push(message),
            }
        }
        for project in [
            resolve_scratch_file(UNTITLED),
            crate::session::storage::real_path(&std::env::temp_dir().join(UNTITLED)),
        ] {
            if result.is_some() {
                break;
            }
            match checkpoint(&mut Recovery::new(&project)) {
                Ok(path) => result = Some(path),
                Err(message) => failures.push(message),
            }
        }
        match result {
            Some((copy, warning)) => {
                let mut message =
                    format!("{error}. {}", crate::session::recovery::open_copy(&copy));
                if let Some(notice) = warning {
                    message.push_str(". ");
                    message.push_str(&notice);
                }
                message
            }
            None => self.report_failed_recovery(format!(
                "{error}. Recovery also failed: {}",
                failures.join("; ")
            )),
        }
    }

    fn recover_failed_frame(
        &mut self,
        recovery: Option<&mut Recovery>,
        mut error: String,
    ) -> String {
        if let Err(message) = self.flush_pending_paint() {
            error.push_str(&format!(". Paint commit failed: {message}"));
        }
        self.recover_before_fatal(recovery, error)
    }
}

/// Opens the interactive `1280 x 720` Broadsword Studio window with optional `.bslevel`, `.obj`, `.glb`, and auto-PIE `--play`.
pub fn run_interactive_with_options(
    level_path: Option<&Path>,
    obj_path: Option<&Path>,
    glb_path: Option<&Path>,
    start_playtest: bool,
) -> Result<(), String> {
    run_interactive_with_cli(level_path, obj_path, glb_path, None, None, start_playtest)
}

/// Opens the interactive `1280 x 720` Broadsword Studio window with full CLI asset, session, and latency CSV options.
pub fn run_interactive_with_cli(
    level_path: Option<&Path>,
    obj_path: Option<&Path>,
    glb_path: Option<&Path>,
    session_path: Option<&Path>,
    latency_csv_path: Option<&Path>,
    start_playtest: bool,
) -> Result<(), String> {
    run_window(WindowOptions {
        level_path,
        obj_path,
        glb_path,
        session_path,
        latency_csv_path,
        start_playtest,
        ..Default::default()
    })
}

/// Like [`run_interactive_with_cli`], and additionally live-syncs `assets_dir` (S05). With
/// `None`, `./.broadsword-assets` is watched when it exists.
pub fn run_interactive_with_assets(
    level_path: Option<&Path>,
    obj_path: Option<&Path>,
    glb_path: Option<&Path>,
    session_path: Option<&Path>,
    latency_csv_path: Option<&Path>,
    start_playtest: bool,
    assets_dir: Option<&Path>,
) -> Result<(), String> {
    run_window(WindowOptions {
        level_path,
        obj_path,
        glb_path,
        session_path,
        latency_csv_path,
        start_playtest,
        assets_dir,
        ..Default::default()
    })
}

/// Opens the selected files for review. Execution requires an explicit panel click.
pub fn run_rust_debug(program: &Path, source: &Path) -> Result<(), String> {
    run_window(WindowOptions {
        debug: Some((program, source)),
        ..Default::default()
    })
}

/// Start a CPU-only offline mix without opening an audio device.
pub fn run_offline_mix(path: &Path) -> Result<(), String> {
    run_offline(Offline::Mix(path))
}

/// Open a trusted local film cut before creating the window. No live audio device.
pub fn run_offline_cut(dir: &Path) -> Result<(), String> {
    run_offline(Offline::Cut(dir))
}

/// Execute the explicit local Matrix Lang document before opening the Sim panel.
pub fn run_notebook(path: &Path) -> Result<(), String> {
    run_offline(Offline::Notebook(path))
}

pub fn run_trails(dir: &Path) -> Result<(), String> {
    run_offline(Offline::Trails(dir))
}

#[derive(Clone, Copy)]
enum Offline<'a> {
    Trails(&'a Path),
    Notebook(&'a Path),
    Mix(&'a Path),
    Cut(&'a Path),
}

fn run_offline(file: Offline<'_>) -> Result<(), String> {
    run_window(WindowOptions {
        offline: Some(file),
        ..Default::default()
    })
}

#[derive(Default)]
struct WindowOptions<'a> {
    level_path: Option<&'a Path>,
    obj_path: Option<&'a Path>,
    glb_path: Option<&'a Path>,
    session_path: Option<&'a Path>,
    latency_csv_path: Option<&'a Path>,
    start_playtest: bool,
    debug: Option<(&'a Path, &'a Path)>,
    offline: Option<Offline<'a>>,
    assets_dir: Option<&'a Path>,
}

fn run_window(options: WindowOptions<'_>) -> Result<(), String> {
    with_window_cleanup(|lifetime| run_window_session(options, lifetime))
}

/// Close the window and drop the app first so queued work is discarded and
/// current workers see cancellation. A native write may return later. Keep
/// the process alive until all window-owned pools have released their staging,
/// including workers still retiring from a previous project. No owner-thread
/// callbacks are run during shutdown.
fn with_window_cleanup(
    run: impl FnOnce(crate::background_jobs::WindowLifetime) -> Result<(), String>,
) -> Result<(), String> {
    let (lifetime, drained) = std::sync::mpsc::channel();
    let result = run(lifetime);
    let _ = drained.recv(); // The channel carries no values, only disconnection.
    result
}

fn run_window_session(
    options: WindowOptions<'_>,
    lifetime: crate::background_jobs::WindowLifetime,
) -> Result<(), String> {
    let WindowOptions {
        level_path,
        obj_path,
        glb_path,
        session_path,
        latency_csv_path,
        start_playtest,
        debug,
        offline,
        assets_dir,
    } = options;
    let mut app = if let Some(file) = offline {
        let mut app = DesktopStudioApp::new_cpu_preview();
        match file {
            Offline::Trails(dir) => app.open_trail_folder(dir)?,
            Offline::Notebook(path) => {
                app.select_studio(StudioId::SimAnalysis);
                app.open_notebook(path)?;
            }
            Offline::Mix(path) => {
                app.select_studio(StudioId::Audio);
                app.open_mix(path)?;
            }
            Offline::Cut(dir) => {
                app.select_studio(StudioId::Media);
                app.open_cut(dir)?;
            }
        }
        app
    } else {
        DesktopStudioApp::new()
    };
    app.bg_pool.attach_window(lifetime);
    let mut window = Win32Window::open(
        "Broadsword Studio",
        VIEWPORT_WIDTH,
        VIEWPORT_HEIGHT,
        Placement::Normal,
    )?;
    eprintln!(
        "broadsword_studio: window={} presenter_mode={} adapter=\"{}\" present_mode={} size={}x{}",
        window.backend_name(),
        window.presenter_mode().as_str(),
        window
            .presenter_adapter_name()
            .unwrap_or(window.presenter_mode().as_str()),
        window.presenter_present_mode_name().unwrap_or("none"),
        VIEWPORT_WIDTH,
        VIEWPORT_HEIGHT
    );
    if let Some(p) = session_path
        && p.is_file()
    {
        let _ = app.load_session_from_path(p)?;
    }
    if let Some(p) = level_path {
        let _ = app.load_level_from_path(p)?;
    }
    if let Some(p) = obj_path {
        app.load_obj_from_path(p)?;
    }
    if let Some(p) = glb_path {
        let _ = app.load_glb_from_path(p)?;
    }
    if start_playtest {
        let _ = app.toggle_playtest();
    }
    if let Some((program, source)) = debug {
        app.prepare_rust_debug(program, source)?;
    } else if offline.is_none() {
        app.run_startup_preset()?;
        if let Some(dir) = app.attach_assets_dir(assets_dir)? {
            eprintln!("broadsword_studio: watching assets {}", dir.display());
        }
    }
    if let Some(path) = session_path {
        // A loaded session already holds its real path. Do not resolve again.
        let path = &app.project_path().unwrap_or_else(|| app.named_path(path));
        app.material_panel.beside(path);
        // A missing --session file names the project that Save creates.
        if app.project_path().is_none() {
            app.set_project_target(path);
        }
    }
    // Startup content (the demo dab, CLI imports) is the clean baseline.
    app.mark_startup_baseline();
    let mut recovery = None;
    follow_project_recovery(&mut app, &mut recovery);
    let mut latency_logger = latency_csv_path
        .map(LatencyCsvLogger::create_trace)
        .transpose()?;
    let mut audio_out = if offline.is_none() {
        StudioAudioOut::try_open(22_050, 2).ok()
    } else {
        None
    };
    let mut trail_stream = None;
    let mut last_audio_step: Option<usize> = None;
    let mut presented_frames: u64 = 0;
    let mut handled_inputs: u64 = 0;
    let mut pacer = FramePacer::new(window.clock(), FRAME_INTERVAL_US);
    let mut player = offline
        .is_none()
        .then(crate::media_workspace::MediaPlayback::with_output);

    // Always dispatch close requests, including those arriving during present.
    loop {
        let input = ingress::pump(&mut app, &mut window, &mut recovery);
        handled_inputs += input.received;
        if !input.keep_running {
            eprintln!(
                "broadsword_studio: closed window={} presenter_mode={} adapter=\"{}\" frames={} skipped_frames={} input_events={}",
                window.backend_name(),
                window.presenter_mode().as_str(),
                window
                    .presenter_adapter_name()
                    .unwrap_or(window.presenter_mode().as_str()),
                presented_frames,
                window.presenter_skipped_frames(),
                handled_inputs,
            );
            return Ok(());
        }
        app.monitor_trail(&window, &mut trail_stream);
        let now = Duration::from_micros(window.clock().now_us());
        step_with_recovery(
            &mut app,
            &mut recovery,
            input.received != 0,
            player.as_mut().map(|player| (player, now)),
        )?;
        if let Some(kind) = app.pie_audio_trigger.take()
            && let Some(ref mut ao) = audio_out
        {
            let pcm = synthesize_pie_chime_stereo_pcm16(kind, 22_050);
            let _ = ao.write_pcm16(&pcm);
        }
        if app.workspace.interactive.audio.playing {
            let cur = app.workspace.interactive.audio.playhead_step;
            if last_audio_step != Some(cur) {
                last_audio_step = Some(cur);
                if let Some(ref mut ao) = audio_out {
                    let pcm = app
                        .workspace
                        .interactive
                        .audio
                        .synthesize_step_stereo_pcm16(cur, 22_050);
                    let _ = ao.write_pcm16(&pcm);
                }
            }
        } else {
            last_audio_step = None;
        }
        if let Err(error) = window.present(app.framebuffer()) {
            return Err(app.recover_failed_frame(recovery.as_mut(), error));
        }
        presented_frames += 1;
        let present_us = window.clock().now_us();
        for dab in input.painted {
            // A device timestamp ahead of the window clock has no latency to report.
            if dab.sample.t0_us > dab.painted_us || dab.painted_us > present_us {
                continue;
            }
            app.record_input_latency_ms((present_us - dab.sample.t0_us) as f32 / 1000.0);
            app.log_latency(&mut latency_logger, |logger, index| {
                logger.log_painted(index, dab, present_us)
            });
        }
        if let Some(ms) = window.take_last_present_latency_ms() {
            app.record_input_latency_ms(ms);
            app.log_latency(&mut latency_logger, |logger, index| {
                logger.log_sample(index, ms, 1.0, false)
            });
        }
        std::thread::sleep(pacer.finish_frame(window.clock()));
    }
}

/// Synthesizes a stereo interleaved crystal pickup chime (`kind == 1`) or victory triad (`kind == 2`).
pub fn synthesize_pie_chime_stereo_pcm16(kind: u8, sample_rate: u32) -> Vec<i16> {
    let mono = synthesize_pie_chime_pcm16(kind, sample_rate);
    let mut stereo = Vec::with_capacity(mono.len() * 2);
    for (idx, s) in mono.into_iter().enumerate() {
        let v = f32::from(s);
        let l = (v * if kind >= 2 { 0.86 } else { 0.92 }).round() as i16;
        let r = (v * if kind >= 2 || idx % 2 == 0 {
            0.92
        } else {
            0.82
        })
        .round() as i16;
        stereo.push(l);
        stereo.push(r);
    }
    stereo
}

/// Synthesizes a crystal pickup chime (`kind == 1`) or victory triad (`kind == 2`) for Studio PIE.
pub fn synthesize_pie_chime_pcm16(kind: u8, sample_rate: u32) -> Vec<i16> {
    if sample_rate == 0 {
        return Vec::new();
    }
    let dur = if kind >= 2 { 0.36_f32 } else { 0.22_f32 };
    let count = (dur * sample_rate as f32).round() as usize;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let t = i as f32 / sample_rate as f32;
        let progress = t / dur;
        let env = (1.0 - progress).powi(2);
        let freq = if kind >= 2 {
            if progress < 0.33 {
                523.25
            } else if progress < 0.66 {
                659.25
            } else {
                783.99
            }
        } else {
            880.0 * (1.0 + 0.35 * progress)
        };
        let s = (std::f32::consts::TAU * freq * t).sin() * env * 0.45;
        out.push((s * i16::MAX as f32).round() as i16);
    }
    out
}

#[cfg(test)]
mod tests {
    use std::fs;
    use window_input::latency::FakeClock;

    use super::*;

    const INTERVAL_US: u64 = 16_000;

    #[test]
    fn window_exit_waits_for_current_and_retiring_staging() {
        use crate::background_actions::StagingDir;
        use std::process::Command;
        use std::sync::mpsc;

        // A real child must not exit between the window closing and a native
        // writer returning. Exercise a worker from either side of New Project.
        const ROOT: &str = "FORGE_WINDOW_CLOSE_PROBE_DIR";
        if let Some(root) = std::env::var_os(ROOT) {
            let root = PathBuf::from(root);
            let retiring = root.ends_with("retiring");
            let result = with_window_cleanup(|lifetime| {
                let mut app = DesktopStudioApp::new_cpu_preview();
                app.bg_pool.attach_window(lifetime);
                if !retiring {
                    app.new_project().unwrap();
                }
                let (ready, started) = mpsc::channel();
                let dir = root.clone();
                app.bg_pool
                    .spawn_job("final write", move |ctx| {
                        let stage = StagingDir::create(dir.join("stage")).unwrap();
                        fs::write(stage.file("first"), b"in progress").unwrap();
                        ready.send(()).unwrap();
                        let deadline = Instant::now() + Duration::from_secs(90);
                        while !dir.join("release").exists() {
                            assert!(Instant::now() < deadline, "parent did not release write");
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        assert!(ctx.is_cancelled());
                        fs::write(stage.file("last"), b"complete").unwrap();
                        drop(stage);
                        fs::write(dir.join("clean"), b"cancelled").unwrap();
                        Ok("cancelled".into())
                    })
                    .unwrap();
                started.recv_timeout(Duration::from_secs(90)).unwrap();
                if retiring {
                    app.new_project().unwrap();
                }
                drop(app);
                fs::write(root.join("closed"), b"window closed").unwrap();
                if retiring {
                    Err("window error".into())
                } else {
                    Ok(())
                }
            });
            assert_eq!(result.err().as_deref(), retiring.then_some("window error"));
            assert_eq!(fs::read(root.join("clean")).unwrap(), b"cancelled");
            assert!(!root.join("stage").exists());
            return;
        }
        let parent = crate::scratch::create_dir(std::env::temp_dir(), "window-release");
        for project in ["current", "retiring"] {
            let root = parent.join(project);
            fs::create_dir(&root).unwrap();
            let mut child = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "app::window_loop::tests::window_exit_waits_for_current_and_retiring_staging",
                    "--nocapture",
                ])
                .env(ROOT, &root)
                .spawn()
                .unwrap();
            let deadline = Instant::now() + Duration::from_secs(90);
            while !root.join("closed").exists() {
                assert_eq!(
                    child.try_wait().unwrap(),
                    None,
                    "window exited before signalling closure"
                );
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("window did not close with the writer blocked");
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            let first = fs::read(root.join("stage/first"));
            fs::write(root.join("release"), b"finish the write").unwrap();
            assert!(child.wait().unwrap().success(), "{project}");
            assert_eq!(first.unwrap(), b"in progress");
            assert_eq!(fs::read(root.join("clean")).unwrap(), b"cancelled");
            assert!(!root.join("stage").exists());
        }
        fs::remove_dir_all(parent).unwrap();
    }

    #[test]
    fn checkpoint_follows_adoption_and_offers_the_earlier_mesh_after_omission() {
        use crate::background_actions::MeshFormat;

        let dir = crate::scratch::create_dir(std::env::temp_dir(), "frame-recovery");
        let project = dir.join("scene.bssession");
        let mesh = dir.join("part.obj");
        fs::write(&mesh, "v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n").unwrap();
        let mut app = DesktopStudioApp::new_cpu_preview();
        app.save_project_as(&project).unwrap();
        let original = fs::read(&project).unwrap();
        let mut recovery = None;
        let id = app.start_mesh_import(MeshFormat::Obj, &mesh).unwrap();
        assert!(app.bg_pool.take_job(id).unwrap().wait().succeeded);
        // Adoption on the first frame, without a prior input batch.
        step_with_recovery(&mut app, &mut recovery, false, None).unwrap();
        let mut writer = recovery.unwrap();
        let complete = writer.path().unwrap().to_owned();
        let preserved = fs::read(&complete).unwrap();
        assert!(
            crate::StudioSessionData::load_from_path(&complete)
                .unwrap()
                .studio_doc("imported_mesh")
                .is_some()
        );

        for i in 0..64 {
            app.set_project_doc(&format!("note{i}"), "first".into())
                .unwrap();
        }
        let due = Instant::now() + Duration::from_secs(3);
        checkpoint_after_frame(&mut app, Some(&mut writer), due, false);
        assert!(
            app.mode_status.contains("part.obj was not saved"),
            "{}",
            app.mode_status
        );
        assert!(app.mode_status.contains(&complete.display().to_string()));
        let partial = writer.path().unwrap().to_owned();
        assert_ne!(partial, complete);
        app.set_project_doc("note0", "second".into()).unwrap();
        let failed_save = writer.finish(&app).unwrap_err();
        assert!(
            failed_save.contains("part.obj was not saved"),
            "{failed_save}"
        );
        assert_eq!(writer.path().unwrap(), partial);
        assert_eq!(
            crate::StudioSessionData::load_from_path(&partial)
                .unwrap()
                .studio_doc("note0"),
            Some("second")
        );
        assert_eq!(fs::read(&project).unwrap(), original);
        assert_eq!(fs::read(&complete).unwrap(), preserved);

        // A fresh process has no knowledge of the previous writer's slots.
        // Ensure the newer copy remains first even on coarse file systems.
        fs::File::options()
            .write(true)
            .open(&complete)
            .unwrap()
            .set_modified(std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000))
            .unwrap();
        let mut next = DesktopStudioApp::new_cpu_preview();
        next.load_session_from_path(&project).unwrap();
        let mut discovered = None;
        follow_project_recovery(&mut next, &mut discovered);
        let status = &next.mode_status;
        assert!(status.contains(&partial.display().to_string()), "{status}");
        assert!(status.contains(&complete.display().to_string()), "{status}");
        assert_eq!(
            discovered.as_ref().unwrap().previous_copies(),
            Some((partial.clone(), Some(complete.clone())))
        );
        discovered.unwrap().retire().unwrap();
        assert_eq!(fs::read(&complete).unwrap(), preserved);
        assert!(partial.is_file());
        writer.retire().unwrap();
        assert!(!complete.exists() && !partial.exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn fatal_frame_flushes_a_pending_stroke_before_writing_the_rescue_copy() {
        let dir = crate::scratch::create_dir(std::env::temp_dir(), "fatal-paint");
        let project = dir.join("paint.bssession");
        let mut app = DesktopStudioApp::init_preview(true, false);
        app.select_studio(StudioId::ImageTexture);
        app.save_project_as(&project).unwrap();
        let saved = fs::read(&project).unwrap();
        app.execute_mode_ui_action(crate::modes_ui::ModeUiAction::ImagePaintStart {
            u: 0.3,
            v: 0.7,
        })
        .unwrap();
        assert!(app.workspace.interactive.paint.has_pending_commit());
        let mut recovery = None;
        let message = step_with_recovery(&mut app, &mut recovery, false, None).unwrap_err();
        let writer = recovery.unwrap();
        let copy = writer.path().unwrap();
        assert!(message.contains(&copy.display().to_string()), "{message}");
        assert!(!app.workspace.interactive.paint.has_pending_commit());
        let mut next = DesktopStudioApp::new_cpu_preview();
        next.load_session_from_path(copy).unwrap();
        assert_eq!(
            next.workspace.interactive.paint.pixels,
            app.workspace.interactive.paint.pixels
        );
        assert_eq!(fs::read(&project).unwrap(), saved);
        fs::remove_dir_all(dir).unwrap();
    }

    fn pacer_at(start_us: u64) -> (FakeClock, FramePacer) {
        let clock = FakeClock::new(start_us);
        let pacer = FramePacer::new(&clock, INTERVAL_US);
        (clock, pacer)
    }

    #[test]
    fn fast_frame_sleeps_until_the_deadline() {
        let (clock, mut pacer) = pacer_at(1_000);
        clock.advance(5_000);
        assert_eq!(pacer.finish_frame(&clock), Duration::from_micros(11_000));
        assert_eq!(pacer.deadline_us, 1_000 + 2 * INTERVAL_US);
    }

    #[test]
    fn exact_deadline_frame_does_not_sleep() {
        let (clock, mut pacer) = pacer_at(1_000);
        clock.advance(INTERVAL_US);
        assert_eq!(pacer.finish_frame(&clock), Duration::ZERO);
        assert_eq!(pacer.deadline_us, 1_000 + 2 * INTERVAL_US);
    }

    #[test]
    fn overruns_restart_the_schedule_without_debt() {
        // Barely late, one frame late and many frames late.
        for work_us in [INTERVAL_US + 1, 2 * INTERVAL_US, 10 * INTERVAL_US + 123] {
            let (clock, mut pacer) = pacer_at(1_000);
            clock.advance(work_us);
            assert_eq!(pacer.finish_frame(&clock), Duration::ZERO);
            assert_eq!(pacer.deadline_us, 1_000 + work_us + INTERVAL_US);

            // The next fast frame is paced again instead of catching up.
            clock.advance(4_000);
            assert_eq!(pacer.finish_frame(&clock), Duration::from_micros(12_000));
        }
    }

    #[test]
    fn nominal_frames_stay_phase_locked() {
        let start_us = 1_000;
        let late_wake_us = 250;
        let (clock, mut pacer) = pacer_at(start_us);
        for frame in 1..=1_000_u64 {
            // Uneven frame work, then a wake-up that is always slightly late.
            clock.advance(2_000 + frame % 7 * 900);
            let sleep = pacer.finish_frame(&clock);
            clock.advance(sleep.as_micros() as u64 + late_wake_us);
            // Lateness never adds up: frame N still wakes against N intervals.
            assert_eq!(
                clock.now_us(),
                start_us + frame * INTERVAL_US + late_wake_us
            );
        }
    }
}
