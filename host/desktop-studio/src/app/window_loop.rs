//! Smoke and interactive window loops, contained UI failures, recovery before a
//! fatal exit, and the play-in-editor chimes the loop plays.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use foundation::trace;
use window_input::latency::{Clock, LatencyRecorder, QpcClock};

use crate::modes_ui::resolve_scratch_file;
use crate::session::LatencyCsvLogger;
use crate::studio_audio::StudioAudioOut;
use crate::studio_shell::StudioId;
use crate::viewport::{
    AdaptiveVizMode, STUDIO_ORDER, VIEWPORT_HEIGHT, VIEWPORT_RECT, VIEWPORT_WIDTH,
};
use crate::win32_host::{HostEvent, Placement, Win32Window};
use crate::{DesktopStudioApp, ZOOM_MAX, session, win32_host};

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
fn follow_project_recovery(
    app: &mut DesktopStudioApp,
    recovery: &mut Option<session::recovery::Recovery>,
) {
    let current = app.project_path();
    if recovery.as_ref().map(|r| r.project()) == current.as_deref() {
        return;
    }
    if let Some(r) = recovery
        && let Err(message) = r.retire()
    {
        app.mode_status = format!("Recovery failed  /  {message}");
    }
    *recovery = current.as_deref().map(session::recovery::Recovery::new);
    if let Some(copy) = recovery.as_ref().and_then(|r| r.previous()) {
        app.mode_status = format!(
            "Recovery available. Open with --session \"{}\"",
            copy.display()
        );
    }
}

/// Runs after every window event. New, Open and Save As switch the recovery
/// copy at once, so a Close later in the same batch never acts on the
/// previous project. The window closes only when nothing is unsaved or the
/// user chose Discard: either way the project file stays as it is on disk
/// and only our own recovery copy is removed.
pub(crate) fn recovery_after_event(
    app: &mut DesktopStudioApp,
    recovery: &mut Option<session::recovery::Recovery>,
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
    pub fn recover_before_fatal(
        &self,
        recovery: Option<&mut session::recovery::Recovery>,
        error: String,
    ) -> String {
        const UNTITLED: &str = "studio-untitled.bssession";
        use session::recovery::Recovery;
        let checkpoint = |r: &mut Recovery| -> Result<PathBuf, String> {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                r.checkpoint(self)?;
                r.path()
                    .map(Path::to_path_buf)
                    .ok_or_else(|| "missing recovery copy".to_string())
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
            std::env::temp_dir().join(UNTITLED),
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
            Some(copy) => format!(
                "{error}. Open the recovery copy with --session \"{}\"",
                copy.display()
            ),
            None => format!("{error}. Recovery also failed: {}", failures.join("; ")),
        }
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
        app.material_panel.beside(path);
        // A missing --session file names the project that Save creates.
        if app.project_path().is_none() {
            app.set_project_target(path);
        }
    }
    // Startup content (the demo dab, CLI imports) is the clean baseline.
    app.mark_startup_baseline();
    let mut recovery = app
        .project_path()
        .map(|p| session::recovery::Recovery::new(&p));
    if let Some(copy) = recovery.as_ref().and_then(|r| r.previous()) {
        app.mode_status = format!(
            "Recovery available. Open with --session \"{}\"",
            copy.display()
        );
        eprintln!("{}", app.mode_status);
    }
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

    // Always dispatch close requests, including those arriving during present.
    loop {
        let dialog = app.confirming_close() || app.project_prompt_active();
        window.set_text_capture(dialog || app.is_dev_text_editing() || app.showing_notebook());
        let mut painted = Vec::new();
        let events = app.trail_events(&mut window);
        let input = !events.is_empty();
        handled_inputs += events.len() as u64;
        for ev in events {
            let (keep_running, dab) = app.handle_window_event(ev, window.clock());
            if ev == HostEvent::Close && keep_running {
                window.cancel_close();
            }
            if let Some(dab) = dab {
                painted.push(dab);
            }
            if let Err(message) = recovery_after_event(&mut app, &mut recovery, keep_running) {
                app.show_ui_error("Recovery failed", &message);
            }
            if !keep_running {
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
        }
        if let Some(r) = &mut recovery
            && let Err(message) = r.update(&app, std::time::Instant::now(), input)
        {
            app.mode_status = format!("Recovery failed  /  {message}");
        }
        app.monitor_trail(&window, &mut trail_stream);
        if let Err(error) = app.step_and_render() {
            let _ = app.flush_pending_paint();
            return Err(app.recover_before_fatal(recovery.as_mut(), error));
        }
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
            let _ = app.flush_pending_paint();
            return Err(app.recover_before_fatal(recovery.as_mut(), error));
        }
        presented_frames += 1;
        let present_us = window.clock().now_us();
        for dab in painted {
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
    use window_input::latency::FakeClock;

    use super::*;

    const INTERVAL_US: u64 = 16_000;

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
