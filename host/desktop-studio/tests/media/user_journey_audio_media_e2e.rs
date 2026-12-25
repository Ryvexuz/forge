//! W21-B: Audio and Media user journey end to end — import WAV and footage,
//! edit, deliver, save and reopen.
//!
//! Every document change is driven only through window events (keyboard, mouse,
//! drawn buttons, file browser, command palette, F9 jobs panel) or MCP JSON-RPC
//! studio tools. No test installs or mutates a document through the Rust API;
//! Rust calls are used only to create input fixture files on disk and to read
//! observable results back.
//!
//! These tests require the staged LGPL FFmpeg libraries and binary
//! (`FORGE_NATIVE_ROOT`). Without them they fail instead of passing unchecked.

use crate::scratch;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use agent_api::mcp::json_obj;
use agent_api::{parse_json, to_json_canonical, JsonValue, PermissionScope};
use desktop_studio::agent_stdio::{AgentGrant, AgentStdioServer};
use desktop_studio::agent_studio_tools::{TOOL_OPEN_PROJECT, TOOL_RUN_VERB, TOOL_SAVE_PROJECT};
use desktop_studio::background_actions::BackgroundAction;
use desktop_studio::daw_io::BounceState;
use desktop_studio::file_browser::row_rect;
use desktop_studio::jobs_panel::{JobStatus, JobsPanelTab};
use desktop_studio::media_delivery::manifest_path_for;
use desktop_studio::media_import::FootageError;
use desktop_studio::modes_ui::{
    authoring_path_btn, document_buttons, jobs_panel_buttons, ModeUiFrame, UiRect, JOBS_VERIFY_BTN,
    MEDIA_CLIP_BTN, MEDIA_GAIN_INC_BTN, MEDIA_SPLIT_BTN, MEDIA_TRIM_DEC_BTN, PATH_BROWSE_BTN,
    RUN_ON_DOCUMENT_BTN,
};
use desktop_studio::path_requests::{AuthoringPathKind, PathKind, PathRequestKind};
use desktop_studio::studio_shell::StudioId;
use desktop_studio::viewport::{tab_rect, STUDIO_ORDER};
use desktop_studio::win32_host::{translate_key_down, HostEvent, HostKey};
use desktop_studio::DesktopStudioApp;
use mediaio::codec::{CodecRegistry, ColorMetadata, Rational, VideoCodec, VideoStreamConfig};
use mediaio::limits::DecodeLimits;
use mediaio::pipeline::MediaStreamWriter;
use mediaio::png::decode_png;
use mediaio::video::VideoFrame;
use mediaio::yuv::rgb_to_yuv_bt709_limited;
use window_input::latency::FakeClock;

const VK_BACKSPACE: usize = 0x08;
const VK_TAB: usize = 0x09;
const VK_ENTER: usize = 0x0D;
const VK_ESCAPE: usize = 0x1B;
const VK_F9: usize = 0x78;

const JOB_TIMEOUT: Duration = Duration::from_secs(120);

// Buttons drawn by the DAW v2 workspace (matching `daw_workspace.rs`).
const DAW_ADD_TAKE: UiRect = UiRect::new(32, 224, 134, 26);
const DAW_BOUNCE: UiRect = UiRect::new(32, 292, 134, 28);
const DAW_EXPORT: UiRect = UiRect::new(174, 492, 134, 26);
const DAW_TRACK_MUTE: UiRect = UiRect::new(32, 526, 134, 26);
const DAW_GAIN_UP: UiRect = UiRect::new(245, 526, 63, 26);

/// Distinct footage colours: first 2.0 s (`COLOR_A`) and 2.0 s..5.0 s (`COLOR_B`).
const COLOR_A: [u8; 3] = [200, 40, 160];
const COLOR_B: [u8; 3] = [40, 190, 210];

/// Stereo frequencies unique to the imported WAV fixture (440 Hz on left,
/// 554.37 Hz on right). Both the Media placeholder tone (mono 440 Hz on clip 3)
/// and the DAW demo drum take (mono 60 Hz) have identical left/right channels.
const TONE_LEFT_HZ: f64 = 440.0;
const TONE_RIGHT_HZ: f64 = 554.37;
const DAW_SAMPLE_RATE: u32 = 48_000;
const DEFAULT_MEDIA_AUDIO_GAIN_DB: f32 = -4.0;

/// Temporary folder removed on drop.
struct Dir(PathBuf);

impl Dir {
    fn new(label: &str) -> Self {
        Self(scratch::create_dir(std::env::temp_dir(), label))
    }

    fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Writes a 44.1 kHz stereo PCM16 WAV containing a clean 440 Hz / 554.37 Hz
/// stereo tone so DAW sample-rate conversion (44.1 kHz -> 48 kHz), loudness
/// metering, and bounce gain are exercised on real audio.
fn write_wav_44k1(path: &Path, seconds: usize, amplitude: i16) {
    let rate = 44_100_usize;
    let total_frames = seconds * rate;
    let mut samples = Vec::with_capacity(total_frames * 2);
    let amp = f64::from(amplitude);
    for i in 0..total_frames {
        let t = i as f64 / rate as f64;
        let l = (amp * (std::f64::consts::TAU * TONE_LEFT_HZ * t).sin()).round() as i16;
        let r = (amp * (std::f64::consts::TAU * TONE_RIGHT_HZ * t).sin()).round() as i16;
        samples.push(l);
        samples.push(r);
    }
    fs::write(
        path,
        mediaio::encode_pcm16_stereo_wav_bytes(rate as u32, &samples),
    )
    .expect("write 44.1 kHz WAV");
}

/// Writes 5 seconds (120 frames at 24 fps) of lossless FFV1 MKV footage:
/// frames `0..48` (`0.0s..2.0s`) are `COLOR_A`, and frames `48..120`
/// (`2.0s..5.0s`) are `COLOR_B`.
fn write_two_part_footage(path: &Path) {
    let (w, h, fps) = (128, 72, 24);
    let mut config = VideoStreamConfig::encode(VideoCodec::Ffv1, w, h, fps);
    config.time_base = Rational::new(1, fps as i32);
    config.color = Some(ColorMetadata {
        primaries: Some(1),
        transfer: Some(1),
        matrix: Some(1),
        full_range: Some(false),
    });
    let registry = CodecRegistry::royalty_free_only();
    let mut writer = MediaStreamWriter::create_with_registry(
        &registry,
        path,
        Some("matroska"),
        Some(&config),
        None,
    )
    .expect("create FFV1 video writer");

    let (ya, ua, va) = rgb_to_yuv_bt709_limited(COLOR_A[0], COLOR_A[1], COLOR_A[2]);
    let (yb, ub, vb) = rgb_to_yuv_bt709_limited(COLOR_B[0], COLOR_B[1], COLOR_B[2]);
    for pts in 0..120_i64 {
        let (y, u, v) = if pts < 48 { (ya, ua, va) } else { (yb, ub, vb) };
        writer
            .write_video_frame(&VideoFrame {
                width: w,
                height: h,
                y: vec![y; (w * h) as usize],
                u: vec![u; (w * h / 4) as usize],
                v: vec![v; (w * h / 4) as usize],
                pts,
            })
            .expect("write video frame");
    }
    writer.finish().expect("finish video");
}

/// Decodes a media file with the staged LGPL `ffmpeg`.
fn decode_ffmpeg(media: &Path, args: &[&str]) -> Vec<u8> {
    let ffmpeg = desktop_studio::resolve_studio_ffmpeg().expect("staged LGPL ffmpeg");
    let out = Command::new(ffmpeg)
        .args(["-v", "error", "-i"])
        .arg(media)
        .args(args)
        .arg("-")
        .output()
        .expect("spawn staged ffmpeg");
    assert!(
        out.status.success(),
        "ffmpeg failed on {}: {}",
        media.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

/// Checks that every RGB pixel in a decoded frame buffer matches `want` within
/// YUV conversion tolerance.
#[track_caller]
fn assert_rgb_matches(pixels: &[u8], want: [u8; 3], label: &str) {
    assert!(!pixels.is_empty(), "{label}: empty decoded video");
    assert_eq!(pixels.len() % 3, 0, "{label}: invalid rgb24 length");
    for px in pixels.as_chunks::<3>().0 {
        assert!(
            px.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 8),
            "{label}: got {px:?}, want {want:?}"
        );
    }
}

/// Checks that decoded PCM16 stereo audio has non-zero energy.
#[track_caller]
fn assert_pcm16_audible(pcm_bytes: &[u8], label: &str) {
    assert!(
        pcm_bytes.len() >= 64,
        "{label}: too few audio bytes ({})",
        pcm_bytes.len()
    );
    let peak = pcm_bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|s| i16::from_le_bytes(*s).unsigned_abs())
        .max()
        .unwrap_or(0);
    assert!(peak > 500, "{label}: audio is near silent (peak={peak})");
}

/// Decodes little-endian stereo PCM16 bytes (`s16le`, 2 ch) into frames.
#[track_caller]
fn pcm16_bytes_to_stereo(pcm_bytes: &[u8], label: &str) -> Vec<[i16; 2]> {
    assert!(!pcm_bytes.is_empty(), "{label}: empty decoded audio");
    assert_eq!(
        pcm_bytes.len() % 4,
        0,
        "{label}: invalid stereo s16le byte count ({})",
        pcm_bytes.len()
    );
    pcm_bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|f| {
            [
                i16::from_le_bytes([f[0], f[1]]),
                i16::from_le_bytes([f[2], f[3]]),
            ]
        })
        .collect()
}

/// Estimates the peak amplitude (in PCM16 units) of `freq_hz` on `channel`
/// (`0` = left, `1` = right) using a Hann-windowed single-frequency DFT.
fn tone_amplitude_hann(frames: &[[i16; 2]], channel: usize, freq_hz: f64, sample_rate: u32) -> f64 {
    assert!(frames.len() >= 256, "need >= 256 frames for tone analysis");
    let n = frames.len();
    let denom = (n - 1) as f64;
    let omega = std::f64::consts::TAU * freq_hz / f64::from(sample_rate);
    let mut cos_sum = 0.0_f64;
    let mut sin_sum = 0.0_f64;
    let mut win_sum = 0.0_f64;
    for (i, frame) in frames.iter().enumerate() {
        let w = 0.5 * (1.0 - (std::f64::consts::TAU * i as f64 / denom).cos());
        let x = f64::from(frame[channel]) * w;
        let phase = omega * i as f64;
        cos_sum += x * phase.cos();
        sin_sum += x * phase.sin();
        win_sum += w;
    }
    2.0 * cos_sum.hypot(sin_sum) / win_sum
}

/// Proves `frames` carry the stereo tones unique to our imported WAV fixture
/// (`440 Hz` on left, `554.37 Hz` on right) rather than a mono placeholder tone
/// (clip 3 plays 440 Hz on both channels) or the mono 60 Hz DAW demo drum take.
///
/// When `expected_amp` is `Some((lo, hi))`, both tone amplitudes must also lie
/// inside `[lo, hi]`, proving gain edits reached the rendered output.
#[track_caller]
fn assert_stereo_bound_tones(
    frames: &[[i16; 2]],
    sample_rate: u32,
    min_amp: f64,
    expected_amp: Option<(f64, f64)>,
    label: &str,
) {
    let l_440 = tone_amplitude_hann(frames, 0, TONE_LEFT_HZ, sample_rate);
    let l_554 = tone_amplitude_hann(frames, 0, TONE_RIGHT_HZ, sample_rate);
    let r_440 = tone_amplitude_hann(frames, 1, TONE_LEFT_HZ, sample_rate);
    let r_554 = tone_amplitude_hann(frames, 1, TONE_RIGHT_HZ, sample_rate);

    assert!(
        l_440 >= min_amp && r_554 >= min_amp,
        "{label}: missing bound stereo tones (L440={l_440:.1}, R554={r_554:.1}, min={min_amp:.1})"
    );
    if let Some((lo, hi)) = expected_amp {
        assert!(
            (lo..=hi).contains(&l_440) && (lo..=hi).contains(&r_554),
            "{label}: bound stereo tone levels outside [{lo:.1}, {hi:.1}] (L440={l_440:.1}, R554={r_554:.1})"
        );
    }
    assert!(
        l_440 > l_554 * 10.0
            && r_554 > r_440 * 10.0
            && l_440 > r_440 * 10.0
            && r_554 > l_554 * 10.0,
        "{label}: stereo separation failed (L440={l_440:.1}, L554={l_554:.1}, R440={r_440:.1}, R554={r_554:.1})"
    );
}

/// Proves decoded PCM16 stereo samples match a slice of the bound WAV file
/// scaled by `gain_linear` (within PCM16/float conversion tolerance).
#[track_caller]
fn assert_matches_scaled_reference(
    actual: &[[i16; 2]],
    reference: &[[i16; 2]],
    gain_linear: f64,
    max_abs_err: i32,
    label: &str,
) {
    assert_eq!(
        actual.len(),
        reference.len(),
        "{label}: sample count mismatch ({} vs {})",
        actual.len(),
        reference.len()
    );
    let mut worst_err = 0_i32;
    let mut worst_idx = 0_usize;
    for (idx, (got, src)) in actual.iter().zip(reference).enumerate() {
        for ch in 0..2 {
            let expected = (f64::from(src[ch]) * gain_linear)
                .round()
                .clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i32;
            let err = (i32::from(got[ch]) - expected).abs();
            if err > worst_err {
                worst_err = err;
                worst_idx = idx;
            }
        }
    }
    assert!(
        worst_err <= max_abs_err,
        "{label}: sample mismatch against bound WAV (max_err={worst_err} > {max_abs_err} at frame {worst_idx}, got={:?}, ref={:?}, gain={gain_linear:.6})",
        actual[worst_idx],
        reference[worst_idx]
    );
}

fn db_to_linear_f64(db: f32) -> f64 {
    10.0_f64.powf(f64::from(db) / 20.0)
}

/// Returns the `.wav` deliverable inside `dir`.
#[track_caller]
fn find_wav_in_dir(dir: &Path, label: &str) -> PathBuf {
    fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("{label}: read {}: {e}", dir.display()))
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("wav")))
        .unwrap_or_else(|| panic!("{label}: no .wav file in {}", dir.display()))
}

/// Counts pixels in an encoded PNG matching `want` within tolerance.
fn png_color_hits(png_bytes: &[u8], want: [u8; 3]) -> usize {
    let img = decode_png(png_bytes, &DecodeLimits::standard_4k()).expect("decode poster PNG");
    img.data
        .chunks_exact(usize::from(img.channels))
        .filter(|px| px.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 8))
        .count()
}

/// Extracts `value` for `key` from a `key=value;...` query reply.
#[track_caller]
fn field<'a>(reply: &'a str, key: &str) -> &'a str {
    reply
        .split(';')
        .find_map(|pair| pair.split_once('=').filter(|(k, _)| *k == key))
        .unwrap_or_else(|| panic!("missing '{key}' in '{reply}'"))
        .1
}

/// A person driving the Studio window exclusively via window host events.
struct WindowUser {
    app: DesktopStudioApp,
    clock: FakeClock,
}

impl WindowUser {
    fn start() -> Self {
        let mut user = Self {
            app: DesktopStudioApp::new_cpu_preview(),
            clock: FakeClock::new(1_000),
        };
        user.render();
        user
    }

    fn send_event(&mut self, ev: HostEvent) -> bool {
        self.app.handle_window_event(ev, &self.clock).0
    }

    #[track_caller]
    fn send(&mut self, ev: HostEvent) {
        assert!(self.send_event(ev), "{ev:?} unexpectedly closed Studio");
    }

    fn press_raw(&mut self, vk: usize, ctrl: bool, shift: bool) -> bool {
        let captured = self.app.project_prompt().is_some()
            || self.app.command_palette.is_open()
            || self.app.jobs_panel.is_open();
        let ev = translate_key_down(HostKey {
            vk,
            ctrl,
            shift,
            captured,
            ..HostKey::default()
        })
        .expect("key translates to HostEvent");
        self.send_event(ev)
    }

    #[track_caller]
    fn press(&mut self, vk: usize, ctrl: bool, shift: bool) {
        assert!(
            self.press_raw(vk, ctrl, shift),
            "key {vk:#x} unexpectedly closed Studio"
        );
    }

    #[track_caller]
    fn key(&mut self, vk: usize) {
        self.press(vk, false, false);
    }

    #[track_caller]
    fn ctrl(&mut self, letter: char) {
        self.press(letter as usize, true, false);
    }

    #[track_caller]
    fn ctrl_shift(&mut self, letter: char) {
        self.press(letter as usize, true, true);
    }

    fn type_text(&mut self, text: &str) {
        for ch in text.chars() {
            self.send(HostEvent::TextChar(ch));
        }
    }

    #[track_caller]
    fn click_rect(&mut self, rect: UiRect, shift: bool) {
        self.send(HostEvent::ViewportPointerDown {
            x: rect.x + rect.w / 2,
            y: rect.y + rect.h / 2,
            right_button: false,
            shift,
        });
        self.send(HostEvent::ViewportPointerUp);
    }

    #[track_caller]
    fn click(&mut self, rect: UiRect) {
        self.click_rect(rect, false);
    }

    #[track_caller]
    fn shift_click(&mut self, rect: UiRect) {
        self.click_rect(rect, true);
    }

    /// Maps a panel-space rectangle onto the current framebuffer layout.
    fn on_screen(&self, rect: UiRect) -> UiRect {
        ModeUiFrame::from_layout(self.app.framebuffer().layout()).rect(rect)
    }

    #[track_caller]
    fn click_panel(&mut self, rect: UiRect) {
        self.click(self.on_screen(rect));
    }

    /// Clicks the top studio tab for `studio`.
    #[track_caller]
    fn tab(&mut self, studio: StudioId) {
        let index = STUDIO_ORDER
            .iter()
            .position(|&s| s == studio)
            .expect("studio in STUDIO_ORDER");
        let (x, y, w, h) = tab_rect(index);
        self.send(HostEvent::Click {
            x: x + w / 2,
            y: y + h / 2,
        });
        assert_eq!(self.app.active_studio, studio);
    }

    /// Clicks the document button drawn with `label` in the active studio.
    #[track_caller]
    fn doc_button(&mut self, label: &str) {
        let studio = self.app.active_studio;
        let btn = document_buttons(studio)
            .iter()
            .find(|b| b.label == label)
            .unwrap_or_else(|| panic!("{studio:?} has no '{label}' document button"));
        self.click(btn.rect);
    }

    /// Clicks a button inside the F9 jobs panel, opening F9 first if needed.
    #[track_caller]
    fn f9_button(&mut self, label: &str) {
        if !self.app.jobs_panel.is_open() {
            self.key(VK_F9);
        }
        let studio = self.app.active_studio;
        let rect = jobs_panel_buttons(studio)
            .find(|b| b.label == label)
            .unwrap_or_else(|| panic!("{studio:?} has no F9 '{label}' button"))
            .rect;
        self.click(rect);
    }

    /// Opens F9 and clicks an authoring path request entry for the active studio.
    #[track_caller]
    fn f9_file_list(&mut self, kind: AuthoringPathKind) {
        if !self.app.jobs_panel.is_open() {
            self.key(VK_F9);
        }
        let rect = authoring_path_btn(self.app.active_studio, kind)
            .unwrap_or_else(|| panic!("{:?} does not list {kind:?}", self.app.active_studio));
        self.click(rect);
    }

    /// Replaces the text in an open path prompt and presses Enter.
    #[track_caller]
    fn submit_path(&mut self, kind: impl Into<PathKind>, path: &Path) {
        let want = kind.into();
        let actual = self.app.path_requests.path_kind();
        assert_eq!(
            actual,
            Some(want),
            "expected prompt {want:?}, got {actual:?} (status: '{}')",
            self.app.mode_status
        );
        let typed = self
            .app
            .path_requests
            .text()
            .expect("path prompt text")
            .chars()
            .count();
        for _ in 0..typed {
            self.key(VK_BACKSPACE);
        }
        self.type_text(path.to_str().expect("UTF-8 path"));
        self.key(VK_ENTER);
        assert!(
            self.app.project_prompt().is_none(),
            "prompt {want:?} stayed open: {:?} / status: '{}'",
            self.app.path_requests.error(),
            self.app.mode_status
        );
    }

    /// Uses the Wave 17 BROWSE file list in the active path prompt to pick
    /// `filename` and submit it with Enter.
    #[track_caller]
    fn browse_and_pick(&mut self, kind: AuthoringPathKind, filename: &str) {
        assert_eq!(
            self.app.path_requests.path_kind(),
            Some(PathKind::Authoring(kind)),
            "expected {kind:?} prompt, status: '{}'",
            self.app.mode_status
        );
        self.click(PATH_BROWSE_BTN);
        let browser = self
            .app
            .file_browser()
            .expect("BROWSE button opens file browser");
        let row = browser
            .rows()
            .iter()
            .position(|r| r.label == filename)
            .unwrap_or_else(|| {
                let labels: Vec<_> = browser.rows().iter().map(|r| r.label.as_str()).collect();
                panic!("'{filename}' not in file browser rows: {labels:?}");
            });
        self.click(row_rect(row));
        assert!(
            self.app.file_browser().is_none(),
            "picking row closes browser"
        );
        let text = self.app.path_requests.text().expect("prompt text");
        assert!(
            text.ends_with(filename),
            "expected prompt ending with '{filename}', got '{text}'"
        );
        self.key(VK_ENTER);
        assert!(
            self.app.project_prompt().is_none(),
            "submitting '{filename}' failed: {:?} / status: '{}'",
            self.app.path_requests.error(),
            self.app.mode_status
        );
    }

    /// Runs a command with arguments through the command palette (`Ctrl+Shift+P`).
    #[track_caller]
    fn palette_run(&mut self, verb: &str, args: &str) {
        self.ctrl_shift('P');
        assert!(self.app.command_palette.is_open());
        self.type_text(verb);
        self.key(VK_TAB);
        assert_eq!(
            self.app.command_palette.argument_entry(),
            Some((verb, "")),
            "palette did not select '{verb}'"
        );
        self.type_text(args);
        self.key(VK_ENTER);
        assert!(
            !self.app.command_palette.is_open(),
            "palette command '{verb} {args}' failed: {}",
            self.app.mode_status
        );
    }

    #[track_caller]
    fn status_contains(&self, needle: &str) {
        assert!(
            self.app.mode_status.contains(needle),
            "expected '{needle}' in status '{}'",
            self.app.mode_status
        );
    }

    fn render(&mut self) {
        self.app.step_and_render().expect("step_and_render");
    }

    /// Renders frames until `predicate` holds or `JOB_TIMEOUT` expires.
    #[track_caller]
    fn wait_until(&mut self, what: &str, predicate: impl Fn(&DesktopStudioApp) -> bool) {
        let deadline = Instant::now() + JOB_TIMEOUT;
        while !predicate(&self.app) {
            assert!(
                Instant::now() < deadline,
                "{what} timed out (status: '{}')",
                self.app.mode_status
            );
            self.render();
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Opens F9 and renders frames until the named background job completes.
    #[track_caller]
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
                .find(|j| j.label == label)
                .unwrap_or_else(|| panic!("no job '{label}' in {:?}", panel.jobs()));
            if job.status.is_terminal() {
                assert_eq!(job.status, JobStatus::Completed, "{job:?}");
                return;
            }
            assert!(
                Instant::now() < deadline,
                "job '{label}' timed out: {job:?}"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Clicks Verify in F9 and asserts every indexed artifact exists on disk
    /// with a matching SHA-256 hash. Closes F9 afterwards.
    #[track_caller]
    fn verify_artifacts(&mut self) -> Vec<(String, String)> {
        if !self.app.jobs_panel.is_open() {
            self.key(VK_F9);
        }
        self.click(JOBS_VERIFY_BTN);
        self.render();
        let panel = &self.app.jobs_panel;
        assert_eq!(panel.active_tab(), JobsPanelTab::Artifacts);
        assert!(
            !panel.artifacts().is_empty(),
            "expected verified artifacts in project index"
        );
        for row in panel.artifacts() {
            assert!(
                row.is_present() && row.verified_hash,
                "artifact failed verification: {row:?}"
            );
        }
        let rows = panel
            .artifacts()
            .iter()
            .map(|r| (r.uri.clone(), r.path.clone()))
            .collect();
        self.key(VK_ESCAPE);
        assert!(!self.app.jobs_panel.is_open());
        rows
    }
}

#[test]
fn audio_and_media_ui_journey_import_edit_deliver_save_and_reopen() {
    let dir = Dir::new("w21b_ui_journey");
    let project = dir.file("journey.bssession");
    let wav_in = dir.file("vocal_take.wav");
    let footage_in = dir.file("scene_shot.mkv");
    let daw_master = dir.file("score_master.wav");
    let daw_stems = dir.file("stems");
    let daw_song_file = dir.file("score.daw");
    let edl_out = dir.file("edit.edl");
    let mp4_out = dir.file("preview.mp4");
    let mov_part_a = dir.file("final_cut_a.mov");
    let mov_part_b = dir.file("final_cut_b.mov");

    // Create real input fixtures: a 44.1 kHz WAV (to exercise resampling to 48 kHz)
    // and a 5-second two-part lossless FFV1 video file.
    write_wav_44k1(&wav_in, 3, 6_000);
    write_two_part_footage(&footage_in);

    // -----------------------------------------------------------------------
    // 1. Start Studio, create and save a new project via window events
    // -----------------------------------------------------------------------
    let mut user = WindowUser::start();
    user.ctrl('N');
    user.status_contains("New untitled project");
    user.ctrl('S');
    user.submit_path(PathRequestKind::ProjectSaveAs, &project);
    assert_eq!(user.app.project_path().as_deref(), Some(project.as_path()));
    assert!(!user.app.project_is_dirty());

    // -----------------------------------------------------------------------
    // 2. Audio Studio: import 44.1 kHz WAV via file browser, edit, undo/redo,
    //    bounce, export WAV + stems, live mixdown, save .daw
    // -----------------------------------------------------------------------
    user.tab(StudioId::Audio);
    user.doc_button("IMPORT WAV");
    user.browse_and_pick(AuthoringPathKind::ImportDawWav, "vocal_take.wav");
    user.status_contains("converted from 44100 Hz");
    assert_eq!(
        user.app.daw_workspace().expect("DAW opened").track_names(),
        ["vocal_take"]
    );

    // Add a take, then verify DAW undo/redo via Ctrl+Z / Ctrl+Y (Wave 17-H).
    user.click(DAW_ADD_TAKE);
    assert_eq!(user.app.daw_workspace().unwrap().track_names().len(), 2);
    user.ctrl('Z');
    user.status_contains("DAW undo");
    assert_eq!(user.app.daw_workspace().unwrap().track_names().len(), 1);
    user.ctrl('Y');
    user.status_contains("DAW redo");
    assert_eq!(user.app.daw_workspace().unwrap().track_names().len(), 2);

    // Mix edits: raise track gain (+3 dB), toggle mute, test F9 UNDO/REDO.
    user.click(DAW_GAIN_UP);
    user.click(DAW_TRACK_MUTE);
    {
        let ws = user.app.daw_workspace().unwrap();
        assert!(ws.strip_mute("vocal_take").unwrap());
        let gain = ws.strip_gain("vocal_take").unwrap().unwrap();
        assert!(
            (20.0 * gain.log10() - 3.0).abs() < 1e-5,
            "expected +3 dB gain, got {gain}"
        );
    }
    user.f9_button("UNDO");
    user.status_contains("DAW undo");
    assert!(!user
        .app
        .daw_workspace()
        .unwrap()
        .strip_mute("vocal_take")
        .unwrap());
    user.f9_button("REDO");
    user.status_contains("DAW redo");
    assert!(user
        .app
        .daw_workspace()
        .unwrap()
        .strip_mute("vocal_take")
        .unwrap());
    user.key(VK_F9);
    // Unmute so vocal_take is heard in the bounced master.
    user.click(DAW_TRACK_MUTE);
    assert!(!user
        .app
        .daw_workspace()
        .unwrap()
        .strip_mute("vocal_take")
        .unwrap());

    // Background bounce in DAW while frames keep rendering.
    user.click(DAW_BOUNCE);
    user.status_contains("background");
    user.wait_until("DAW bounce", |app| {
        app.daw_workspace().unwrap().bounce_state() != BounceState::Running
    });
    assert_eq!(
        user.app.daw_workspace().unwrap().bounce_state(),
        BounceState::Finished
    );

    // Export master WAV and per-track stems through the DAW Shift+click prompts.
    user.shift_click(DAW_BOUNCE);
    user.submit_path(AuthoringPathKind::ExportDawWav, &daw_master);
    let master_bytes = fs::read(&daw_master).expect("read exported DAW master WAV");
    assert!(master_bytes.starts_with(b"RIFF"), "master is RIFF/WAVE");
    let (master_rate, master_pcm) = daw::decode_pcm16_wav(&master_bytes).expect("decode master");
    assert_eq!(master_rate, DAW_SAMPLE_RATE, "DAW bounced at 48 kHz");
    assert!(
        master_pcm.len() >= DAW_SAMPLE_RATE as usize * 3,
        "master holds 3s resampled take ({} frames)",
        master_pcm.len()
    );
    let master_peak = master_pcm
        .iter()
        .map(|f| f[0].unsigned_abs().max(f[1].unsigned_abs()))
        .max()
        .unwrap_or(0);
    assert!(
        master_peak > 4_000,
        "bounced master is audible (peak={master_peak})"
    );
    // Expected amplitude of vocal_take (6_000) after +3 dB strip gain (~8_475),
    // well above unity (6_000). Checking 2.1 s..2.9 s excludes the 2-second demo
    // drum take and proves vocal_take + its +3 dB gain reached the master bounce.
    let expected_vocal_amp = 6_000.0 * db_to_linear_f64(3.0);
    let vocal_amp_band = Some((expected_vocal_amp * 0.94, expected_vocal_amp * 1.06));
    let tail_start = DAW_SAMPLE_RATE as usize * 2 + 4_800; // 2.1 s
    let tail_end = DAW_SAMPLE_RATE as usize * 3 - 4_800; // 2.9 s
    assert_stereo_bound_tones(
        &master_pcm[tail_start..tail_end],
        master_rate,
        7_500.0,
        vocal_amp_band,
        "DAW master 2.1s..2.9s (after 2s demo take)",
    );

    user.shift_click(DAW_EXPORT);
    user.submit_path(AuthoringPathKind::ExportDawStems, &daw_stems);
    let stems_master_path = daw_stems.join("master.wav");
    let vocal_stem_path = daw_stems.join("stem-vocal_take.wav");
    assert!(stems_master_path.is_file());
    assert!(vocal_stem_path.is_file());
    let (stems_master_rate, stems_master_pcm) =
        daw::decode_pcm16_wav(&fs::read(&stems_master_path).expect("read stems/master.wav"))
            .expect("decode stems/master.wav");
    assert_eq!(stems_master_rate, DAW_SAMPLE_RATE);
    assert_eq!(
        stems_master_pcm, master_pcm,
        "stems/master.wav matches bounced score_master.wav"
    );
    let (stem_rate, stem_pcm) =
        daw::decode_pcm16_wav(&fs::read(&vocal_stem_path).expect("read stem-vocal_take.wav"))
            .expect("decode stem-vocal_take.wav");
    assert_eq!(stem_rate, DAW_SAMPLE_RATE);
    assert!(
        stem_pcm.len() >= DAW_SAMPLE_RATE as usize * 3,
        "vocal stem holds 3s take ({} frames)",
        stem_pcm.len()
    );
    assert_stereo_bound_tones(
        &stem_pcm[9_600..DAW_SAMPLE_RATE as usize * 3 - 9_600],
        stem_rate,
        7_500.0,
        vocal_amp_band,
        "DAW stem-vocal_take.wav (+3 dB gain)",
    );

    // Live DAW mixdown via F9 "Run on document" -> indexed verified artifacts.
    user.key(VK_F9);
    user.click(RUN_ON_DOCUMENT_BTN);
    user.wait_for_job("live-daw-song");
    let daw_artifacts = user.verify_artifacts();
    let daw_live_wav_rel = daw_artifacts
        .iter()
        .find(|(_, p)| p.contains("live/daw/song") && p.ends_with(".wav"))
        .map(|(_, p)| p.clone())
        .unwrap_or_else(|| panic!("expected DAW live mixdown WAV in {daw_artifacts:?}"));
    let (daw_live_rate, daw_live_pcm) =
        daw::decode_pcm16_wav(&fs::read(dir.file(&daw_live_wav_rel)).expect("read live DAW WAV"))
            .expect("decode live DAW WAV");
    assert_eq!(daw_live_rate, DAW_SAMPLE_RATE);
    assert!(daw_live_pcm.len() >= tail_end);
    assert_stereo_bound_tones(
        &daw_live_pcm[tail_start..tail_end],
        daw_live_rate,
        1_000.0,
        None,
        "live DAW mixdown WAV 2.1s..2.9s",
    );

    // Save standalone `.daw` song via F9 file list.
    user.f9_file_list(AuthoringPathKind::SaveDawSong);
    user.submit_path(AuthoringPathKind::SaveDawSong, &daw_song_file);
    assert!(daw_song_file.is_file());
    assert!(!user.app.daw_workspace().unwrap().dirty());

    let expected_daw_tracks = user.app.daw_workspace().unwrap().track_names();
    let expected_daw_gain = user
        .app
        .daw_workspace()
        .unwrap()
        .strip_gain("vocal_take")
        .unwrap();

    // -----------------------------------------------------------------------
    // 3. Media Studio: import video footage + DAW master WAV, edit timeline,
    //    undo/redo, deliver EDL, background MP4, live delivery, and 4K MOV
    // -----------------------------------------------------------------------
    user.tab(StudioId::Media);
    user.render();

    // Clip 1 (INTRO_SHOT, track 0) is selected initially -> bind video footage via file browser.
    assert_eq!(
        user.app.workspace.interactive.media.clips
            [user.app.workspace.interactive.media.selected_clip_idx]
            .track,
        0
    );
    user.doc_button("IMPORT");
    user.browse_and_pick(AuthoringPathKind::ImportFootage, "scene_shot.mkv");
    assert_eq!(user.app.media_footage().len(), 1);
    assert!(user.app.media_footage()[0].problem.is_none());

    // Select an audio clip (track 1) via panel button and bind our exported DAW master WAV.
    while user.app.workspace.interactive.media.clips
        [user.app.workspace.interactive.media.selected_clip_idx]
        .track
        != 1
    {
        user.click_panel(MEDIA_CLIP_BTN);
    }
    let audio_clip_id = user.app.workspace.interactive.media.clips
        [user.app.workspace.interactive.media.selected_clip_idx]
        .id;
    user.doc_button("IMPORT");
    user.submit_path(AuthoringPathKind::ImportFootage, &daw_master);
    assert_eq!(user.app.media_footage().len(), 2);
    assert!(
        user.app.media_footage().iter().all(|f| f.problem.is_none()),
        "bound video and audio footage must decode cleanly"
    );

    // Edit: cycle back to clip 1 (INTRO_SHOT) and split at default playhead (2.0 s).
    while user.app.workspace.interactive.media.clips
        [user.app.workspace.interactive.media.selected_clip_idx]
        .id
        != 1
    {
        user.click_panel(MEDIA_CLIP_BTN);
    }
    assert_eq!(user.app.workspace.interactive.media.clips.len(), 4);
    user.click_panel(MEDIA_SPLIT_BTN);
    user.status_contains("split -> 5 clips");
    assert_eq!(user.app.workspace.interactive.media.clips.len(), 5);

    // The split right half (`INTRO_SHOT_B`) must inherit `scene_shot.mkv` with
    // `source_in_sec` shifted to ~2.0 s (the start of COLOR_B).
    let split_footage = user.app.media_footage();
    assert_eq!(
        split_footage.len(),
        3,
        "video left, video split right, and audio clip should all be bound"
    );
    let right_half = split_footage
        .iter()
        .find(|f| f.clip_name == "INTRO_SHOT_B")
        .expect("INTRO_SHOT_B inherited footage binding");
    // The binding keeps the path as picked, which may be spelled another way.
    assert_eq!(
        foundation::path::canonicalize(&right_half.footage.path).unwrap(),
        foundation::path::canonicalize(&footage_in).unwrap()
    );
    assert!(
        (right_half.footage.source_in_sec - 2.0).abs() < 0.05,
        "expected source_in_sec ~= 2.0, got {}",
        right_half.footage.source_in_sec
    );
    assert!(right_half.problem.is_none());

    // Trim `INTRO_SHOT_B` and adjust audio clip gain, verifying Media undo/redo.
    while user.app.workspace.interactive.media.clips
        [user.app.workspace.interactive.media.selected_clip_idx]
        .name
        != "INTRO_SHOT_B"
    {
        user.click_panel(MEDIA_CLIP_BTN);
    }
    let dur_before = user.app.workspace.interactive.media.clips
        [user.app.workspace.interactive.media.selected_clip_idx]
        .duration_sec;
    user.click_panel(MEDIA_TRIM_DEC_BTN);
    let dur_after = user.app.workspace.interactive.media.clips
        [user.app.workspace.interactive.media.selected_clip_idx]
        .duration_sec;
    assert!(dur_after < dur_before, "trim shortened INTRO_SHOT_B");

    while user.app.workspace.interactive.media.clips
        [user.app.workspace.interactive.media.selected_clip_idx]
        .id
        != audio_clip_id
    {
        user.click_panel(MEDIA_CLIP_BTN);
    }
    let gain_before = user.app.workspace.interactive.media.clips
        [user.app.workspace.interactive.media.selected_clip_idx]
        .gain_db;
    user.click_panel(MEDIA_GAIN_INC_BTN);
    let gain_after = user.app.workspace.interactive.media.clips
        [user.app.workspace.interactive.media.selected_clip_idx]
        .gain_db;
    assert!(gain_after > gain_before, "gain button raised clip gain");

    user.ctrl('Z');
    assert_eq!(
        user.app.workspace.interactive.media.clips
            [user.app.workspace.interactive.media.selected_clip_idx]
            .gain_db,
        gain_before,
        "Ctrl+Z undid Media clip gain"
    );
    user.ctrl('Y');
    assert_eq!(
        user.app.workspace.interactive.media.clips
            [user.app.workspace.interactive.media.selected_clip_idx]
            .gain_db,
        gain_after,
        "Ctrl+Y redid Media clip gain"
    );

    // Deliver 1: CMX 3600 EDL via "EDL AS" button.
    user.doc_button("EDL AS");
    user.submit_path(AuthoringPathKind::ExportMediaEdl, &edl_out);
    let edl_text = fs::read_to_string(&edl_out).expect("read EDL");
    assert!(edl_text.contains("TITLE"), "valid CMX 3600 EDL");
    assert!(
        edl_text.contains("INTRO_SHOT_B"),
        "EDL includes split clip:\n{edl_text}"
    );

    // Deliver 2: Background MP4 export via F9 "BACKGROUND ON" + "MP4 AS" button.
    // Note (current product limitation): `media_export::stage_movie` records the
    // Media viewport with the built-in Audio Studio pattern (`workspace.interactive.audio`)
    // as its soundtrack and `copy_media_scene` omits `media_import` / `media_workspace`.
    // Therefore this MP4 does not carry the bound DAW master or Media timeline audio
    // clips; bound DAW audio delivery is verified below in Live Media delivery and
    // `media_deliver` 4K MOV.
    user.f9_button("BACKGROUND ON");
    assert!(user.app.background_ui_actions());
    user.key(VK_F9);

    user.doc_button("MP4 AS");
    user.submit_path(AuthoringPathKind::ExportMediaMp4, &mp4_out);
    assert!(
        user.app
            .background_action_job(BackgroundAction::ExportMp4)
            .is_some(),
        "MP4 export started in background"
    );
    user.wait_until("background MP4 export", |app| {
        app.background_action_job(BackgroundAction::ExportMp4)
            .is_none()
    });
    user.status_contains("MP4 exported");
    let mp4_bytes = fs::read(&mp4_out).expect("read exported MP4");
    assert_eq!(&mp4_bytes[4..8], b"ftyp", "MP4 has ISO BMFF ftyp box");
    let mp4_audio = decode_ffmpeg(&mp4_out, &["-f", "s16le", "-ac", "2"]);
    assert!(
        !mp4_audio.is_empty(),
        "MP4 contains decodable viewport-recording soundtrack"
    );

    // Deliver 3: Live Media delivery via F9 "Run on document" -> verified artifacts.
    user.key(VK_F9);
    user.click(RUN_ON_DOCUMENT_BTN);
    user.wait_for_job("live-media-timeline");
    let all_artifacts = user.verify_artifacts();
    assert!(
        all_artifacts.len() > daw_artifacts.len(),
        "media delivery added artifacts to project index"
    );
    let poster_rel = all_artifacts
        .iter()
        .find(|(_, p)| p.contains("live/media/timeline") && p.ends_with(".png"))
        .map(|(_, p)| p.clone())
        .expect("media live delivery poster PNG");
    let mix_rel = all_artifacts
        .iter()
        .find(|(_, p)| p.contains("live/media/timeline") && p.ends_with(".wav"))
        .map(|(_, p)| p.clone())
        .expect("media live delivery mixdown WAV");
    let poster_bytes = fs::read(dir.file(&poster_rel)).expect("read poster PNG");
    let color_a_hits = png_color_hits(&poster_bytes, COLOR_A);
    let color_b_hits = png_color_hits(&poster_bytes, COLOR_B);
    assert!(
        color_a_hits + color_b_hits > 1_000,
        "live delivery poster must render bound video footage (A={color_a_hits}, B={color_b_hits})"
    );
    let mix_bytes = fs::read(dir.file(&mix_rel)).expect("read live delivery WAV");
    let (mix_rate, mix_pcm) = daw::decode_pcm16_wav(&mix_bytes).expect("decode live delivery WAV");
    assert_eq!(mix_rate, DAW_SAMPLE_RATE);
    assert!(
        mix_pcm
            .iter()
            .any(|f| f[0].unsigned_abs() > 200 || f[1].unsigned_abs() > 200),
        "live delivery WAV is audible"
    );
    assert!(mix_pcm.len() >= tail_end);
    assert_stereo_bound_tones(
        &mix_pcm[tail_start..tail_end],
        mix_rate,
        500.0,
        None,
        "live media delivery WAV 2.1s..2.9s (bound DAW master, not placeholder tone)",
    );

    // Deliver 4: 4K MOV delivery of frames 0..2 via Command Palette (`media_deliver`).
    let media_gain_linear = db_to_linear_f64(gain_after);
    let expected_mov_amp = expected_vocal_amp * media_gain_linear;
    let mov_amp_band = Some((expected_mov_amp * 0.90, expected_mov_amp * 1.10));

    user.palette_run("media_deliver", &format!("'{}' 0 2", mov_part_a.display()));
    assert!(mov_part_a.is_file(), "delivered MOV exists");
    let manifest_a = parse_json(
        &fs::read_to_string(manifest_path_for(&mov_part_a)).expect("read part A manifest"),
    )
    .expect("parse part A manifest JSON");
    assert_eq!(
        manifest_a.get("frame_count").and_then(JsonValue::as_u64),
        Some(2)
    );
    assert_eq!(
        manifest_a
            .get("av_duration_equal")
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    let part_a_rgb = decode_ffmpeg(
        &mov_part_a,
        &["-vf", "scale=16:16", "-f", "rawvideo", "-pix_fmt", "rgb24"],
    );
    assert_eq!(part_a_rgb.len(), 2 * 16 * 16 * 3);
    assert_rgb_matches(&part_a_rgb, COLOR_A, "pre-save MOV frames 0..2");
    let part_a_audio = decode_ffmpeg(&mov_part_a, &["-f", "s16le", "-ac", "2"]);
    assert_pcm16_audible(&part_a_audio, "pre-save MOV audio");
    let part_a_pcm = pcm16_bytes_to_stereo(&part_a_audio, "pre-save MOV audio");
    assert_eq!(part_a_pcm.len(), 4_000, "2 frames at 24 fps / 48 kHz");
    // Skip the 10 ms (480-sample) linear fade-in at timeline 0.0 s.
    assert_stereo_bound_tones(
        &part_a_pcm[480..],
        DAW_SAMPLE_RATE,
        2_000.0,
        mov_amp_band,
        "pre-save MOV frames 0..2 stereo tones",
    );
    assert_matches_scaled_reference(
        &part_a_pcm[480..],
        &master_pcm[480..4_000],
        media_gain_linear,
        8,
        "pre-save MOV frames 0..2 vs score_master.wav",
    );

    // Snapshot Media state before save so we can check exact persistence.
    let saved_clips = user.app.workspace.interactive.media.clips.clone();
    let saved_footage = user.app.media_footage();
    assert!(user.app.project_is_dirty(), "project has unsaved edits");
    assert!(
        !user.app.unsaved_documents().is_empty(),
        "unsaved documents reported before Ctrl+S"
    );

    // -----------------------------------------------------------------------
    // 4. Save project in place, close cleanly, and reopen in a new Studio
    // -----------------------------------------------------------------------
    user.ctrl('S');
    assert!(user.app.project_prompt().is_none());
    user.status_contains("Saved project journey.bssession");
    assert_eq!(
        user.app.unsaved_documents(),
        Vec::<&str>::new(),
        "nothing unsaved after Ctrl+S"
    );
    assert!(
        !user.press_raw(VK_ESCAPE, false, false),
        "clean project closes on Escape without confirmation"
    );
    drop(user);

    // Reopen in a fresh Studio via Ctrl+O.
    let mut reopened = WindowUser::start();
    reopened.ctrl('O');
    reopened.submit_path(PathRequestKind::ProjectOpen, &project);
    assert_eq!(
        reopened.app.project_path().as_deref(),
        Some(project.as_path())
    );
    assert_eq!(reopened.app.unsaved_documents(), Vec::<&str>::new());

    // Verify Media timeline edits and footage bindings (including split offset) survived.
    reopened.tab(StudioId::Media);
    assert_eq!(reopened.app.workspace.interactive.media.clips, saved_clips);
    assert_eq!(reopened.app.media_footage(), saved_footage);

    // Deliver frames 48..50 (2.0s = inside split `INTRO_SHOT_B`) from the
    // reopened project via Command Palette to prove the persisted split clip's
    // `source_in_sec` renders `COLOR_B` and audible bound DAW audio!
    reopened.palette_run(
        "media_deliver",
        &format!("'{}' 48 50", mov_part_b.display()),
    );
    let manifest_b = parse_json(
        &fs::read_to_string(manifest_path_for(&mov_part_b)).expect("read part B manifest"),
    )
    .expect("parse part B manifest JSON");
    assert_eq!(
        manifest_b.get("frame_count").and_then(JsonValue::as_u64),
        Some(2)
    );
    assert_eq!(
        manifest_b
            .get("av_duration_equal")
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    let part_b_rgb = decode_ffmpeg(
        &mov_part_b,
        &["-vf", "scale=16:16", "-f", "rawvideo", "-pix_fmt", "rgb24"],
    );
    assert_eq!(part_b_rgb.len(), 2 * 16 * 16 * 3);
    assert_rgb_matches(
        &part_b_rgb,
        COLOR_B,
        "reopened MOV frames 48..50 (INTRO_SHOT_B)",
    );
    let part_b_audio = decode_ffmpeg(&mov_part_b, &["-f", "s16le", "-ac", "2"]);
    assert_pcm16_audible(&part_b_audio, "reopened MOV audio");
    let part_b_pcm = pcm16_bytes_to_stereo(&part_b_audio, "reopened MOV audio");
    assert_eq!(part_b_pcm.len(), 4_000, "2 frames at 24 fps / 48 kHz");
    assert_stereo_bound_tones(
        &part_b_pcm,
        DAW_SAMPLE_RATE,
        2_000.0,
        mov_amp_band,
        "reopened MOV frames 48..50 stereo tones (after 2s demo take)",
    );
    let offset_2s = DAW_SAMPLE_RATE as usize * 2;
    assert_matches_scaled_reference(
        &part_b_pcm,
        &master_pcm[offset_2s..offset_2s + 4_000],
        media_gain_linear,
        8,
        "reopened MOV frames 48..50 vs score_master.wav @ 2.0s",
    );

    // Verify Audio DAW tracks, gain, and live bounce survived inside the project.
    reopened.tab(StudioId::Audio);
    {
        let ws = reopened
            .app
            .daw_workspace()
            .expect("DAW workspace restored with project");
        assert_eq!(ws.track_names(), expected_daw_tracks);
        assert_eq!(ws.strip_gain("vocal_take").unwrap(), expected_daw_gain);
        assert!(!ws.strip_mute("vocal_take").unwrap());
    }
    reopened.click(DAW_BOUNCE);
    reopened.wait_until("reopened DAW bounce", |app| {
        app.daw_workspace().unwrap().bounce_state() != BounceState::Running
    });
    assert_eq!(
        reopened.app.daw_workspace().unwrap().bounce_state(),
        BounceState::Finished
    );

    // Verify all previously published live-run artifacts remain linked and hash-verified.
    assert_eq!(reopened.verify_artifacts(), all_artifacts);
    drop(reopened);

    // Verify standalone `.daw` file reopens cleanly in a fresh Studio via the OPEN button.
    let mut standalone = WindowUser::start();
    standalone.tab(StudioId::Audio);
    standalone.doc_button("OPEN");
    standalone.submit_path(AuthoringPathKind::OpenDawSong, &daw_song_file);
    {
        let ws = standalone
            .app
            .daw_workspace()
            .expect("standalone .daw opened");
        assert_eq!(ws.track_names(), expected_daw_tracks);
        assert_eq!(ws.strip_gain("vocal_take").unwrap(), expected_daw_gain);
        assert!(!ws.strip_mute("vocal_take").unwrap());
    }
}

/// Minimal JSON-RPC client over `AgentStdioServer` for MCP-driven journeys.
struct McpClient {
    server: AgentStdioServer,
    next_id: i64,
}

impl McpClient {
    fn new(out_dir: PathBuf) -> Self {
        let mut grant = AgentGrant {
            out_dir: Some(out_dir),
            ..AgentGrant::default()
        };
        grant.scopes.insert(PermissionScope::ReadOnly);
        grant.scopes.insert(PermissionScope::SceneMutate);
        Self {
            server: AgentStdioServer::new(grant, false),
            next_id: 1,
        }
    }

    #[track_caller]
    fn call(&mut self, method: &str, params: JsonValue) -> JsonValue {
        let id = self.next_id;
        self.next_id += 1;
        let line = to_json_canonical(&json_obj(vec![
            ("jsonrpc", JsonValue::String("2.0".into())),
            ("id", JsonValue::Int(id)),
            ("method", JsonValue::String(method.into())),
            ("params", params),
        ]))
        .expect("encode json-rpc");
        let raw = self
            .server
            .handle_line(&line)
            .expect("server returned response");
        let parsed = parse_json(&raw).expect("parse json-rpc response");
        if let Some(err) = parsed.get("error") {
            panic!("MCP {method} failed: {err:?}");
        }
        parsed
            .get("result")
            .cloned()
            .expect("json-rpc result present")
    }

    #[track_caller]
    fn verb(&mut self, verb: &str, args: &[&str]) -> String {
        let result = self.call(
            TOOL_RUN_VERB,
            json_obj(vec![
                ("verb", JsonValue::String(verb.into())),
                (
                    "args",
                    JsonValue::Array(
                        args.iter()
                            .map(|a| JsonValue::String((*a).into()))
                            .collect(),
                    ),
                ),
            ]),
        );
        result
            .get("replies")
            .and_then(JsonValue::as_array)
            .and_then(|arr| arr.first())
            .and_then(JsonValue::as_str)
            .unwrap_or_default()
            .to_owned()
    }

    #[track_caller]
    fn save_project(&mut self, path: Option<&str>) {
        let params = match path {
            Some(p) => json_obj(vec![("path", JsonValue::String(p.into()))]),
            None => json_obj(vec![]),
        };
        self.call(TOOL_SAVE_PROJECT, params);
    }

    #[track_caller]
    fn open_project(&mut self, path: &str) {
        self.call(
            TOOL_OPEN_PROJECT,
            json_obj(vec![("path", JsonValue::String(path.into()))]),
        );
    }
}

#[test]
fn audio_and_media_agent_mcp_journey_end_to_end() {
    let dir = Dir::new("w21b_mcp_journey");
    let out = dir.file("workspace");
    fs::create_dir_all(&out).expect("create MCP out dir");

    write_wav_44k1(&out.join("lead.wav"), 3, 7_000);
    write_two_part_footage(&out.join("clip_a.mkv"));

    // Session 1: import WAV, edit & undo/redo DAW, bounce & export, mixdown,
    // bind video + exported DAW master WAV to Media, deliver live & MOV, save.
    let mut agent = McpClient::new(out.clone());
    agent.save_project(Some("mcp_journey.bssession"));

    // Note: `script_dispatch::run_script_line` suppresses non-query `VerbArea::Daw`
    // replies (`line.is_query().then_some(reply)`), so MCP `studio.run_verb` returns
    // empty `replies` for DAW mutators. We therefore verify every edit and undo/redo
    // via `query daw`, canonical `audio_daw` document digests (`query project_docs`),
    // and the decoded exported stem/master waveforms below.
    agent.verb("daw_open", &[]);
    agent.verb("daw_import", &["lead.wav"]);
    assert!(
        agent.verb("query", &["daw"]).contains("tracks=1"),
        "daw_import added lead track"
    );

    agent.verb("daw_add_take", &[]);
    assert!(
        agent.verb("query", &["daw"]).contains("tracks=2"),
        "daw_add_take added second track"
    );
    // Verify structural undo/redo via track count so a no-op undo cannot slip by.
    agent.verb("daw_undo", &[]);
    assert!(
        agent.verb("query", &["daw"]).contains("tracks=1"),
        "daw_undo reverted daw_add_take"
    );
    agent.verb("daw_redo", &[]);
    assert!(
        agent.verb("query", &["daw"]).contains("tracks=2"),
        "daw_redo restored daw_add_take"
    );

    let daw_digest = |client: &mut McpClient| -> String {
        field(&client.verb("query", &["project_docs"]), "audio_daw").to_owned()
    };
    let digest_before_gain = daw_digest(&mut agent);
    assert_ne!(digest_before_gain, "none");

    agent.verb("daw_track_gain", &["lead", "0.75"]);
    let digest_after_gain = daw_digest(&mut agent);
    assert_ne!(
        digest_after_gain, digest_before_gain,
        "daw_track_gain changed audio_daw document"
    );

    agent.verb("daw_track_mute", &["lead", "on"]);
    let digest_after_mute = daw_digest(&mut agent);
    assert_ne!(
        digest_after_mute, digest_after_gain,
        "daw_track_mute on changed audio_daw document"
    );

    agent.verb("daw_undo", &[]);
    assert_eq!(
        daw_digest(&mut agent),
        digest_after_gain,
        "daw_undo reverted daw_track_mute on"
    );

    agent.verb("daw_redo", &[]);
    assert_eq!(
        daw_digest(&mut agent),
        digest_after_mute,
        "daw_redo reapplied daw_track_mute on"
    );

    agent.verb("daw_track_mute", &["lead", "off"]);
    assert_eq!(
        daw_digest(&mut agent),
        digest_after_gain,
        "daw_track_mute off restored unmuted 0.75-gain state"
    );

    let daw_state = agent.verb("query", &["daw"]);
    assert!(daw_state.contains("active=true"), "{daw_state}");
    assert!(daw_state.contains("tracks=2"), "{daw_state}");

    agent.verb("daw_bounce", &[]);
    let after_bounce = agent.verb("query", &["daw"]);
    assert!(after_bounce.contains("bounce=finished"), "{after_bounce}");

    agent.verb("daw_export", &["daw_out"]);
    let mcp_master_path = out.join("daw_out/master.wav");
    let mcp_stem_path = out.join("daw_out/stem-lead.wav");
    assert!(mcp_master_path.is_file());
    assert!(mcp_stem_path.is_file());

    // Verify exported DAW stem and master carry our resampled stereo lead at 0.75 gain
    // (~5_250, strictly below unity 7_000 and well above silence) and past the 2s demo take.
    let expected_lead_amp = 7_000.0 * 0.75;
    let lead_amp_band = Some((expected_lead_amp * 0.94, expected_lead_amp * 1.06));
    let tail_start = DAW_SAMPLE_RATE as usize * 2 + 4_800; // 2.1 s
    let tail_end = DAW_SAMPLE_RATE as usize * 3 - 4_800; // 2.9 s

    let (mcp_stem_rate, mcp_stem_pcm) =
        daw::decode_pcm16_wav(&fs::read(&mcp_stem_path).expect("read daw_out/stem-lead.wav"))
            .expect("decode daw_out/stem-lead.wav");
    assert_eq!(mcp_stem_rate, DAW_SAMPLE_RATE);
    assert!(mcp_stem_pcm.len() >= DAW_SAMPLE_RATE as usize * 3);
    assert_stereo_bound_tones(
        &mcp_stem_pcm[9_600..DAW_SAMPLE_RATE as usize * 3 - 9_600],
        mcp_stem_rate,
        4_500.0,
        lead_amp_band,
        "MCP daw_out/stem-lead.wav (0.75 gain)",
    );

    let (mcp_master_rate, mcp_master_pcm) =
        daw::decode_pcm16_wav(&fs::read(&mcp_master_path).expect("read daw_out/master.wav"))
            .expect("decode daw_out/master.wav");
    assert_eq!(mcp_master_rate, DAW_SAMPLE_RATE);
    assert!(mcp_master_pcm.len() >= DAW_SAMPLE_RATE as usize * 3);
    assert_stereo_bound_tones(
        &mcp_master_pcm[tail_start..tail_end],
        mcp_master_rate,
        4_500.0,
        lead_amp_band,
        "MCP daw_out/master.wav 2.1s..2.9s (after 2s demo take)",
    );

    let mixdown = agent.verb("daw_live_mixdown", &["score", "-16"]);
    assert!(mixdown.contains("master="), "{mixdown}");
    let mcp_daw_live_wav = find_wav_in_dir(
        &out.join("mcp_journey_artifacts/live/daw/score"),
        "MCP live DAW mixdown",
    );
    let (mcp_daw_live_rate, mcp_daw_live_pcm) =
        daw::decode_pcm16_wav(&fs::read(&mcp_daw_live_wav).expect("read MCP live DAW WAV"))
            .expect("decode MCP live DAW WAV");
    assert_eq!(mcp_daw_live_rate, DAW_SAMPLE_RATE);
    assert!(mcp_daw_live_pcm.len() >= tail_end);
    assert_stereo_bound_tones(
        &mcp_daw_live_pcm[tail_start..tail_end],
        mcp_daw_live_rate,
        1_000.0,
        None,
        "MCP live DAW mixdown WAV 2.1s..2.9s",
    );

    agent.verb("daw_save", &["score.daw"]);
    assert!(out.join("score.daw").is_file());

    // Media studio: bind real video + exported DAW master WAV and deliver.
    agent.verb("switch_mode", &["media"]);
    let bound_vid = agent.verb("media_bind", &["1", "clip_a.mkv"]);
    assert_eq!(field(&bound_vid, "size"), "128x72");
    agent.verb("media_bind", &["3", "daw_out/master.wav"]);

    let footage_before = agent.verb("media_footage", &[]);
    assert_eq!(field(&footage_before, "bound"), "2");
    assert!(footage_before.contains("clip_a.mkv"), "{footage_before}");
    assert!(footage_before.contains("master.wav"), "{footage_before}");

    let live_deliv = agent.verb("media_live_delivery", &["reel"]);
    assert!(live_deliv.contains("manifest="), "{live_deliv}");
    let mcp_media_live_wav = find_wav_in_dir(
        &out.join("mcp_journey_artifacts/live/media/reel"),
        "MCP live Media delivery",
    );
    let (mcp_media_live_rate, mcp_media_live_pcm) =
        daw::decode_pcm16_wav(&fs::read(&mcp_media_live_wav).expect("read MCP live Media WAV"))
            .expect("decode MCP live Media WAV");
    assert_eq!(mcp_media_live_rate, DAW_SAMPLE_RATE);
    assert!(mcp_media_live_pcm.len() >= tail_end);
    assert_stereo_bound_tones(
        &mcp_media_live_pcm[tail_start..tail_end],
        mcp_media_live_rate,
        500.0,
        None,
        "MCP live Media delivery WAV 2.1s..2.9s (bound DAW master)",
    );

    let mcp_media_gain = db_to_linear_f64(DEFAULT_MEDIA_AUDIO_GAIN_DB);
    let mcp_mov_amp = expected_lead_amp * mcp_media_gain;
    let mcp_mov_band = Some((mcp_mov_amp * 0.90, mcp_mov_amp * 1.10));

    let delivered = agent.verb("media_deliver", &["cut_v1.mov", "0", "2"]);
    assert_eq!(field(&delivered, "frames"), "2");
    assert_eq!(field(&delivered, "size"), "3840x2160");
    assert_eq!(field(&delivered, "av_equal"), "true");
    let v1_path = out.join("cut_v1.mov");
    assert!(v1_path.is_file());
    assert!(manifest_path_for(&v1_path).is_file());
    let v1_rgb = decode_ffmpeg(
        &v1_path,
        &["-vf", "scale=16:16", "-f", "rawvideo", "-pix_fmt", "rgb24"],
    );
    assert_rgb_matches(&v1_rgb, COLOR_A, "MCP pre-save cut_v1.mov video");
    let v1_audio = decode_ffmpeg(&v1_path, &["-f", "s16le", "-ac", "2"]);
    assert_pcm16_audible(&v1_audio, "MCP pre-save cut_v1.mov audio");
    let v1_pcm = pcm16_bytes_to_stereo(&v1_audio, "MCP pre-save cut_v1.mov audio");
    assert_eq!(v1_pcm.len(), 4_000, "2 frames at 24 fps / 48 kHz");
    assert_stereo_bound_tones(
        &v1_pcm[480..],
        DAW_SAMPLE_RATE,
        1_500.0,
        mcp_mov_band,
        "MCP pre-save cut_v1.mov stereo tones",
    );
    assert_matches_scaled_reference(
        &v1_pcm[480..],
        &mcp_master_pcm[480..4_000],
        mcp_media_gain,
        8,
        "MCP pre-save cut_v1.mov vs daw_out/master.wav",
    );

    let docs_before = agent.verb("query", &["project_docs"]);
    let audio_digest = field(&docs_before, "audio_daw");
    assert_ne!(audio_digest, "none", "audio_daw document is authored");
    assert_eq!(audio_digest.len(), 64, "SHA-256 digest: {docs_before}");

    // Save project in place and drop first MCP session.
    agent.save_project(None);
    drop(agent);

    // Session 2: fresh MCP server reopens project and verifies restored Audio + Media.
    let mut reopened = McpClient::new(out.clone());
    reopened.open_project("mcp_journey.bssession");

    let project_info = reopened.verb("query", &["project"]);
    assert!(
        project_info.contains("mcp_journey.bssession"),
        "{project_info}"
    );
    assert_eq!(reopened.verb("query", &["project_docs"]), docs_before);
    assert!(out.join("mcp_journey_artifacts/live/daw/score").is_dir());
    assert!(out.join("mcp_journey_artifacts/live/media/reel").is_dir());

    let restored_daw = reopened.verb("query", &["daw"]);
    assert!(restored_daw.contains("tracks=2"), "{restored_daw}");

    let restored_footage = reopened.verb("media_footage", &[]);
    assert_eq!(restored_footage, footage_before);

    // Re-deliver from the reopened session to prove bound footage & audio work live.
    let redelivered = reopened.verb("media_deliver", &["cut_v2.mov", "0", "2"]);
    assert_eq!(field(&redelivered, "frames"), "2");
    assert_eq!(field(&redelivered, "av_equal"), "true");
    let v2_path = out.join("cut_v2.mov");
    let v2_rgb = decode_ffmpeg(
        &v2_path,
        &["-vf", "scale=16:16", "-f", "rawvideo", "-pix_fmt", "rgb24"],
    );
    assert_rgb_matches(&v2_rgb, COLOR_A, "MCP reopened cut_v2.mov video");
    let v2_audio = decode_ffmpeg(&v2_path, &["-f", "s16le", "-ac", "2"]);
    assert_pcm16_audible(&v2_audio, "MCP reopened cut_v2.mov audio");
    let v2_pcm = pcm16_bytes_to_stereo(&v2_audio, "MCP reopened cut_v2.mov audio");
    assert_eq!(v2_pcm.len(), 4_000, "2 frames at 24 fps / 48 kHz");
    assert_stereo_bound_tones(
        &v2_pcm[480..],
        DAW_SAMPLE_RATE,
        1_500.0,
        mcp_mov_band,
        "MCP reopened cut_v2.mov stereo tones",
    );
    assert_matches_scaled_reference(
        &v2_pcm[480..],
        &mcp_master_pcm[480..4_000],
        mcp_media_gain,
        8,
        "MCP reopened cut_v2.mov vs daw_out/master.wav",
    );
}

#[test]
fn bad_wav_and_missing_footage_on_reopen_fail_safely() {
    let dir = Dir::new("w21b_missing_footage");
    let project = dir.file("missing.bssession");
    let bad_wav = dir.file("corrupt.wav");
    fs::write(&bad_wav, b"not a wav file").expect("write corrupt wav");
    let footage = dir.file("ephemeral.mkv");
    write_two_part_footage(&footage);
    let refused_mov = dir.file("should_not_exist.mov");

    let mut user = WindowUser::start();
    user.ctrl('N');
    user.ctrl('S');
    user.submit_path(PathRequestKind::ProjectSaveAs, &project);

    // Corrupt WAV is rejected at the prompt; the opened DAW workspace stays empty.
    user.tab(StudioId::Audio);
    user.doc_button("IMPORT WAV");
    let typed = user.app.path_requests.text().unwrap().chars().count();
    for _ in 0..typed {
        user.key(VK_BACKSPACE);
    }
    user.type_text(bad_wav.to_str().unwrap());
    user.key(VK_ENTER);
    assert!(
        user.app.path_requests.error().is_some(),
        "corrupt WAV must show prompt error"
    );
    assert!(
        user.app
            .daw_workspace()
            .expect("IMPORT WAV opens empty DAW workspace")
            .track_names()
            .is_empty(),
        "corrupt WAV must not add any track"
    );
    user.key(VK_ESCAPE);

    // Bind real footage, save, then delete the footage file before reopening.
    user.tab(StudioId::Media);
    user.doc_button("IMPORT");
    user.submit_path(AuthoringPathKind::ImportFootage, &footage);
    assert_eq!(user.app.media_footage().len(), 1);
    assert!(user.app.media_footage()[0].problem.is_none());

    user.ctrl('S');
    assert_eq!(user.app.unsaved_documents(), Vec::<&str>::new());
    drop(user);

    fs::remove_file(&footage).expect("remove footage before reopen");

    // Reopening must succeed (fail-open), report FootageError::Missing, and
    // refuse delivery without writing an output file.
    let mut reopened = WindowUser::start();
    reopened.ctrl('O');
    reopened.submit_path(PathRequestKind::ProjectOpen, &project);
    reopened.tab(StudioId::Media);
    let bound = reopened.app.media_footage();
    assert_eq!(bound.len(), 1);
    assert!(
        matches!(bound[0].problem, Some(FootageError::Missing(_))),
        "expected Missing footage error, got {:?}",
        bound[0].problem
    );

    // Command palette refuses `media_deliver` and leaves the palette open with the error.
    reopened.ctrl_shift('P');
    reopened.type_text("media_deliver");
    reopened.key(VK_TAB);
    reopened.type_text(&format!("'{}' 0 2", refused_mov.display()));
    reopened.key(VK_ENTER);
    reopened.status_contains("Missing media file");
    assert!(reopened.app.command_palette.is_open());
    assert!(!refused_mov.exists());
}
