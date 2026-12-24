//! Media NLE <-> Audio/Delivery bridge.
//!
//! Turns an [`NleDeliverySpec`] into a finished delivery package:
//!
//! 1. Validates the whole spec fail-closed (frame rate, resolution, clip
//!    counts and bounds, transitions, loudness target, names, finite floats).
//! 2. Assembles a multi-track [`nle::NleTimeline`]: back-to-back video clips on
//!    `V1` (trimmed source windows, cuts, optional cross dissolves and razor
//!    splits) plus tone clips on `A1..A4`, and checks its integrity.
//! 3. Exports a CMX 3600 EDL with [`nle::export_timeline_edl`] /
//!    [`nle::format_edl`] and verifies a bit-exact [`nle::parse_edl`] round trip.
//! 4. Mixes the audio tracks with [`nle::AudioMixer::from_timeline`] (per-clip
//!    gain and equal-power fades), measures BS.1770 loudness with
//!    [`nle::loudness_meter::LoudnessMeter`], normalizes the master toward the
//!    integrated-loudness target under a true-peak ceiling, bounces PCM16 WAV
//!    via [`daw::encode_pcm16_wav`], and re-measures the shipped PCM with both
//!    the `nle` meter and [`daw::measure_pcm16`].
//! 5. Renders a deterministic poster / contact-sheet PNG (one thumbnail per
//!    video event, sampled through [`nle::NleTimeline::resolve_mix_at_tick`],
//!    plus a program strip showing video and audio coverage).
//! 6. Emits a deterministic delivery manifest JSON with SHA-256 checksums.
//!
//! Artifacts are written all-or-nothing to `<out_dir>/<name>/` without
//! following symlinks and registered in [`AssetDb`] under
//! `media://nle_delivery/<name>/...` (EDL and manifest as
//! [`AssetKind::Generic`], the mix as [`AssetKind::Audio`], the poster as
//! [`AssetKind::Texture`]) with dependency edges `mix -> edl`,
//! `poster -> edl` and `manifest -> {edl, mix, poster}`. The database is only
//! updated once every file is in place.
//!
//! [`run_live_nle_delivery`] produces the same package from an existing edit:
//! the caller supplies the timeline, its audio mixer and a callback returning
//! real rendered program frames, instead of a synthetic [`NleDeliverySpec`].

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fmt::Write as _;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use asset_db::{AssetDb, AssetId, AssetKind, sha256_hex};
use nle::loudness_meter::{ChannelRole, LoudnessMeter};
use nle::{
    AudioMixer, ClipId, EdlDocument, Fade, FadeCurve, NleTimeline, ResolutionTier, StereoF32,
    Timecode, TimecodeRate, TrackId, TrackKind, VideoMix, export_timeline_edl, format_edl,
    parse_edl, pcm16_to_f32,
};

/// Frame rates accepted for delivery (integer, non-drop SMPTE rates).
pub const SUPPORTED_FPS: [u32; 5] = [24, 25, 30, 50, 60];
/// Audio sample rates accepted for delivery.
pub const SUPPORTED_SAMPLE_RATES: [u32; 2] = [48_000, 96_000];
/// Minimum delivery width / height in pixels.
pub const MIN_DIMENSION: u32 = 64;
/// Maximum delivery width in pixels.
pub const MAX_WIDTH: u32 = 7_680;
/// Maximum delivery height in pixels.
pub const MAX_HEIGHT: u32 = 4_320;
/// Maximum number of video clips in one spec.
pub const MAX_VIDEO_CLIPS: usize = 64;
/// Maximum number of audio clips in one spec.
pub const MAX_AUDIO_CLIPS: usize = 64;
/// Number of audio tracks (`A1..=A4`).
pub const MAX_AUDIO_TRACKS: u8 = 4;
/// Minimum program duration in seconds (several 400 ms loudness blocks).
pub const MIN_PROGRAM_SECS: u64 = 1;
/// Maximum program duration in seconds.
pub const MAX_PROGRAM_SECS: u64 = 120;
/// Maximum source media length per clip in seconds.
pub const MAX_SOURCE_SECS: u64 = 3_600;
/// Cap on the summed audio source length in sample frames (memory bound).
pub const MAX_TOTAL_AUDIO_SOURCE_SAMPLES: u64 = 24_000_000;
/// Quietest accepted integrated-loudness target in LUFS.
pub const MIN_TARGET_LUFS: f64 = -31.0;
/// Loudest accepted integrated-loudness target in LUFS.
pub const MAX_TARGET_LUFS: f64 = -10.0;
/// Lowest accepted true-peak ceiling in dBTP.
pub const MIN_TRUE_PEAK_CEILING_DBTP: f64 = -9.0;
/// Highest accepted true-peak ceiling in dBTP.
pub const MAX_TRUE_PEAK_CEILING_DBTP: f64 = -0.1;
/// Accepted per-clip gain range in dB.
pub const MIN_CLIP_GAIN_DB: f64 = -40.0;
/// Accepted per-clip gain range in dB.
pub const MAX_CLIP_GAIN_DB: f64 = 12.0;
/// Lowest accepted tone frequency in Hz.
pub const MIN_TONE_HZ: f64 = 20.0;
/// Highest accepted tone frequency in Hz (also limited to 45% of the sample rate).
pub const MAX_TONE_HZ: f64 = 20_000.0;
/// Maximum byte length of the delivery name, clip names and reels' parent names.
pub const MAX_NAME_LEN: usize = 48;
/// Maximum CMX 3600 reel name length.
pub const MAX_REEL_LEN: usize = 8;
/// Allowed deviation of the shipped mix from the LUFS target (PCM16 quantization).
pub const LUFS_TOLERANCE_LU: f64 = 0.1;
/// Allowed overshoot of the shipped mix above the true-peak ceiling (PCM16 quantization).
pub const TRUE_PEAK_TOLERANCE_DB: f64 = 0.1;
/// Allowed disagreement between the `nle` and `daw` loudness meters.
pub const CROSS_METER_TOLERANCE: f64 = 0.5;
/// Headroom kept below the true-peak ceiling when the ceiling limits the gain.
pub const TRUE_PEAK_MARGIN_DB: f64 = 0.05;
/// Maximum contact-sheet thumbnail width in pixels.
pub const THUMB_MAX_WIDTH: u32 = 160;
/// Maximum contact-sheet thumbnail height in pixels. Thumbnails keep the
/// delivery aspect ratio and fit inside `THUMB_MAX_WIDTH x THUMB_MAX_HEIGHT`.
pub const THUMB_MAX_HEIGHT: u32 = 90;
/// Contact-sheet columns.
pub const SHEET_COLUMNS: usize = 4;
/// Delivery manifest schema identifier.
pub const MANIFEST_SCHEMA: &str = "forge.nle.delivery_manifest.v1";
/// AssetDb URI scheme prefix for bridge artifacts.
pub const URI_PREFIX: &str = "media://nle_delivery";
/// Artifact roles in publication order.
pub const ROLES: [&str; 4] = ["edl", "mix", "poster", "manifest"];

const VIDEO_TRACK: &str = "V1";
const AUDIO_ASSET_BASE: u32 = 1_000;
const MIXER_GAIN_RANGE_DB: (f64, f64) = (-96.0, 24.0);
const SHEET_GUTTER: u32 = 4;
const STRIP_HEIGHT: u32 = 8;
/// Upper bound on the contact-sheet RGBA buffer; the layout stays far below it.
const MAX_POSTER_BYTES: usize = 64 * 1024 * 1024;
const SHEET_BACKGROUND: [u8; 3] = [24, 24, 28];

const WINDOWS_RESERVED: [&str; 22] = [
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

// ------------------------------------------------------------------ errors

/// Failure of a bridge run. Nothing is written or registered on error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NleDeliveryError {
    /// The spec or the output path failed validation.
    InvalidSpec(String),
    /// Timeline assembly or integrity check failed.
    Timeline(String),
    /// EDL export, formatting or round trip failed.
    Edl(String),
    /// Audio mixing, encoding or decoding failed.
    Audio(String),
    /// Loudness measurement or normalization failed.
    Loudness(String),
    /// Poster rendering or PNG encoding failed.
    Render(String),
    /// File system failure (including refused symlinks).
    Io { path: String, message: String },
    /// Asset database publication failed.
    AssetDb(String),
}

impl fmt::Display for NleDeliveryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSpec(m) => write!(f, "invalid delivery spec: {m}"),
            Self::Timeline(m) => write!(f, "timeline assembly failed: {m}"),
            Self::Edl(m) => write!(f, "EDL export failed: {m}"),
            Self::Audio(m) => write!(f, "audio mix failed: {m}"),
            Self::Loudness(m) => write!(f, "loudness check failed: {m}"),
            Self::Render(m) => write!(f, "poster render failed: {m}"),
            Self::Io { path, message } => write!(f, "I/O error at {path}: {message}"),
            Self::AssetDb(m) => write!(f, "asset database publish failed: {m}"),
        }
    }
}

impl std::error::Error for NleDeliveryError {}

type DeliveryResult<T> = Result<T, NleDeliveryError>;

fn invalid(msg: impl Into<String>) -> NleDeliveryError {
    NleDeliveryError::InvalidSpec(msg.into())
}

/// Shared by both delivery paths and the preflight before loading live sound.
pub(crate) fn validate_program_length(program: u64, fps: u32) -> DeliveryResult<()> {
    let fps = u64::from(fps);
    if !(MIN_PROGRAM_SECS * fps..=MAX_PROGRAM_SECS * fps).contains(&program) {
        return Err(invalid(format!(
            "program length {program} frames outside {MIN_PROGRAM_SECS}..={MAX_PROGRAM_SECS} s at {fps} fps"
        )));
    }
    Ok(())
}

// -------------------------------------------------------------------- spec

/// One video shot placed back to back on `V1`.
#[derive(Debug, Clone, PartialEq)]
pub struct VideoClipSpec {
    /// Unique clip identifier (ASCII letters, digits, `_`, `-`).
    pub name: String,
    /// CMX 3600 reel name (1..=8 ASCII letters, digits or `_`).
    pub reel: String,
    /// Base colour of the synthetic source picture.
    pub color: [u8; 3],
    /// Total length of the source media in frames.
    pub source_frames: u64,
    /// Trimmed source in-point in frames.
    pub source_in_frame: u64,
    /// Trimmed duration on the record side in frames.
    pub duration_frames: u64,
    /// Cross dissolve from the previous clip, in frames (`0` = straight cut).
    /// Must be `0` on the first clip and needs source handles on the previous one.
    pub dissolve_frames: u32,
    /// Razor split at this offset (frames from the clip's record start).
    pub split_at_frame: Option<u64>,
}

/// One tone clip on an audio track.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioClipSpec {
    /// Unique clip identifier (ASCII letters, digits, `_`, `-`).
    pub name: String,
    /// CMX 3600 reel name.
    pub reel: String,
    /// Audio track number `1..=4` (`A1..A4`).
    pub track: u8,
    /// Record-side start in frames.
    pub start_frame: u64,
    /// Total source length in frames.
    pub source_frames: u64,
    /// Trimmed source in-point in frames.
    pub source_in_frame: u64,
    /// Duration in frames.
    pub duration_frames: u64,
    /// Sine frequency of the synthetic source in Hz.
    pub tone_hz: f64,
    /// Peak amplitude of the synthetic source, `(0, 1]`.
    pub amplitude: f64,
    /// Equal-power pan, `-1` (left) ..= `1` (right).
    pub pan: f64,
    /// Clip gain in dB.
    pub gain_db: f64,
    /// Equal-power fade-in length in frames.
    pub fade_in_frames: u64,
    /// Equal-power fade-out length in frames.
    pub fade_out_frames: u64,
}

/// Input specification for one delivery run.
#[derive(Debug, Clone, PartialEq)]
pub struct NleDeliverySpec {
    /// Delivery name; used for the output directory, file names and EDL title.
    pub name: String,
    /// Integer frame rate (see [`SUPPORTED_FPS`]).
    pub fps: u32,
    /// Delivery picture width in pixels (even).
    pub width: u32,
    /// Delivery picture height in pixels (even).
    pub height: u32,
    /// Audio sample rate (see [`SUPPORTED_SAMPLE_RATES`]).
    pub sample_rate: u32,
    /// Integrated-loudness target in LUFS.
    pub target_lufs: f64,
    /// True-peak ceiling in dBTP.
    pub max_true_peak_dbtp: f64,
    /// Video shots in program order.
    pub video_clips: Vec<VideoClipSpec>,
    /// Audio clips (any order; no overlaps per track).
    pub audio_clips: Vec<AudioClipSpec>,
}

impl NleDeliverySpec {
    /// A 6-second, 25 fps 1080p demo cut: three trimmed shots (one dissolve,
    /// one razor split) and three tone clips on two audio tracks, delivered at
    /// -23 LUFS / -1 dBTP.
    pub fn demo(name: &str) -> Self {
        let video = |name: &str, reel: &str, color, src, inp, dur, dis, split| VideoClipSpec {
            name: name.to_string(),
            reel: reel.to_string(),
            color,
            source_frames: src,
            source_in_frame: inp,
            duration_frames: dur,
            dissolve_frames: dis,
            split_at_frame: split,
        };
        #[allow(clippy::too_many_arguments)]
        fn audio(
            name: &str,
            reel: &str,
            track: u8,
            start: u64,
            src: u64,
            inp: u64,
            dur: u64,
            hz: f64,
            amp: f64,
            pan: f64,
            fades: (u64, u64),
        ) -> AudioClipSpec {
            AudioClipSpec {
                name: name.to_string(),
                reel: reel.to_string(),
                track,
                start_frame: start,
                source_frames: src,
                source_in_frame: inp,
                duration_frames: dur,
                tone_hz: hz,
                amplitude: amp,
                pan,
                gain_db: 0.0,
                fade_in_frames: fades.0,
                fade_out_frames: fades.1,
            }
        }
        Self {
            name: name.to_string(),
            fps: 25,
            width: 1920,
            height: 1080,
            sample_rate: 48_000,
            target_lufs: -23.0,
            max_true_peak_dbtp: -1.0,
            video_clips: vec![
                video("opening", "TAPE01", [200, 60, 40], 100, 10, 50, 0, None),
                video(
                    "interview",
                    "TAPE02",
                    [40, 120, 200],
                    120,
                    20,
                    60,
                    10,
                    Some(30),
                ),
                video("closing", "TAPE03", [60, 180, 80], 80, 0, 40, 0, None),
            ],
            audio_clips: vec![
                audio(
                    "dialog",
                    "SND01",
                    1,
                    0,
                    160,
                    5,
                    150,
                    220.0,
                    0.3,
                    0.0,
                    (5, 10),
                ),
                audio(
                    "music",
                    "SND02",
                    2,
                    25,
                    100,
                    0,
                    100,
                    440.0,
                    0.2,
                    0.3,
                    (12, 12),
                ),
                audio(
                    "sting",
                    "SND03",
                    2,
                    130,
                    30,
                    4,
                    20,
                    1_000.0,
                    0.25,
                    -0.4,
                    (2, 2),
                ),
            ],
        }
    }

    /// Program length in frames (sum of the video clip durations), saturating.
    pub fn program_frames(&self) -> u64 {
        self.video_clips
            .iter()
            .fold(0_u64, |acc, c| acc.saturating_add(c.duration_frames))
    }

    /// Validates every field. Called by [`run_nle_delivery_bridge`] first.
    pub fn validate(&self) -> DeliveryResult<()> {
        validate_delivery_name(&self.name)?;
        if !SUPPORTED_FPS.contains(&self.fps) {
            return Err(invalid(format!(
                "fps {} unsupported (expected one of {SUPPORTED_FPS:?})",
                self.fps
            )));
        }
        if !SUPPORTED_SAMPLE_RATES.contains(&self.sample_rate) {
            return Err(invalid(format!(
                "sample rate {} unsupported (expected one of {SUPPORTED_SAMPLE_RATES:?})",
                self.sample_rate
            )));
        }
        if !(MIN_DIMENSION..=MAX_WIDTH).contains(&self.width)
            || !(MIN_DIMENSION..=MAX_HEIGHT).contains(&self.height)
        {
            return Err(invalid(format!(
                "resolution {}x{} outside {MIN_DIMENSION}..={MAX_WIDTH} x {MIN_DIMENSION}..={MAX_HEIGHT}",
                self.width, self.height
            )));
        }
        if !self.width.is_multiple_of(2) || !self.height.is_multiple_of(2) {
            return Err(invalid(format!(
                "resolution {}x{} must have even dimensions",
                self.width, self.height
            )));
        }
        in_range(
            "target_lufs",
            self.target_lufs,
            MIN_TARGET_LUFS,
            MAX_TARGET_LUFS,
        )?;
        in_range(
            "max_true_peak_dbtp",
            self.max_true_peak_dbtp,
            MIN_TRUE_PEAK_CEILING_DBTP,
            MAX_TRUE_PEAK_CEILING_DBTP,
        )?;

        if self.video_clips.is_empty() || self.video_clips.len() > MAX_VIDEO_CLIPS {
            return Err(invalid(format!(
                "video clip count {} outside 1..={MAX_VIDEO_CLIPS}",
                self.video_clips.len()
            )));
        }
        if self.audio_clips.is_empty() || self.audio_clips.len() > MAX_AUDIO_CLIPS {
            return Err(invalid(format!(
                "audio clip count {} outside 1..={MAX_AUDIO_CLIPS}",
                self.audio_clips.len()
            )));
        }

        let fps = u64::from(self.fps);
        let max_source = MAX_SOURCE_SECS * fps;
        let mut names = BTreeSet::new();
        let mut program: u64 = 0;
        for (i, clip) in self.video_clips.iter().enumerate() {
            let what = format!("video clip {:?}", clip.name);
            validate_ident("video clip name", &clip.name)?;
            if !names.insert(clip.name.as_str()) {
                return Err(invalid(format!("duplicate clip name {:?}", clip.name)));
            }
            validate_reel(&clip.reel)?;
            validate_window(
                &what,
                clip.source_frames,
                clip.source_in_frame,
                clip.duration_frames,
                max_source,
            )?;
            if i == 0 && clip.dissolve_frames != 0 {
                return Err(invalid(format!("{what}: the first clip cannot dissolve")));
            }
            if clip.dissolve_frames > 0 {
                let prev = &self.video_clips[i - 1];
                let handle = prev.source_frames - prev.source_in_frame - prev.duration_frames;
                if u64::from(clip.dissolve_frames) > handle {
                    return Err(invalid(format!(
                        "{what}: dissolve of {} frames needs {} frames of handle after {:?}, which has {handle}",
                        clip.dissolve_frames, clip.dissolve_frames, prev.name
                    )));
                }
                if u64::from(clip.dissolve_frames) >= clip.duration_frames {
                    return Err(invalid(format!(
                        "{what}: dissolve must be shorter than the clip"
                    )));
                }
            }
            if let Some(split) = clip.split_at_frame {
                if split == 0 || split >= clip.duration_frames {
                    return Err(invalid(format!(
                        "{what}: split at frame {split} not strictly inside 1..{}",
                        clip.duration_frames
                    )));
                }
                if split <= u64::from(clip.dissolve_frames) {
                    return Err(invalid(format!(
                        "{what}: split at frame {split} falls inside the incoming dissolve"
                    )));
                }
            }
            program += clip.duration_frames;
        }
        validate_program_length(program, self.fps)?;

        let samples_per_frame = u64::from(self.sample_rate / self.fps);
        let nyquist_cap = (f64::from(self.sample_rate) * 0.45).min(MAX_TONE_HZ);
        let mut total_source_samples: u64 = 0;
        let mut spans: BTreeMap<u8, Vec<(u64, u64, &str)>> = BTreeMap::new();
        for clip in &self.audio_clips {
            let what = format!("audio clip {:?}", clip.name);
            validate_ident("audio clip name", &clip.name)?;
            if !names.insert(clip.name.as_str()) {
                return Err(invalid(format!("duplicate clip name {:?}", clip.name)));
            }
            validate_reel(&clip.reel)?;
            if !(1..=MAX_AUDIO_TRACKS).contains(&clip.track) {
                return Err(invalid(format!(
                    "{what}: track {} outside 1..={MAX_AUDIO_TRACKS}",
                    clip.track
                )));
            }
            validate_window(
                &what,
                clip.source_frames,
                clip.source_in_frame,
                clip.duration_frames,
                max_source,
            )?;
            let end = clip
                .start_frame
                .checked_add(clip.duration_frames)
                .ok_or_else(|| invalid(format!("{what}: record range overflows")))?;
            if end > program {
                return Err(invalid(format!(
                    "{what}: ends at frame {end}, past the program end {program}"
                )));
            }
            in_range(
                &format!("{what} tone_hz"),
                clip.tone_hz,
                MIN_TONE_HZ,
                nyquist_cap,
            )?;
            finite(&format!("{what} amplitude"), clip.amplitude)?;
            if clip.amplitude <= 0.0 || clip.amplitude > 1.0 {
                return Err(invalid(format!(
                    "{what}: amplitude {} must be in (0, 1]",
                    clip.amplitude
                )));
            }
            in_range(&format!("{what} pan"), clip.pan, -1.0, 1.0)?;
            in_range(
                &format!("{what} gain_db"),
                clip.gain_db,
                MIN_CLIP_GAIN_DB,
                MAX_CLIP_GAIN_DB,
            )?;
            if clip
                .fade_in_frames
                .checked_add(clip.fade_out_frames)
                .is_none_or(|f| f > clip.duration_frames)
            {
                return Err(invalid(format!("{what}: fades longer than the clip")));
            }
            total_source_samples =
                total_source_samples.saturating_add(clip.source_frames * samples_per_frame);
            spans
                .entry(clip.track)
                .or_default()
                .push((clip.start_frame, end, clip.name.as_str()));
        }
        if total_source_samples > MAX_TOTAL_AUDIO_SOURCE_SAMPLES {
            return Err(invalid(format!(
                "audio sources total {total_source_samples} sample frames, cap {MAX_TOTAL_AUDIO_SOURCE_SAMPLES}"
            )));
        }
        for (track, mut list) in spans {
            list.sort_unstable();
            for pair in list.windows(2) {
                if pair[1].0 < pair[0].1 {
                    return Err(invalid(format!(
                        "audio clips {:?} and {:?} overlap on A{track}",
                        pair[0].2, pair[1].2
                    )));
                }
            }
        }
        Ok(())
    }
}

// --------------------------------------------------------------- validation

/// AssetDb URI prefix for a delivery name.
pub fn bridge_uri_prefix(name: &str) -> String {
    format!("{URI_PREFIX}/{name}")
}

/// Rejects empty, over-long, path-like, reserved or non-portable names.
pub fn validate_delivery_name(name: &str) -> DeliveryResult<()> {
    validate_ident("delivery name", name)?;
    let lower = name.to_ascii_lowercase();
    if WINDOWS_RESERVED.contains(&lower.as_str()) {
        return Err(invalid(format!("name {name:?} is a reserved device name")));
    }
    Ok(())
}

fn validate_ident(what: &str, s: &str) -> DeliveryResult<()> {
    if s.is_empty() || s.len() > MAX_NAME_LEN {
        return Err(invalid(format!("{what} must be 1..={MAX_NAME_LEN} bytes")));
    }
    if s.contains("..") || s.contains('/') || s.contains('\\') {
        return Err(invalid(format!("{what} {s:?} must not contain a path")));
    }
    if !s
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return Err(invalid(format!(
            "{what} {s:?} may only use ASCII letters, digits, '_' and '-'"
        )));
    }
    if s.starts_with('-') {
        return Err(invalid(format!("{what} {s:?} must not start with '-'")));
    }
    Ok(())
}

fn validate_reel(reel: &str) -> DeliveryResult<()> {
    if reel.is_empty()
        || reel.len() > MAX_REEL_LEN
        || !reel.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return Err(invalid(format!(
            "reel {reel:?} must be 1..={MAX_REEL_LEN} ASCII letters, digits or '_'"
        )));
    }
    Ok(())
}

fn validate_window(
    what: &str,
    source_frames: u64,
    source_in: u64,
    duration: u64,
    max_source: u64,
) -> DeliveryResult<()> {
    if source_frames == 0 || source_frames > max_source {
        return Err(invalid(format!(
            "{what}: source length {source_frames} frames outside 1..={max_source}"
        )));
    }
    if duration == 0 {
        return Err(invalid(format!(
            "{what}: duration must be at least one frame"
        )));
    }
    if source_in
        .checked_add(duration)
        .is_none_or(|end| end > source_frames)
    {
        return Err(invalid(format!(
            "{what}: trim {source_in}+{duration} exceeds the {source_frames}-frame source"
        )));
    }
    Ok(())
}

fn finite(what: &str, v: f64) -> DeliveryResult<f64> {
    if v.is_finite() {
        Ok(v)
    } else {
        Err(invalid(format!("{what} must be finite (got {v})")))
    }
}

fn in_range(what: &str, v: f64, lo: f64, hi: f64) -> DeliveryResult<()> {
    finite(what, v)?;
    if !(lo..=hi).contains(&v) {
        return Err(invalid(format!("{what} {v} outside {lo}..={hi}")));
    }
    Ok(())
}

/// Rejects output paths with `..` components, control characters or
/// non-UTF-8 bytes, and strips trailing `/` and `/.` so the symlink guard
/// sees the directory itself.
pub fn validate_out_dir(out_dir: &Path) -> DeliveryResult<PathBuf> {
    let Some(text) = out_dir.to_str() else {
        return Err(invalid("output directory must be valid UTF-8"));
    };
    if text.chars().any(char::is_control) {
        return Err(invalid("output directory contains control characters"));
    }
    if out_dir
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(invalid(format!(
            "output directory {text:?} must not contain '..'"
        )));
    }
    normalize_path(out_dir)
}

// ---------------------------------------------------------------- report

/// Loudness of the delivered mix.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DeliveryLoudness {
    /// Integrated loudness of the raw mix before normalization.
    pub source_integrated_lufs: f64,
    /// True peak of the raw mix before normalization.
    pub source_true_peak_dbtp: f64,
    /// Master gain applied to reach the target.
    pub applied_gain_db: f64,
    /// `true` when the true-peak ceiling, not the LUFS target, set the gain.
    pub peak_limited: bool,
    /// Integrated loudness of the shipped PCM16 mix (`nle` meter).
    pub integrated_lufs: f64,
    /// True peak of the shipped PCM16 mix (`nle` meter).
    pub true_peak_dbtp: f64,
    /// Sample peak of the shipped PCM16 mix.
    pub sample_peak_dbfs: f64,
    /// Loudness range of the shipped mix, if enough short-term blocks exist.
    pub loudness_range_lu: Option<f64>,
    /// Integrated loudness of the shipped mix measured by `daw::measure_pcm16`.
    pub daw_integrated_lufs: f64,
    /// True peak of the shipped mix measured by `daw::measure_pcm16`.
    pub daw_true_peak_dbtp: f64,
}

/// One timeline event as delivered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliveryEvent {
    pub clip_id: ClipId,
    /// Spec clip name (`<name>` and `<name>.b` for razor-split halves).
    pub name: String,
    pub track: String,
    pub reel: String,
    pub src_in: String,
    pub src_out: String,
    pub rec_in: String,
    pub rec_out: String,
    pub dissolve_frames: u32,
}

/// One written and registered artifact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliveryArtifact {
    pub role: &'static str,
    pub file: String,
    pub uri: String,
    pub path: PathBuf,
    pub asset_id: AssetId,
    pub kind: AssetKind,
    pub sha256: String,
    pub byte_len: usize,
}

/// Result of a successful run.
#[derive(Debug, Clone, PartialEq)]
pub struct NleDeliveryReport {
    pub name: String,
    /// `<out_dir>/<name>`.
    pub out_dir: PathBuf,
    pub timecode_rate: TimecodeRate,
    pub program_frames: u64,
    pub program_duration_tc: String,
    pub video_tracks: usize,
    pub audio_tracks: usize,
    /// Timeline events in EDL order.
    pub events: Vec<DeliveryEvent>,
    pub edl: EdlDocument,
    pub edl_text: String,
    pub wav_frames: u64,
    pub loudness: DeliveryLoudness,
    pub poster_size: (u32, u32),
    pub manifest_json: String,
    pub artifacts: Vec<DeliveryArtifact>,
}

impl NleDeliveryReport {
    /// Artifact for `role` (see [`ROLES`]).
    pub fn artifact(&self, role: &str) -> Option<&DeliveryArtifact> {
        self.artifacts.iter().find(|a| a.role == role)
    }
}

// ---------------------------------------------------------------- timeline

struct Assembled {
    timeline: NleTimeline,
    rate: TimecodeRate,
    /// Timeline clip id -> (display name, reel, video clip index or audio clip index).
    clip_names: BTreeMap<ClipId, String>,
    reels: BTreeMap<u32, String>,
    video_tracks: usize,
    audio_tracks: usize,
    audio_clip_ids: Vec<ClipId>,
}

fn timeline_err(stage: &str) -> impl Fn(nle::EditError) -> NleDeliveryError + '_ {
    move |e| NleDeliveryError::Timeline(format!("{stage}: {e}"))
}

fn assemble_timeline(spec: &NleDeliverySpec) -> DeliveryResult<Assembled> {
    let rate = TimecodeRate::from_integer_fps(spec.fps)
        .ok_or_else(|| invalid(format!("fps {} has no timecode rate", spec.fps)))?;
    let tps = u64::from(spec.sample_rate);
    let fps = u64::from(spec.fps);
    let ft = tps / fps;
    let audio_track_numbers: BTreeSet<u8> = spec.audio_clips.iter().map(|c| c.track).collect();
    let splits = spec
        .video_clips
        .iter()
        .filter(|c| c.split_at_frame.is_some())
        .count();
    let max_clips = spec.video_clips.len() + splits + spec.audio_clips.len();
    let mut tl = NleTimeline::new(tps, fps, 1 + audio_track_numbers.len(), max_clips);
    if tl.state().frame_ticks() != Some(ft) {
        return Err(NleDeliveryError::Timeline(
            "sample rate is not a whole number of samples per frame".into(),
        ));
    }

    let v1 = tl
        .add_track_kind(VIDEO_TRACK, TrackKind::Video)
        .map_err(timeline_err("add video track"))?;
    let mut audio_tracks: BTreeMap<u8, TrackId> = BTreeMap::new();
    for &n in &audio_track_numbers {
        let id = tl
            .add_track_kind(&format!("A{n}"), TrackKind::Audio)
            .map_err(timeline_err("add audio track"))?;
        audio_tracks.insert(n, id);
    }

    let mut clip_names = BTreeMap::new();
    let mut reels = BTreeMap::new();
    let mut video_ids = Vec::with_capacity(spec.video_clips.len());
    let mut record = 0_u64;
    for (i, clip) in spec.video_clips.iter().enumerate() {
        let asset = u32::try_from(i + 1).map_err(|_| invalid("too many video clips"))?;
        let id = tl
            .add_clip(
                v1,
                asset,
                record * ft,
                clip.duration_frames * ft,
                clip.source_in_frame * ft,
                clip.source_frames * ft,
            )
            .map_err(timeline_err("place video clip"))?;
        clip_names.insert(id, clip.name.clone());
        reels.insert(asset, clip.reel.clone());
        video_ids.push((id, record));
        record += clip.duration_frames;
    }
    for (clip, &(id, _)) in spec.video_clips.iter().zip(&video_ids) {
        if clip.dissolve_frames > 0 {
            tl.set_dissolve(id, clip.dissolve_frames)
                .map_err(timeline_err("place dissolve"))?;
        }
    }
    for (clip, &(id, rec)) in spec.video_clips.iter().zip(&video_ids) {
        if let Some(split) = clip.split_at_frame {
            let (_, right) = tl
                .razor_split(id, (rec + split) * ft)
                .map_err(timeline_err("razor split"))?;
            clip_names.insert(right, format!("{}.b", clip.name));
        }
    }

    let mut audio_clip_ids = Vec::with_capacity(spec.audio_clips.len());
    for (j, clip) in spec.audio_clips.iter().enumerate() {
        let asset = u32::try_from(j)
            .ok()
            .and_then(|j| AUDIO_ASSET_BASE.checked_add(j + 1))
            .ok_or_else(|| invalid("too many audio clips"))?;
        let track = audio_tracks
            .get(&clip.track)
            .copied()
            .ok_or_else(|| NleDeliveryError::Timeline(format!("missing track A{}", clip.track)))?;
        let id = tl
            .add_clip(
                track,
                asset,
                clip.start_frame * ft,
                clip.duration_frames * ft,
                clip.source_in_frame * ft,
                clip.source_frames * ft,
            )
            .map_err(timeline_err("place audio clip"))?;
        clip_names.insert(id, clip.name.clone());
        reels.insert(asset, clip.reel.clone());
        audio_clip_ids.push(id);
    }

    let integrity = tl.check_integrity();
    if !integrity.is_clean() {
        return Err(NleDeliveryError::Timeline(format!(
            "integrity check failed: {:?}",
            integrity.issues
        )));
    }
    if tl.total_duration_ticks() != record * ft {
        return Err(NleDeliveryError::Timeline(format!(
            "timeline length {} ticks does not match the {record}-frame program",
            tl.total_duration_ticks()
        )));
    }
    Ok(Assembled {
        timeline: tl,
        rate,
        clip_names,
        reels,
        video_tracks: 1,
        audio_tracks: audio_track_numbers.len(),
        audio_clip_ids,
    })
}

fn export_edl(spec: &NleDeliverySpec, asm: &Assembled) -> DeliveryResult<(EdlDocument, String)> {
    let doc = export_timeline_edl(&asm.timeline, &spec.name, asm.rate, |asset| {
        asm.reels.get(&asset).cloned()
    })
    .map_err(|e| NleDeliveryError::Edl(e.to_string()))?;
    let text = format_edl(&doc).map_err(|e| NleDeliveryError::Edl(e.to_string()))?;
    let parsed = parse_edl(&text, asm.rate).map_err(|e| NleDeliveryError::Edl(e.to_string()))?;
    if parsed != doc {
        return Err(NleDeliveryError::Edl(
            "formatted EDL does not parse back to the exported document".into(),
        ));
    }
    let expected = asm.timeline.state().clips.len();
    if doc.events.len() != expected {
        return Err(NleDeliveryError::Edl(format!(
            "EDL has {} events for {expected} timeline clips",
            doc.events.len()
        )));
    }
    Ok((doc, text))
}

fn delivery_events(asm: &Assembled, doc: &EdlDocument) -> DeliveryResult<Vec<DeliveryEvent>> {
    let state = asm.timeline.state();
    let mut clips: Vec<_> = state.clips.values().collect();
    clips.sort_by_key(|c| (c.start_tick, c.track_id, c.id));
    if clips.len() != doc.events.len() {
        return Err(NleDeliveryError::Edl("event count mismatch".into()));
    }
    clips
        .into_iter()
        .zip(&doc.events)
        .map(|(clip, ev)| {
            Ok(DeliveryEvent {
                clip_id: clip.id,
                name: asm.clip_names.get(&clip.id).cloned().ok_or_else(|| {
                    NleDeliveryError::Timeline(format!("unnamed clip {}", clip.id))
                })?,
                track: state
                    .tracks
                    .get(&clip.track_id)
                    .cloned()
                    .unwrap_or_default(),
                reel: ev.reel.clone(),
                src_in: ev.src_in.to_string(),
                src_out: ev.src_out.to_string(),
                rec_in: ev.rec_in.to_string(),
                rec_out: ev.rec_out.to_string(),
                dissolve_frames: asm.timeline.transition(clip.id).map_or(0, |(_, f)| f),
            })
        })
        .collect()
}

// ------------------------------------------------------------------- audio

fn tone_source(clip: &AudioClipSpec, sample_rate: u32, samples: u64) -> Arc<[StereoF32]> {
    let theta = (clip.pan + 1.0) * std::f64::consts::FRAC_PI_4;
    let (gl, gr) = (theta.cos(), theta.sin());
    let w = std::f64::consts::TAU * clip.tone_hz / f64::from(sample_rate);
    (0..samples)
        .map(|n| {
            // Reduce the phase per sample index to keep precision on long sources.
            let phase = (w * n as f64) % std::f64::consts::TAU;
            let s = clip.amplitude * phase.sin();
            [(s * gl) as f32, (s * gr) as f32]
        })
        .collect()
}

struct MixOutcome {
    pcm: Vec<[i16; 2]>,
    wav: Vec<u8>,
    loudness: DeliveryLoudness,
}

fn measure_nle(
    sample_rate: u32,
    frames: &[StereoF32],
) -> DeliveryResult<nle::loudness_meter::LoudnessReport> {
    let mut meter = LoudnessMeter::new(sample_rate, &[ChannelRole::Left, ChannelRole::Right])
        .map_err(|e| NleDeliveryError::Loudness(e.to_string()))?;
    let interleaved: Vec<f32> = frames.iter().flatten().copied().collect();
    meter
        .push_interleaved(&interleaved)
        .map_err(|e| NleDeliveryError::Loudness(e.to_string()))?;
    Ok(meter.report())
}

fn render_mix(
    spec: &NleDeliverySpec,
    asm: &Assembled,
    program_frames: u64,
) -> DeliveryResult<MixOutcome> {
    let sr = spec.sample_rate;
    let spf = u64::from(sr / spec.fps);
    let mut sources = BTreeMap::new();
    let mut fades = BTreeMap::new();
    let mut gains = BTreeMap::new();
    for (j, (clip, &id)) in spec.audio_clips.iter().zip(&asm.audio_clip_ids).enumerate() {
        let asset = AUDIO_ASSET_BASE + j as u32 + 1;
        sources.insert(asset, tone_source(clip, sr, clip.source_frames * spf));
        fades.insert(
            id,
            (
                Fade::new(clip.fade_in_frames * spf, FadeCurve::EqualPower),
                Fade::new(clip.fade_out_frames * spf, FadeCurve::EqualPower),
            ),
        );
        gains.insert(id, clip.gain_db as f32);
    }
    let mixer = AudioMixer::from_timeline(&asm.timeline, sr, &sources, &fades, &gains)
        .map_err(NleDeliveryError::Audio)?;
    master_mix(spec, mixer, program_frames)
}

/// Mixes `program_frames` of `mixer`, normalizes to the spec's loudness target
/// under its true-peak ceiling, encodes the WAV and re-measures the result.
/// Only the spec's format and loudness fields are used, not its clips.
fn master_mix(
    spec: &NleDeliverySpec,
    mut mixer: AudioMixer,
    program_frames: u64,
) -> DeliveryResult<MixOutcome> {
    let sr = spec.sample_rate;
    let spf = u64::from(sr / spec.fps);
    let total = program_frames * spf;
    if mixer.duration_frames() > total {
        return Err(NleDeliveryError::Audio(
            "audio extends past the program end".into(),
        ));
    }
    let len = usize::try_from(total).map_err(|_| NleDeliveryError::Audio("mix too long".into()))?;

    let mut raw = vec![[0.0_f32; 2]; len];
    let stats = mixer.mix_into(0, &mut raw);
    if stats.non_finite > 0 {
        return Err(NleDeliveryError::Audio(format!(
            "raw mix has {} non-finite samples",
            stats.non_finite
        )));
    }
    let before = measure_nle(sr, &raw)?;
    let source_lufs = before
        .integrated_lufs
        .ok_or_else(|| NleDeliveryError::Loudness("mix is silent or below the gate".into()))?;
    let source_tp = before
        .true_peak_dbtp_approx
        .ok_or_else(|| NleDeliveryError::Loudness("mix has no measurable peak".into()))?;

    let loudness_gain = spec.target_lufs - source_lufs;
    let peak_gain = spec.max_true_peak_dbtp - TRUE_PEAK_MARGIN_DB - source_tp;
    let peak_limited = peak_gain < loudness_gain;
    let gain = loudness_gain.min(peak_gain);
    if !gain.is_finite() || !(MIXER_GAIN_RANGE_DB.0..=MIXER_GAIN_RANGE_DB.1).contains(&gain) {
        return Err(NleDeliveryError::Loudness(format!(
            "required master gain {gain:.2} dB outside {}..={} dB",
            MIXER_GAIN_RANGE_DB.0, MIXER_GAIN_RANGE_DB.1
        )));
    }
    mixer
        .set_master_gain_db(gain as f32)
        .map_err(NleDeliveryError::Audio)?;
    let mut mixed = vec![[0.0_f32; 2]; len];
    let stats = mixer.mix_into(0, &mut mixed);
    if stats.non_finite > 0 || stats.clipped > 0 {
        return Err(NleDeliveryError::Audio(format!(
            "normalized mix has {} non-finite and {} clipped samples",
            stats.non_finite, stats.clipped
        )));
    }
    let as_f64: Vec<[f64; 2]> = mixed
        .iter()
        .map(|f| [f64::from(f[0]), f64::from(f[1])])
        .collect();
    let wav = daw::encode_pcm16_wav(sr, &as_f64);
    let (decoded_rate, pcm) =
        daw::decode_pcm16_wav(&wav).map_err(|e| NleDeliveryError::Audio(e.to_string()))?;
    if decoded_rate != sr || pcm.len() != len {
        return Err(NleDeliveryError::Audio(format!(
            "WAV round trip returned {} frames at {decoded_rate} Hz, expected {len} at {sr} Hz",
            pcm.len()
        )));
    }

    let after = measure_nle(sr, &pcm16_to_f32(&pcm))?;
    let integrated = after
        .integrated_lufs
        .ok_or_else(|| NleDeliveryError::Loudness("shipped mix is silent".into()))?;
    let true_peak = after
        .true_peak_dbtp_approx
        .ok_or_else(|| NleDeliveryError::Loudness("shipped mix has no peak".into()))?;
    let sample_peak = after
        .sample_peak_dbfs
        .ok_or_else(|| NleDeliveryError::Loudness("shipped mix has no sample peak".into()))?;
    let daw_report =
        daw::measure_pcm16(&pcm, sr).map_err(|e| NleDeliveryError::Loudness(e.to_string()))?;

    if true_peak > spec.max_true_peak_dbtp + TRUE_PEAK_TOLERANCE_DB {
        return Err(NleDeliveryError::Loudness(format!(
            "true peak {true_peak:.2} dBTP exceeds the {:.2} dBTP ceiling",
            spec.max_true_peak_dbtp
        )));
    }
    if !peak_limited && (integrated - spec.target_lufs).abs() > LUFS_TOLERANCE_LU {
        return Err(NleDeliveryError::Loudness(format!(
            "integrated loudness {integrated:.2} LUFS misses the {:.2} LUFS target",
            spec.target_lufs
        )));
    }
    if !daw_report.integrated_lufs.is_finite()
        || (daw_report.integrated_lufs - integrated).abs() > CROSS_METER_TOLERANCE
        || !daw_report.true_peak_dbtp.is_finite()
        || (daw_report.true_peak_dbtp - true_peak).abs() > CROSS_METER_TOLERANCE
    {
        return Err(NleDeliveryError::Loudness(format!(
            "nle ({integrated:.2} LUFS, {true_peak:.2} dBTP) and daw ({:.2} LUFS, {:.2} dBTP) meters disagree",
            daw_report.integrated_lufs, daw_report.true_peak_dbtp
        )));
    }

    Ok(MixOutcome {
        pcm,
        wav,
        loudness: DeliveryLoudness {
            source_integrated_lufs: source_lufs,
            source_true_peak_dbtp: source_tp,
            applied_gain_db: gain,
            peak_limited,
            integrated_lufs: integrated,
            true_peak_dbtp: true_peak,
            sample_peak_dbfs: sample_peak,
            loudness_range_lu: after.loudness_range_lu,
            daw_integrated_lufs: daw_report.integrated_lufs,
            daw_true_peak_dbtp: daw_report.true_peak_dbtp,
        },
    })
}

// ------------------------------------------------------------------ poster

/// Deterministic synthetic source picture: a shaded, checkered base colour
/// with a white bar whose position encodes the source frame number.
pub fn source_pixel(
    color: [u8; 3],
    frame: u64,
    x: u64,
    y: u64,
    width: u64,
    height: u64,
) -> [u8; 3] {
    let width = width.max(1);
    let height = height.max(1);
    let bar_x = (frame % 64) * width / 64;
    let bar_w = (width / 32).max(1);
    if x >= bar_x && x < bar_x + bar_w {
        return [240, 240, 240];
    }
    let shade = 128 + 127 * (height - 1 - y.min(height - 1)) / (height - 1).max(1);
    let checker = (x * 8 / width + y * 8 / height).is_multiple_of(2);
    let s = if checker { shade } else { shade * 7 / 8 };
    color.map(|c| (u64::from(c) * s / 255) as u8)
}

fn mix_pixel(spec: &NleDeliverySpec, mix: &VideoMix, x: u64, y: u64) -> DeliveryResult<[u8; 3]> {
    let w = u64::from(spec.width);
    let h = u64::from(spec.height);
    let color_of = |asset: u32| -> DeliveryResult<[u8; 3]> {
        (asset as usize)
            .checked_sub(1)
            .and_then(|i| spec.video_clips.get(i))
            .map(|c| c.color)
            .ok_or_else(|| NleDeliveryError::Render(format!("unknown video asset {asset}")))
    };
    let inc = source_pixel(
        color_of(mix.incoming.asset_id)?,
        mix.incoming.source_frame,
        x,
        y,
        w,
        h,
    );
    let Some(out) = &mix.outgoing else {
        return Ok(inc);
    };
    let outp = source_pixel(color_of(out.asset_id)?, out.source_frame, x, y, w, h);
    let wi = mix.incoming_weight.clamp(0.0, 1.0);
    let mut px = [0_u8; 3];
    for c in 0..3 {
        let v = f64::from(outp[c]) * (1.0 - wi) + f64::from(inc[c]) * wi;
        px[c] = v.round().clamp(0.0, 255.0) as u8;
    }
    Ok(px)
}

/// Contact-sheet dimensions `(sheet_w, sheet_h, thumb_w, thumb_h)` for a
/// delivery resolution and number of video events.
///
/// Each thumbnail keeps the delivery aspect ratio and fits inside
/// `THUMB_MAX_WIDTH x THUMB_MAX_HEIGHT`, so tall portrait specs stay as small
/// as landscape ones. All arithmetic saturates instead of wrapping.
pub fn poster_layout(width: u32, height: u32, events: usize) -> (u32, u32, u32, u32) {
    let width = u64::from(width.max(1));
    let height = u64::from(height.max(1));
    let max_w = u64::from(THUMB_MAX_WIDTH);
    let max_h = u64::from(THUMB_MAX_HEIGHT);
    let mut tw = width.min(max_w);
    let mut th = (tw * height / width).max(1);
    if th > max_h {
        th = max_h;
        tw = (max_h * width / height).clamp(1, max_w);
    }
    let events = u64::try_from(events.max(1)).unwrap_or(u64::MAX);
    let cols = events.min(SHEET_COLUMNS as u64);
    let rows = events.div_ceil(SHEET_COLUMNS as u64);
    let gutter = u64::from(SHEET_GUTTER);
    let sheet_w = cols
        .saturating_mul(tw)
        .saturating_add(cols.saturating_add(1).saturating_mul(gutter));
    let sheet_h = rows
        .saturating_mul(th)
        .saturating_add(rows.saturating_add(1).saturating_mul(gutter))
        .saturating_add(u64::from(STRIP_HEIGHT))
        .saturating_add(gutter);
    let clamp = |v: u64| u32::try_from(v).unwrap_or(u32::MAX);
    (clamp(sheet_w), clamp(sheet_h), clamp(tw), clamp(th))
}

fn render_poster(
    spec: &NleDeliverySpec,
    asm: &Assembled,
    program_frames: u64,
) -> DeliveryResult<((u32, u32), Vec<u8>)> {
    let ft = asm
        .timeline
        .state()
        .frame_ticks()
        .ok_or_else(|| NleDeliveryError::Render("invalid frame clock".into()))?;
    let full = (spec.width as usize, spec.height as usize);
    let mut resolved: Option<(u64, Option<VideoMix>)> = None;
    compose_poster(spec, &asm.timeline, program_frames, |frame, x, y| {
        if resolved.as_ref().is_none_or(|(f, _)| *f != frame) {
            let mix =
                asm.timeline
                    .resolve_mix_at_tick(frame * ft, ResolutionTier::Full4K, full, full);
            resolved = Some((frame, mix));
        }
        match &resolved {
            Some((_, Some(mix))) => mix_pixel(spec, mix, x, y).map(Some),
            _ => Ok(None),
        }
    })
}

/// Lays out the contact sheet for the video clips of `timeline`.
///
/// `pixel(frame, x, y)` returns the program picture at full-resolution
/// coordinates, or `None` where the program has no picture. All pixels of one
/// frame are requested consecutively.
fn compose_poster(
    spec: &NleDeliverySpec,
    timeline: &NleTimeline,
    program_frames: u64,
    mut pixel: impl FnMut(u64, u64, u64) -> DeliveryResult<Option<[u8; 3]>>,
) -> DeliveryResult<((u32, u32), Vec<u8>)> {
    let state = timeline.state();
    let ft = state
        .frame_ticks()
        .ok_or_else(|| NleDeliveryError::Render("invalid frame clock".into()))?;
    let mut video: Vec<_> = state
        .clips
        .values()
        .filter(|c| state.track_kind(c.track_id) == Some(TrackKind::Video))
        .collect();
    video.sort_by_key(|c| (c.start_tick, c.id));
    let (sw, sh, tw, th) = poster_layout(spec.width, spec.height, video.len());
    let bytes = (sw as usize)
        .checked_mul(sh as usize)
        .and_then(|px| px.checked_mul(4))
        .filter(|&b| b <= MAX_POSTER_BYTES)
        .ok_or_else(|| NleDeliveryError::Render(format!("poster {sw}x{sh} too large")))?;
    let mut rgba = vec![0_u8; bytes];
    let put = |rgba: &mut [u8], x: u32, y: u32, px: [u8; 3]| {
        let i = (y as usize * sw as usize + x as usize) * 4;
        rgba[i..i + 3].copy_from_slice(&px);
        rgba[i + 3] = 255;
    };
    for y in 0..sh {
        for x in 0..sw {
            put(&mut rgba, x, y, SHEET_BACKGROUND);
        }
    }
    let w = u64::from(spec.width);
    let h = u64::from(spec.height);
    for (k, clip) in video.iter().enumerate() {
        let mid_frame = clip.start_tick / ft + clip.duration_ticks / ft / 2;
        let col = (k % SHEET_COLUMNS) as u32;
        let row = (k / SHEET_COLUMNS) as u32;
        let ox = SHEET_GUTTER + col * (tw + SHEET_GUTTER);
        let oy = SHEET_GUTTER + row * (th + SHEET_GUTTER);
        for ty in 0..th {
            for tx in 0..tw {
                let x = u64::from(tx) * w / u64::from(tw);
                let y = u64::from(ty) * h / u64::from(th);
                let px = pixel(mid_frame, x, y)?.ok_or_else(|| {
                    NleDeliveryError::Render(format!("no picture at frame {mid_frame}"))
                })?;
                put(&mut rgba, ox + tx, oy + ty, px);
            }
        }
    }

    // Program strip: top half the picture centre over time, bottom half
    // audio coverage (green where any audio clip plays).
    let strip_y = sh - SHEET_GUTTER - STRIP_HEIGHT;
    let strip_w = u64::from(sw - 2 * SHEET_GUTTER);
    for sx in 0..strip_w {
        let frame = sx * program_frames / strip_w;
        let tick = frame * ft;
        let picture = pixel(frame, w / 2, h / 2)?.unwrap_or([0, 0, 0]);
        let audible = state.clips.values().any(|c| {
            state.track_kind(c.track_id) == Some(TrackKind::Audio)
                && tick >= c.start_tick
                && tick < c.end_tick()
        });
        let audio_px = if audible { [40, 200, 90] } else { [60, 20, 20] };
        let x = SHEET_GUTTER + sx as u32;
        for dy in 0..STRIP_HEIGHT {
            let px = if dy < STRIP_HEIGHT / 2 {
                picture
            } else {
                audio_px
            };
            put(&mut rgba, x, strip_y + dy, px);
        }
    }
    Ok(((sw, sh), rgba))
}

// ---------------------------------------------------------------- manifest

fn fixed(v: f64) -> String {
    if v.is_finite() {
        let s = format!("{v:.3}");
        if s == "-0.000" {
            "0.000".to_string()
        } else {
            s
        }
    } else {
        "null".to_string()
    }
}

fn json_str(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for ch in s.chars() {
        match ch {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(o, "\\u{:04x}", c as u32);
            }
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

#[allow(clippy::too_many_arguments)]
fn manifest_json(
    spec: &NleDeliverySpec,
    rate: TimecodeRate,
    program_frames: u64,
    duration_tc: &str,
    events: &[DeliveryEvent],
    loudness: &DeliveryLoudness,
    wav_frames: u64,
    poster_size: (u32, u32),
    entries: &[(&'static str, String, AssetKind, Vec<u8>)],
) -> String {
    let mut o = String::from("{\n");
    let _ = writeln!(o, "  \"schema\": {},", json_str(MANIFEST_SCHEMA));
    let _ = writeln!(o, "  \"name\": {},", json_str(&spec.name));
    let _ = writeln!(
        o,
        "  \"video\": {{\"fps\": {}, \"width\": {}, \"height\": {}, \"timecode\": {}, \"drop_frame\": {}, \"program_frames\": {program_frames}, \"duration\": {}}},",
        spec.fps,
        spec.width,
        spec.height,
        json_str(&format!("{}fps", rate.nominal_fps())),
        rate.is_drop_frame(),
        json_str(duration_tc),
    );
    let _ = writeln!(
        o,
        "  \"audio\": {{\"sample_rate\": {}, \"channels\": 2, \"bits\": 16, \"frames\": {wav_frames}, \"target_lufs\": {}, \"max_true_peak_dbtp\": {}, \"source_integrated_lufs\": {}, \"source_true_peak_dbtp\": {}, \"applied_gain_db\": {}, \"peak_limited\": {}, \"integrated_lufs\": {}, \"true_peak_dbtp\": {}, \"sample_peak_dbfs\": {}, \"loudness_range_lu\": {}, \"daw_integrated_lufs\": {}, \"daw_true_peak_dbtp\": {}}},",
        spec.sample_rate,
        fixed(spec.target_lufs),
        fixed(spec.max_true_peak_dbtp),
        fixed(loudness.source_integrated_lufs),
        fixed(loudness.source_true_peak_dbtp),
        fixed(loudness.applied_gain_db),
        loudness.peak_limited,
        fixed(loudness.integrated_lufs),
        fixed(loudness.true_peak_dbtp),
        fixed(loudness.sample_peak_dbfs),
        loudness
            .loudness_range_lu
            .map_or_else(|| "null".to_string(), fixed),
        fixed(loudness.daw_integrated_lufs),
        fixed(loudness.daw_true_peak_dbtp),
    );
    let _ = writeln!(
        o,
        "  \"poster\": {{\"width\": {}, \"height\": {}}},",
        poster_size.0, poster_size.1
    );
    let rows: Vec<String> = events
        .iter()
        .enumerate()
        .map(|(i, e)| {
            format!(
                "{{\"event\": {}, \"clip\": {}, \"track\": {}, \"reel\": {}, \"src_in\": {}, \"src_out\": {}, \"rec_in\": {}, \"rec_out\": {}, \"dissolve_frames\": {}}}",
                i + 1,
                json_str(&e.name),
                json_str(&e.track),
                json_str(&e.reel),
                json_str(&e.src_in),
                json_str(&e.src_out),
                json_str(&e.rec_in),
                json_str(&e.rec_out),
                e.dissolve_frames
            )
        })
        .collect();
    let _ = writeln!(o, "  \"events\": [\n    {}\n  ],", rows.join(",\n    "));
    let rows: Vec<String> = entries
        .iter()
        .map(|(role, file, kind, bytes)| {
            format!(
                "{{\"role\": {}, \"file\": {}, \"kind\": {}, \"bytes\": {}, \"sha256\": {}}}",
                json_str(role),
                json_str(file),
                json_str(kind.as_str()),
                bytes.len(),
                json_str(&sha256_hex(bytes))
            )
        })
        .collect();
    let _ = writeln!(o, "  \"artifacts\": [\n    {}\n  ]", rows.join(",\n    "));
    o.push_str("}\n");
    o
}

// ------------------------------------------------------------ artifact I/O

fn io_err(path: &Path, e: std::io::Error) -> NleDeliveryError {
    NleDeliveryError::Io {
        path: path.display().to_string(),
        message: e.to_string(),
    }
}

fn io_msg(path: &Path, message: &str) -> NleDeliveryError {
    NleDeliveryError::Io {
        path: path.display().to_string(),
        message: message.to_string(),
    }
}

/// Rebuilds `path` from its components, dropping trailing `/` and `/.`.
///
/// POSIX resolves a trailing `/` or `/.` through a final symlink, so
/// `lstat("link/")` reports the target directory; every path checked for
/// symlinks goes through here first. An empty result is refused.
fn normalize_path(path: &Path) -> DeliveryResult<PathBuf> {
    let normalized: PathBuf = path.components().collect();
    if normalized.as_os_str().is_empty() {
        return Err(io_msg(path, "empty path"));
    }
    Ok(normalized)
}

/// `symlink_metadata` of `path` without following links, `None` if absent.
fn lstat(path: &Path) -> DeliveryResult<Option<std::fs::Metadata>> {
    let path = normalize_path(path)?;
    match std::fs::symlink_metadata(&path) {
        Ok(m) => Ok(Some(m)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io_err(&path, e)),
    }
}

/// Fails unless `path` is a real directory (not a symlink to one).
fn require_real_dir(path: &Path, meta: &std::fs::Metadata) -> DeliveryResult<()> {
    if meta.file_type().is_symlink() {
        return Err(io_msg(
            path,
            "refusing to use a symbolic link as a directory",
        ));
    }
    if !meta.is_dir() {
        return Err(io_msg(path, "exists and is not a directory"));
    }
    Ok(())
}

/// Creates `dir` and any missing parents one level at a time.
///
/// Every existing ancestor of `dir` (up to the filesystem root) and `dir`
/// itself, if present, must be a real directory, not a symbolic link; this is
/// checked before anything is created. Every component created here must
/// also end up a real directory.
fn create_real_dir_all(dir: &Path) -> DeliveryResult<()> {
    let dir = normalize_path(dir)?;
    let mut missing: Vec<&Path> = Vec::new();
    let mut found_existing = false;
    for cur in dir.ancestors() {
        if cur.as_os_str().is_empty() {
            break;
        }
        match lstat(cur)? {
            Some(meta) => {
                require_real_dir(cur, &meta)?;
                found_existing = true;
            }
            None if found_existing => {
                return Err(io_msg(cur, "ancestor vanished during directory checks"));
            }
            None => missing.push(cur),
        }
    }
    for d in missing.into_iter().rev() {
        match std::fs::create_dir(d) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(io_err(d, e)),
        }
        match lstat(d)? {
            Some(meta) => require_real_dir(d, &meta)?,
            None => return Err(io_msg(d, "vanished after creation")),
        }
    }
    Ok(())
}

/// Creates a fresh, uniquely named staging directory inside `out_dir`.
fn create_staging_dir(out_dir: &Path, name: &str) -> DeliveryResult<PathBuf> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let pid = std::process::id();
    for _ in 0..64 {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = out_dir.join(format!(".{name}.staging-{pid}-{n}"));
        match std::fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(io_err(&dir, e)),
        }
    }
    Err(io_msg(
        out_dir,
        "could not create a unique staging directory",
    ))
}

fn require_real_ancestors(path: &Path) -> DeliveryResult<()> {
    for dir in path.ancestors().take_while(|p| !p.as_os_str().is_empty()) {
        let meta =
            lstat(dir)?.ok_or_else(|| io_msg(dir, "directory vanished during publication"))?;
        require_real_dir(dir, &meta)?;
    }
    Ok(())
}

/// The stage can also contain an un-restored original, or a file deposited
/// independently during publication. Clean up only entries we still own.
#[derive(Clone)]
struct TrackedFile {
    id: foundation::file_id::FileId,
    meta: std::fs::Metadata,
}

impl TrackedFile {
    fn from_path(path: &Path) -> std::io::Result<Self> {
        let meta = std::fs::symlink_metadata(path)?;
        let id = foundation::file_id::FileId::from_path(path)?;
        Ok(Self { id, meta })
    }
}

#[derive(Default)]
struct StageCleanup {
    files: BTreeMap<PathBuf, TrackedFile>,
    previous: bool,
    retain: bool,
}

impl StageCleanup {
    fn check_file(&self, path: &Path) -> DeliveryResult<()> {
        let changed = || io_msg(path, "staging file missing or changed");
        let ours = self.files.get(path).ok_or_else(changed)?;
        let _ = lstat(path)?.ok_or_else(changed)?;
        let current = TrackedFile::from_path(path).map_err(|_| changed())?;
        if ours.id != current.id
            || !current.meta.is_file()
            || ours.meta.len() != current.meta.len()
            || ours.meta.modified().ok() != current.meta.modified().ok()
        {
            return Err(changed());
        }
        Ok(())
    }

    fn finish(&self, staging: &Path) -> DeliveryResult<()> {
        if self.retain {
            return Ok(());
        }
        require_real_ancestors(staging)?;
        let backup = staging.join(".previous");
        if self.previous {
            require_real_ancestors(&backup)?;
        }
        for file in self.files.keys() {
            if lstat(file)?.is_some() {
                self.check_file(file)?;
                std::fs::remove_file(file).map_err(|e| io_err(file, e))?;
            }
        }
        if self.previous {
            std::fs::remove_dir(&backup).map_err(|e| io_err(&backup, e))?;
        }
        std::fs::remove_dir(staging).map_err(|e| io_err(staging, e))
    }
}

fn write_new_file(path: &Path, bytes: &[u8], cleanup: &mut StageCleanup) -> DeliveryResult<()> {
    use std::io::Write as _;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|e| io_err(path, e))?;
    let written = f.write_all(bytes).and_then(|()| f.sync_all());
    drop(f);
    if lstat(path)?.is_some()
        && let Ok(entry) = TrackedFile::from_path(path)
    {
        cleanup.files.insert(path.to_owned(), entry);
    }
    written.map_err(|e| io_err(path, e))
}

/// Writes `files` into `job_dir` (= `out_dir/<name>`) all-or-nothing.
///
/// Symlinks are refused on `out_dir`, the job directory, every directory
/// created under `out_dir` and every artifact target. Files are staged in a
/// private directory; a fresh job directory is renamed into place in one
/// step, while an existing one has each target swapped in by rename with the
/// previous file kept as a backup. If restoration fails, keep the backup and
/// report its path alongside the original error.
fn write_artifacts_atomically(
    out_dir: &Path,
    job_dir: &Path,
    name: &str,
    files: &[(&str, &[u8])],
) -> DeliveryResult<()> {
    create_real_dir_all(out_dir)?;
    let job_exists = match lstat(job_dir)? {
        Some(meta) => {
            require_real_dir(job_dir, &meta)?;
            true
        }
        None => false,
    };
    if job_exists {
        for (file, _) in files {
            let target = job_dir.join(file);
            if let Some(meta) = lstat(&target)? {
                if meta.file_type().is_symlink() {
                    return Err(io_msg(&target, "refusing to overwrite a symbolic link"));
                }
                if !meta.is_file() {
                    return Err(io_msg(&target, "exists and is not a regular file"));
                }
            }
        }
    }

    let staging = create_staging_dir(out_dir, name)?;
    let mut cleanup = StageCleanup::default();
    let mut result = stage_and_commit(&staging, job_dir, job_exists, files, &mut cleanup);
    // A successful fresh rename has already consumed the stage. Do not touch
    // that name again, even if another writer immediately reuses it.
    if (job_exists || result.is_err())
        && let Err(error) = cleanup.finish(&staging)
    {
        if let Err(NleDeliveryError::Io { message, .. }) = &mut result {
            message.push_str(&format!(" (cleanup failed: {error})"));
        } else {
            // The files are committed. A warning must not prevent DB adoption,
            // even if the diagnostic stream itself is unavailable.
            use std::io::Write as _;
            let _ = writeln!(
                std::io::stderr().lock(),
                "NLE delivery published, cleanup failed: {error}"
            );
        }
    }
    result
}

fn stage_and_commit(
    staging: &Path,
    job_dir: &Path,
    job_exists: bool,
    files: &[(&str, &[u8])],
    cleanup: &mut StageCleanup,
) -> DeliveryResult<()> {
    #[cfg(test)]
    if let Some((last, _)) = files.last() {
        rollback_tests::before_writes(staging, job_dir, last);
    }
    for (file, bytes) in files {
        write_new_file(&staging.join(file), bytes, cleanup)?;
    }
    if !job_exists {
        if lstat(job_dir)?.is_some() {
            return Err(io_msg(job_dir, "target appeared during publication"));
        }
        return std::fs::rename(staging, job_dir).map_err(|e| io_err(job_dir, e));
    }
    let backup = staging.join(".previous");
    std::fs::create_dir(&backup).map_err(|e| io_err(&backup, e))?;
    cleanup.previous = true;
    let mut done = Vec::with_capacity(files.len());
    let mut failure = None;
    for &(file, bytes) in files {
        let target = job_dir.join(file);
        let previous = backup.join(file);
        let staged = staging.join(file);
        let mut install = || {
            require_real_ancestors(job_dir)?;
            require_real_ancestors(&backup)?;
            let old = lstat(&target)?;
            let had_previous = old.is_some();
            if let Some(meta) = old {
                if meta.file_type().is_symlink() {
                    return Err(io_msg(&target, "refusing to overwrite a symbolic link"));
                }
                if !meta.is_file() {
                    return Err(io_msg(&target, "exists and is not a regular file"));
                }
                if lstat(&previous)?.is_some() {
                    return Err(io_msg(&previous, "backup path occupied"));
                }
                let tracked = TrackedFile {
                    id: foundation::file_id::FileId::from_path(&target)
                        .map_err(|e| io_err(&target, e))?,
                    meta,
                };
                std::fs::rename(&target, &previous).map_err(|e| io_err(&target, e))?;
                cleanup.files.insert(previous.clone(), tracked);
            }
            done.push((file, had_previous, None));
            #[cfg(test)]
            if done.len() == files.len() {
                rollback_tests::before_last_install(staging, &target);
            }
            require_real_ancestors(job_dir)?;
            if lstat(&target)?.is_some() {
                return Err(io_msg(&target, "target appeared during publication"));
            }
            require_real_ancestors(staging)?;
            cleanup.check_file(&staged)?;
            std::fs::rename(&staged, &target).map_err(|e| io_err(&target, e))?;
            cleanup.files.remove(&staged);
            done.last_mut().unwrap().2 = Some(bytes);
            Ok(())
        };
        if let Err(error) = install() {
            failure = Some(error);
            break;
        }
    }
    let Some(mut err) = failure else {
        return Ok(());
    };
    for (file, had_previous, installed) in done.into_iter().rev() {
        if !had_previous && installed.is_none() {
            continue;
        }
        let target = job_dir.join(file);
        let previous = backup.join(file);
        let mut restore = || {
            require_real_ancestors(job_dir)?;
            let current = lstat(&target)?;
            if let Some(meta) = &current {
                let changed = || io_msg(&target, "target occupied or edited");
                let expected = installed.ok_or_else(changed)?;
                if !meta.is_file() || meta.len() != expected.len() as u64 {
                    return Err(changed());
                }
                use std::io::Read as _;
                let mut input = std::fs::File::open(&target).map_err(|e| io_err(&target, e))?;
                let mut buf = [0; 8192];
                for part in expected.chunks(buf.len()) {
                    input
                        .read_exact(&mut buf[..part.len()])
                        .map_err(|e| io_err(&target, e))?;
                    if &buf[..part.len()] != part {
                        return Err(changed());
                    }
                }
            }
            if had_previous {
                require_real_ancestors(&backup)?;
                cleanup.check_file(&previous)?;
                // A failed rename leaves the prior file recoverable. Never
                // delete an incumbent first to make a restore succeed.
                std::fs::rename(&previous, &target).map_err(|e| io_err(&target, e))?;
                cleanup.files.remove(&previous);
            } else if current.is_some() {
                std::fs::remove_file(&target).map_err(|e| io_err(&target, e))?;
            }
            Ok(())
        };
        if let Err(problem) = restore() {
            let detail = if had_previous {
                cleanup.retain = true;
                format!(
                    "restore failed: {problem}. Recovery backup: {}",
                    previous.display()
                )
            } else {
                format!("rollback failed: {problem}")
            };
            if let NleDeliveryError::Io { message, .. } = &mut err {
                message.push_str(&format!(" ({detail})"));
            }
        }
    }
    Err(err)
}

// -------------------------------------------------------------- entry point

/// File names of the four artifacts for a delivery name, in [`ROLES`] order.
pub fn artifact_file_names(name: &str) -> [String; 4] {
    [
        format!("{name}.edl"),
        format!("{name}_mix.wav"),
        format!("{name}_poster.png"),
        format!("{name}_delivery.json"),
    ]
}

/// Runs the full NLE -> EDL -> audio mix/loudness -> WAV/poster -> manifest
/// pipeline, writes the artifacts to `out_dir/<name>/` and publishes them
/// into `db`.
///
/// Fails closed: the spec and output path are validated and every artifact
/// is computed and self-checked before anything is written. Publication is
/// staged on a copy of `db`, the files are written all-or-nothing without
/// following symlinks, and `db` is only replaced once every file is in place.
pub fn run_nle_delivery_bridge(
    spec: &NleDeliverySpec,
    out_dir: &Path,
    db: &mut AssetDb,
) -> Result<NleDeliveryReport, NleDeliveryError> {
    spec.validate()?;
    let out_dir = validate_out_dir(out_dir)?;
    let program_frames = spec.program_frames();

    let asm = assemble_timeline(spec)?;
    let (edl, edl_text) = export_edl(spec, &asm)?;
    let events = delivery_events(&asm, &edl)?;
    let mix = render_mix(spec, &asm, program_frames)?;
    let poster = render_poster(spec, &asm, program_frames)?;
    let package = DeliveryPackage {
        program_frames,
        edl,
        edl_text,
        events,
        mix,
        poster,
    };
    publish_package(spec, &asm, package, &out_dir, db)
}

/// Everything computed for one delivery, before encoding and publication.
struct DeliveryPackage {
    program_frames: u64,
    edl: EdlDocument,
    edl_text: String,
    events: Vec<DeliveryEvent>,
    mix: MixOutcome,
    /// Contact-sheet size and RGBA8 pixels.
    poster: ((u32, u32), Vec<u8>),
}

/// Encodes the poster and manifest, writes the artifacts all-or-nothing to
/// the validated `out_dir` and registers them in `db`.
fn publish_package(
    spec: &NleDeliverySpec,
    asm: &Assembled,
    package: DeliveryPackage,
    out_dir: &Path,
    db: &mut AssetDb,
) -> DeliveryResult<NleDeliveryReport> {
    let DeliveryPackage {
        program_frames,
        edl,
        edl_text,
        events,
        mix,
        poster: (poster_size, poster_rgba),
    } = package;
    let wav_frames = mix.pcm.len() as u64;
    let png = mediaio::export_rgba_png_bytes(poster_size.0, poster_size.1, &poster_rgba)
        .map_err(NleDeliveryError::Render)?;
    let duration_tc = Timecode::from_frame_index(program_frames, asm.rate)
        .map_err(|e| NleDeliveryError::Timeline(e.to_string()))?
        .to_string();

    let [edl_file, wav_file, png_file, manifest_file] = artifact_file_names(&spec.name);
    let mut entries: Vec<(&'static str, String, AssetKind, Vec<u8>)> = vec![
        (
            "edl",
            edl_file,
            AssetKind::Generic,
            edl_text.clone().into_bytes(),
        ),
        ("mix", wav_file, AssetKind::Audio, mix.wav),
        ("poster", png_file, AssetKind::Texture, png),
    ];
    let manifest = manifest_json(
        spec,
        asm.rate,
        program_frames,
        &duration_tc,
        &events,
        &mix.loudness,
        wav_frames,
        poster_size,
        &entries,
    );
    entries.push((
        "manifest",
        manifest_file,
        AssetKind::Generic,
        manifest.clone().into_bytes(),
    ));

    let job_dir = out_dir.join(&spec.name);
    let prefix = bridge_uri_prefix(&spec.name);

    // Publish into a staged copy of `db` first: any publish failure leaves
    // the caller's database untouched.
    let mut staged = db.clone();
    let mut artifacts = Vec::with_capacity(entries.len());
    for &(role, ref file, kind, ref bytes) in &entries {
        let sha256 = sha256_hex(bytes);
        let uri = format!("{prefix}/{file}");
        let metadata = BTreeMap::from([
            (
                "format".to_string(),
                file.rsplit('.').next().unwrap_or("").to_string(),
            ),
            ("bridge".to_string(), spec.name.clone()),
            ("role".to_string(), role.to_string()),
            ("sha256".to_string(), sha256.clone()),
            ("source".to_string(), "nle".to_string()),
        ]);
        let asset_id = staged.upsert(uri.clone(), kind, bytes.clone(), metadata);
        artifacts.push(DeliveryArtifact {
            role,
            file: file.clone(),
            uri,
            path: job_dir.join(file),
            asset_id,
            kind,
            sha256,
            byte_len: bytes.len(),
        });
    }
    let id = |role: &str| {
        artifacts
            .iter()
            .find(|a| a.role == role)
            .map(|a| a.asset_id)
            .ok_or_else(|| NleDeliveryError::AssetDb(format!("{role} not published")))
    };
    let edl_id = id("edl")?;
    let mix_id = id("mix")?;
    let poster_id = id("poster")?;
    let manifest_id = id("manifest")?;
    let edges = [
        (mix_id, edl_id),
        (poster_id, edl_id),
        (manifest_id, edl_id),
        (manifest_id, mix_id),
        (manifest_id, poster_id),
    ];
    for (dependent, depends_on) in edges {
        staged
            .add_dependency(dependent, depends_on)
            .map_err(|e| NleDeliveryError::AssetDb(e.to_string()))?;
    }
    for a in &artifacts {
        let ok = staged
            .get_by_uri(&a.uri)
            .is_some_and(|rec| rec.id == a.asset_id && sha256_hex(&rec.payload) == a.sha256);
        if !ok {
            return Err(NleDeliveryError::AssetDb(format!(
                "{} does not match its digest after publish",
                a.uri
            )));
        }
    }

    let files: Vec<(&str, &[u8])> = entries
        .iter()
        .map(|(_, file, _, bytes)| (file.as_str(), bytes.as_slice()))
        .collect();
    write_artifacts_atomically(out_dir, &job_dir, &spec.name, &files)?;
    *db = staged;

    Ok(NleDeliveryReport {
        name: spec.name.clone(),
        out_dir: job_dir,
        timecode_rate: asm.rate,
        program_frames,
        program_duration_tc: duration_tc,
        video_tracks: asm.video_tracks,
        audio_tracks: asm.audio_tracks,
        events,
        edl,
        edl_text,
        wav_frames,
        loudness: mix.loudness,
        poster_size,
        manifest_json: manifest,
        artifacts,
    })
}

// ---------------------------------------------------------------- live edits

/// One rendered program frame, straight 8-bit RGBA, row-major.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedFrame {
    /// Program frame index the picture was rendered for.
    pub index: u64,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<[u8; 4]>,
}

/// An existing edit to deliver with [`run_live_nle_delivery`].
///
/// The timeline must run at one tick per audio sample. Every clip needs an
/// entry in `clip_names` and every used asset one in `reels`.
#[derive(Debug, Clone)]
pub struct LiveDeliveryInput {
    /// Delivery name; used for the output directory, file names and EDL title.
    pub name: String,
    /// Size of the rendered program frames in pixels (even).
    pub width: u32,
    pub height: u32,
    /// Integrated-loudness target in LUFS.
    pub target_lufs: f64,
    /// True-peak ceiling in dBTP.
    pub max_true_peak_dbtp: f64,
    pub timeline: NleTimeline,
    /// Mixer built from `timeline`. Its master gain is replaced by the
    /// loudness normalization.
    pub mixer: AudioMixer,
    /// Unique clip name per timeline clip.
    pub clip_names: BTreeMap<ClipId, String>,
    /// CMX 3600 reel name per asset; two assets may not share a reel.
    pub reels: BTreeMap<u32, String>,
}

/// Validates `input` and returns the format-only spec, the timeline with its
/// lookup tables, and the program length in frames.
fn prepare_live(input: LiveDeliveryInput) -> DeliveryResult<(NleDeliverySpec, Assembled, u64)> {
    validate_delivery_name(&input.name)?;
    let state = input.timeline.state();
    let fps = u32::try_from(state.fps)
        .ok()
        .filter(|f| SUPPORTED_FPS.contains(f))
        .ok_or_else(|| {
            invalid(format!(
                "fps {} unsupported (expected one of {SUPPORTED_FPS:?})",
                state.fps
            ))
        })?;
    let sample_rate = input.mixer.sample_rate();
    if !SUPPORTED_SAMPLE_RATES.contains(&sample_rate) {
        return Err(invalid(format!(
            "sample rate {sample_rate} unsupported (expected one of {SUPPORTED_SAMPLE_RATES:?})"
        )));
    }
    if state.ticks_per_sec != u64::from(sample_rate) {
        return Err(invalid(format!(
            "timeline runs at {} ticks per second, expected one per sample at {sample_rate} Hz",
            state.ticks_per_sec
        )));
    }
    if !(MIN_DIMENSION..=MAX_WIDTH).contains(&input.width)
        || !(MIN_DIMENSION..=MAX_HEIGHT).contains(&input.height)
        || !input.width.is_multiple_of(2)
        || !input.height.is_multiple_of(2)
    {
        return Err(invalid(format!(
            "resolution {}x{} must be even and within {MIN_DIMENSION}..={MAX_WIDTH} x {MIN_DIMENSION}..={MAX_HEIGHT}",
            input.width, input.height
        )));
    }
    in_range(
        "target_lufs",
        input.target_lufs,
        MIN_TARGET_LUFS,
        MAX_TARGET_LUFS,
    )?;
    in_range(
        "max_true_peak_dbtp",
        input.max_true_peak_dbtp,
        MIN_TRUE_PEAK_CEILING_DBTP,
        MAX_TRUE_PEAK_CEILING_DBTP,
    )?;

    let integrity = input.timeline.check_integrity();
    if !integrity.is_clean() {
        return Err(NleDeliveryError::Timeline(format!(
            "integrity check failed: {:?}",
            integrity.issues
        )));
    }
    let rate = TimecodeRate::from_integer_fps(fps)
        .ok_or_else(|| invalid(format!("fps {fps} has no timecode rate")))?;
    let ft = state
        .frame_ticks()
        .ok_or_else(|| NleDeliveryError::Timeline("invalid frame clock".into()))?;

    let mut names = BTreeSet::new();
    let mut reel_assets: BTreeMap<&str, u32> = BTreeMap::new();
    let mut tracks: [BTreeSet<TrackId>; 2] = Default::default();
    let mut counts = [0_usize; 2];
    let mut timeline_audio = Vec::new();
    for clip in state.clips.values() {
        let name = input
            .clip_names
            .get(&clip.id)
            .ok_or_else(|| invalid(format!("clip {} has no name", clip.id)))?;
        validate_ident("clip name", name)?;
        if !names.insert(name.as_str()) {
            return Err(invalid(format!("duplicate clip name {name:?}")));
        }
        let reel = input.reels.get(&clip.asset_id).ok_or_else(|| {
            invalid(format!(
                "clip {name:?}: asset {} has no reel",
                clip.asset_id
            ))
        })?;
        validate_reel(reel)?;
        if *reel_assets.entry(reel).or_insert(clip.asset_id) != clip.asset_id {
            return Err(invalid(format!("reel {reel:?} names more than one asset")));
        }
        for (what, ticks) in [
            ("record start", clip.start_tick),
            ("duration", clip.duration_ticks),
            ("source in-point", clip.source_in_tick),
        ] {
            if !ticks.is_multiple_of(ft) {
                return Err(NleDeliveryError::Timeline(format!(
                    "clip {name:?}: {what} at tick {ticks} is not on a frame boundary"
                )));
            }
        }
        let audio = state.track_kind(clip.track_id) == Some(TrackKind::Audio);
        tracks[usize::from(audio)].insert(clip.track_id);
        counts[usize::from(audio)] += 1;
        if audio {
            timeline_audio.push((clip.start_tick, clip.source_in_tick, clip.duration_ticks));
        }
    }
    for (what, count, cap) in [
        ("video", counts[0], MAX_VIDEO_CLIPS),
        ("audio", counts[1], MAX_AUDIO_CLIPS),
    ] {
        if count == 0 || count > cap {
            return Err(invalid(format!(
                "{what} clip count {count} outside 1..={cap}"
            )));
        }
    }
    let mut mixer_audio: Vec<_> = input.mixer.timeline_spans().collect();
    timeline_audio.sort_unstable();
    mixer_audio.sort_unstable();
    if timeline_audio != mixer_audio {
        return Err(NleDeliveryError::Audio(
            "mixer clips do not match the timeline's audio clips".into(),
        ));
    }

    let program = input.timeline.total_duration_ticks() / ft;
    validate_program_length(program, fps)?;

    let spec = NleDeliverySpec {
        name: input.name,
        fps,
        width: input.width,
        height: input.height,
        sample_rate,
        target_lufs: input.target_lufs,
        max_true_peak_dbtp: input.max_true_peak_dbtp,
        video_clips: Vec::new(),
        audio_clips: Vec::new(),
    };
    let asm = Assembled {
        timeline: input.timeline,
        rate,
        clip_names: input.clip_names,
        reels: input.reels,
        video_tracks: tracks[0].len(),
        audio_tracks: tracks[1].len(),
        audio_clip_ids: Vec::new(),
    };
    Ok((spec, asm, program))
}

/// Refuses edits a CMX 3600 EDL cannot express: it has a single video channel
/// and `A1..A9`, so events sharing a channel must not overlap in record time.
fn check_edl_channels(asm: &Assembled, doc: &EdlDocument) -> DeliveryResult<()> {
    let state = asm.timeline.state();
    let mut clips: Vec<_> = state.clips.values().collect();
    clips.sort_by_key(|c| (c.start_tick, c.track_id, c.id));
    // Latest-ending clip so far per channel; clips arrive in start order.
    let mut last = Vec::new();
    for (clip, event) in clips.into_iter().zip(&doc.events) {
        match last.iter_mut().find(|(track, _)| *track == event.track) {
            None => last.push((event.track, clip)),
            Some((track, prev)) => {
                if clip.start_tick < prev.end_tick() {
                    let name = |id| asm.clip_names.get(&id).map_or("?", String::as_str);
                    return Err(NleDeliveryError::Edl(format!(
                        "clips {:?} and {:?} overlap on EDL channel {track:?}; flatten the layers before delivery",
                        name(prev.id),
                        name(clip.id)
                    )));
                }
                *prev = clip;
            }
        }
    }
    Ok(())
}

/// Delivers an existing edit: same artifacts, checks and publication rules as
/// [`run_nle_delivery_bridge`], with the poster sampled from frames returned by
/// `render_frame` and the mix taken from `input.mixer`.
///
/// `render_frame(index)` must return program frame `index` at the input size.
/// It is only called once everything else has been validated and mixed, and
/// only for frames the poster shows. Nothing is written or registered on error.
pub fn run_live_nle_delivery(
    mut input: LiveDeliveryInput,
    mut render_frame: impl FnMut(u64) -> Result<RenderedFrame, String>,
    out_dir: &Path,
    db: &mut AssetDb,
) -> Result<NleDeliveryReport, NleDeliveryError> {
    let out_dir = validate_out_dir(out_dir)?;
    // Normalization sets the master gain, so measure the mix at unity.
    input
        .mixer
        .set_master_gain_db(0.0)
        .map_err(NleDeliveryError::Audio)?;
    let mixer = input.mixer.clone();
    let (spec, asm, program_frames) = prepare_live(input)?;
    let (edl, edl_text) = export_edl(&spec, &asm)?;
    check_edl_channels(&asm, &edl)?;
    let events = delivery_events(&asm, &edl)?;
    let mix = master_mix(&spec, mixer, program_frames)?;

    let width = spec.width as usize;
    let mut current: Option<RenderedFrame> = None;
    let poster = compose_poster(&spec, &asm.timeline, program_frames, |index, x, y| {
        if current.as_ref().is_none_or(|f| f.index != index) {
            let frame = render_frame(index)
                .map_err(|e| NleDeliveryError::Render(format!("frame {index}: {e}")))?;
            if frame.index != index
                || (frame.width, frame.height) != (spec.width, spec.height)
                || frame.rgba.len() != width * spec.height as usize
            {
                return Err(NleDeliveryError::Render(format!(
                    "asked for frame {index} at {}x{}, got frame {} at {}x{} with {} pixels",
                    spec.width,
                    spec.height,
                    frame.index,
                    frame.width,
                    frame.height,
                    frame.rgba.len()
                )));
            }
            current = Some(frame);
        }
        Ok(current
            .as_ref()
            .and_then(|f| f.rgba.get(y as usize * width + x as usize))
            .map(|p| [p[0], p[1], p[2]]))
    })?;
    let package = DeliveryPackage {
        program_frames,
        edl,
        edl_text,
        events,
        mix,
        poster,
    };
    publish_package(&spec, &asm, package, &out_dir, db)
}

#[cfg(test)]
mod rollback_tests {
    use super::*;
    use std::cell::Cell;
    use std::fs;

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Change {
        Directory,
        File,
        EditedInstall,
        BeforeBackup,
        StagedWrite,
        Missing,
        ForeignCleanup,
        #[cfg(unix)]
        DenyRestore,
        #[cfg(unix)]
        DenyCleanup,
    }
    thread_local! {
        static CHANGE: Cell<Option<Change>> = const { Cell::new(None) };
    }

    pub(super) fn before_writes(stage: &Path, job: &Path, last: &str) {
        match CHANGE.get() {
            Some(Change::StagedWrite) => {
                CHANGE.take();
                fs::write(stage.join(last), "unrelated").unwrap();
            }
            Some(Change::BeforeBackup) => {
                CHANGE.take();
                let target = job.join(last);
                fs::rename(&target, job.join("held")).unwrap();
                fs::create_dir(&target).unwrap();
                fs::write(target.join("mine"), "foreign").unwrap();
            }
            _ => {}
        }
    }

    // Change real filesystem entries between the last backup and its install.
    // Every write, failure, undo and cleanup still goes through the bridge.
    pub(super) fn before_last_install(stage: &Path, target: &Path) {
        let Some(change) = CHANGE.take() else { return };
        let job = target.parent().unwrap();
        match change {
            Change::StagedWrite | Change::BeforeBackup => unreachable!(),
            Change::Directory => {
                fs::create_dir(target).unwrap();
                fs::write(target.join("mine"), "foreign").unwrap();
            }
            Change::File => fs::write(target, "foreign").unwrap(),
            Change::EditedInstall | Change::Missing => {
                if change == Change::EditedInstall {
                    fs::write(job.join("repeat_mix.wav"), "foreign").unwrap();
                }
                fs::remove_file(stage.join(target.file_name().unwrap())).unwrap();
            }
            Change::ForeignCleanup => fs::write(stage.join(".previous/other"), "personal").unwrap(),
            #[cfg(unix)]
            Change::DenyRestore | Change::DenyCleanup => {
                use std::os::unix::fs::PermissionsExt;
                let path = if change == Change::DenyRestore {
                    job
                } else {
                    stage.parent().unwrap()
                };
                fs::set_permissions(path, fs::Permissions::from_mode(0o555)).unwrap();
            }
        }
    }

    struct Scratch(PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn check(change: Change) {
        let root = Scratch(crate::scratch::create_dir(std::env::temp_dir(), "movie"));
        let mut spec = NleDeliverySpec::demo("repeat");
        spec.width = 160;
        spec.height = 96;
        spec.video_clips.truncate(1);
        spec.video_clips[0].duration_frames = 25;
        spec.audio_clips.truncate(1);
        spec.audio_clips[0].duration_frames = 25;
        spec.audio_clips[0].source_frames = 35;
        let mut db = AssetDb::new();
        let first = run_nle_delivery_bridge(&spec, &root.0, &mut db).unwrap();
        let old = db.clone();
        let job = &first.out_dir;
        fs::write(job.join("notes"), "keep").unwrap();
        #[cfg(unix)]
        let permissions = [&root.0, job].map(|p| (p, p.metadata().unwrap().permissions()));
        spec.audio_clips[0].pan = 0.5;
        CHANGE.set(Some(change));
        let result = run_nle_delivery_bridge(&spec, &root.0, &mut db);
        #[cfg(unix)]
        for (path, mode) in permissions {
            fs::set_permissions(path, mode).unwrap();
        }
        assert!(CHANGE.take().is_none(), "did not reach the last install");
        assert_eq!(fs::read(job.join("notes")).unwrap(), b"keep");

        let stage = fs::read_dir(&root.0)
            .unwrap()
            .map(Result::unwrap)
            .map(|entry| entry.path())
            .find(|path| path != job);
        let mut retained = Vec::new();
        let published = match change {
            Change::ForeignCleanup => {
                let other = stage
                    .as_ref()
                    .expect("foreign entry deleted")
                    .join(".previous/other");
                assert_eq!(fs::read(&other).unwrap(), b"personal");
                retained.push((other, b"personal".to_vec()));
                true
            }
            #[cfg(unix)]
            Change::DenyCleanup => {
                assert!(stage.is_some(), "cleanup should be denied");
                true
            }
            _ => false,
        };
        if published {
            let report = result.unwrap();
            assert_ne!(report.manifest_json, first.manifest_json);
            for art in &report.artifacts {
                assert!(
                    fs::read(&art.path).unwrap().as_slice()
                        == db.get_by_uri(&art.uri).unwrap().payload.as_slice()
                );
            }
        } else {
            let error = result.expect_err("overwrote a late occupant");
            assert!(matches!(error, NleDeliveryError::Io { .. }));
            assert!(db.records().eq(old.records()));
            let message = error.to_string();
            let last = first.artifact("manifest").unwrap();
            if change == Change::BeforeBackup {
                assert_eq!(fs::read(last.path.join("mine")).unwrap(), b"foreign");
                fs::rename(&last.path, job.join("late")).unwrap();
                fs::rename(job.join("held"), &last.path).unwrap();
            }
            if change == Change::StagedWrite {
                let other = stage
                    .as_ref()
                    .expect("lost the other writer's file")
                    .join(&last.file);
                assert_eq!(fs::read(&other).unwrap(), b"unrelated");
                assert!(message.contains(&other.display().to_string()), "{message}");
                retained.push((other, b"unrelated".to_vec()));
            }
            for art in &first.artifacts {
                let original = old.get_by_uri(&art.uri).unwrap().payload.as_slice();
                let occupied = match change {
                    Change::Directory | Change::File => art.role == "manifest",
                    Change::EditedInstall => art.role == "mix",
                    _ => false,
                };
                if occupied {
                    let other = if art.path.is_dir() {
                        art.path.join("mine")
                    } else {
                        art.path.clone()
                    };
                    assert!(
                        fs::read(&other).unwrap() == b"foreign",
                        "lost a late occupant"
                    );
                    fs::rename(&art.path, job.join("moved")).unwrap();
                }
                #[cfg(unix)]
                let denied = change == Change::DenyRestore;
                #[cfg(not(unix))]
                let denied = false;
                if denied || occupied {
                    let backup = stage
                        .as_ref()
                        .expect("lost a previous file")
                        .join(".previous")
                        .join(&art.file);
                    assert!(fs::read(&backup).unwrap() == original);
                    assert!(message.contains(&backup.display().to_string()), "{message}");
                    retained.push((backup, original.to_vec()));
                } else {
                    assert!(fs::read(&art.path).unwrap() == original, "{}", art.file);
                }
            }
            if matches!(change, Change::Missing | Change::BeforeBackup) {
                assert!(stage.is_none());
            }
        }
        let retry = run_nle_delivery_bridge(&spec, &root.0, &mut db).unwrap();
        assert_ne!(retry.manifest_json, first.manifest_json);
        for art in &retry.artifacts {
            assert!(
                fs::read(&art.path).unwrap().as_slice()
                    == db.get_by_uri(&art.uri).unwrap().payload.as_slice()
            );
        }
        for (path, bytes) in retained {
            assert!(fs::read(path).unwrap() == bytes);
        }
        assert_eq!(fs::read(job.join("notes")).unwrap(), b"keep");
    }

    #[test]
    fn late_directory_before_backup_survives() {
        check(Change::BeforeBackup);
    }
    #[test]
    fn occupied_final_staged_write_preserves_foreign_file() {
        check(Change::StagedWrite);
    }
    #[test]
    fn blocked_restore_retains_the_backup() {
        check(Change::Directory);
    }
    #[test]
    fn a_late_regular_file_is_preserved() {
        check(Change::File);
    }
    #[test]
    fn changed_install_survives_rollback() {
        check(Change::EditedInstall);
    }
    #[test]
    fn missing_last_member_restores_all_files() {
        check(Change::Missing);
    }
    #[test]
    fn cleanup_leaves_independent_files_unmodified() {
        check(Change::ForeignCleanup);
    }
    #[cfg(unix)]
    #[test]
    fn permission_denied_on_install_and_all_restores() {
        check(Change::DenyRestore);
    }
    #[cfg(unix)]
    #[test]
    fn cleanup_denied_after_publication_adopts_assets_and_reports_stage() {
        const CHILD: &str = "FORGE_TEST_MOVIE_CLEANUP";
        if std::env::var_os(CHILD).is_some() {
            check(Change::DenyCleanup);
            return;
        }
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "nle_delivery_bridge::rollback_tests::cleanup_denied_after_publication_adopts_assets_and_reports_stage", "--nocapture"])
            .env(CHILD, "1")
            .output().unwrap();
        let stderr = String::from_utf8_lossy(&child.stderr);
        assert!(child.status.success(), "{stderr}");
        assert!(
            stderr.contains("cleanup") && stderr.contains(".repeat.staging-"),
            "{stderr}"
        );
    }
}
