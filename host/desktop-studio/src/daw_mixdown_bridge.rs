//! DAW + Audio-DSP <-> NLE / MediaIO / AssetDb Multi-Stem Mixdown Bridge (`IW8-H`).
//!
//! Turns a [`DawMixdownSpec`] into a deterministic, loudness-verified multi-stem
//! mixdown delivery package:
//!
//! 1. **Fail-closed validation**: validates sample rate, frame rate, program length,
//!    BPM, aux delay bus settings, loudness / true-peak targets, limiter settings,
//!    per-stem sources (synthetic tone, MIDI pattern or PCM audio), EQ bands, compressor
//!    parameters, path-safe names, finite floats, and output directory safety.
//! 2. **DAW synthesis & per-stem DSP**: synthesizes each stem inside a
//!    [`daw::DawSession`] (with automation gain, equal-power pan, optional MIDI
//!    rendering, and optional aux delay send bus), applies clip fades via
//!    [`daw::clip_fades::apply_fades`], and processes each stem through an
//!    `audio_dsp` chain ([`audio_dsp::filters::EqChain`] + optional
//!    [`audio_dsp::dynamics::Compressor`]). Each processed stem is measured via
//!    [`daw::measure_stereo`] and bounced to a PCM16 stereo WAV via `mediaio`.
//! 3. **NLE timeline alignment & summing**: places every stem onto a dedicated
//!    audio track (`A1..Ak`) in an [`nle::NleTimeline`] at its frame-aligned
//!    start/duration, runs [`nle::NleTimeline::check_integrity`], and sums the
//!    aligned stems through [`nle::AudioMixer::from_timeline`].
//! 4. **Loudness normalization & master limiting**: measures pre-normalization
//!    loudness/true-peak with both [`nle::loudness_meter::LoudnessMeter`] and
//!    [`daw::measure_stereo`], normalizes toward `target_lufs` under the
//!    `max_true_peak_dbtp` ceiling, optionally processes through a latency-
//!    compensated [`audio_dsp::dynamics::Limiter`], trims any 4x-oversampled
//!    true-peak overshoot, bounces the master PCM16 stereo WAV via
//!    [`mediaio::encode_pcm16_stereo_wav_bytes`], round-trip verifies it with
//!    [`mediaio::wav::decode_wav`], and cross-checks shipped loudness with both
//!    `nle` and `daw` meters.
//! 5. **Report, SHA-256 manifest, atomic I/O & AssetDb publish**: emits a
//!    deterministic stem/loudness delivery report JSON and a SHA-256 manifest JSON,
//!    stages all assets and dependency edges on a clone of [`AssetDb`], writes all
//!    files atomically to `<out_dir>/<name>/` without following symlinks, and
//!    commits `db` only after every file is durably on disk.

use std::collections::{BTreeMap, BTreeSet};
use std::f64::consts::TAU;
use std::fmt;
use std::fmt::Write as _;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use crate::bridge_support::json_quoted;

use asset_db::{AssetDb, AssetId, AssetKind, sha256_hex};
use audio_dsp::block::Block;
use audio_dsp::dynamics::{Compressor, Detector, DynamicsParams, Limiter};
use audio_dsp::filters::{EqChain, FilterEffect, RbjKind};
use audio_dsp::processor::Processor;
use daw::clip_fades::{Fade as DawFade, FadeCurve as DawFadeCurve, apply_fades};
use daw::{
    AutomationLane, BusSend, DawSession, MidiClip, MidiNote, measure_pcm16, measure_stereo,
};
use mediaio::audio::AudioSampleFormat;
use mediaio::limits::DecodeLimits;
use mediaio::wav::decode_wav;
use nle::loudness_meter::{ChannelRole, LoudnessMeter};
use nle::{
    AudioMixer, ClipId, Fade as NleFade, NleTimeline, StereoF32, Timecode, TimecodeRate, TrackId,
    TrackKind, pcm16_to_f32,
};

/// Delivery report JSON schema identifier.
pub const REPORT_SCHEMA: &str = "forge.daw.mixdown_report.v1";
/// SHA-256 manifest JSON schema identifier.
pub const MANIFEST_SCHEMA: &str = "forge.daw.mixdown_manifest.v1";
/// AssetDb URI prefix for all artifacts published by this bridge.
pub const URI_PREFIX: &str = "audio://daw_mixdown";

/// Supported audio sample rates in Hz (every supported fps divides both evenly).
pub const SUPPORTED_SAMPLE_RATES: [u32; 2] = [48_000, 96_000];
/// Supported integer SMPTE frame rates for NLE timeline alignment.
pub const SUPPORTED_FPS: [u32; 5] = [24, 25, 30, 50, 60];
/// Maximum number of stems in one mixdown spec.
pub const MAX_STEMS: usize = 16;
/// Maximum number of EQ bands per stem.
pub const MAX_EQ_BANDS_PER_STEM: usize = 8;
/// Maximum number of MIDI notes per stem.
pub const MAX_MIDI_NOTES_PER_STEM: usize = 256;
/// Minimum program duration in seconds (enough for BS.1770 400 ms gating blocks).
pub const MIN_PROGRAM_SECS: u64 = 1;
/// Maximum program duration in seconds.
pub const MAX_PROGRAM_SECS: u64 = 60;
/// Cap on the summed stem lengths in sample frames (memory bound).
pub const MAX_TOTAL_STEM_FRAMES: u64 = 24_000_000;
/// Minimum accepted BPM.
pub const MIN_BPM: f64 = 30.0;
/// Maximum accepted BPM.
pub const MAX_BPM: f64 = 300.0;
/// Maximum aux delay time in milliseconds.
pub const MAX_AUX_DELAY_MS: f64 = 500.0;
/// Maximum aux delay feedback ratio.
pub const MAX_AUX_FEEDBACK: f64 = 0.75;
/// Quietest accepted integrated-loudness target in LUFS.
pub const MIN_TARGET_LUFS: f64 = -36.0;
/// Loudest accepted integrated-loudness target in LUFS.
pub const MAX_TARGET_LUFS: f64 = -8.0;
/// Lowest accepted true-peak ceiling in dBTP.
pub const MIN_TRUE_PEAK_CEILING_DBTP: f64 = -12.0;
/// Highest accepted true-peak ceiling in dBTP.
pub const MAX_TRUE_PEAK_CEILING_DBTP: f64 = -0.1;
/// Accepted per-stem gain range in dB.
pub const MIN_STEM_GAIN_DB: f64 = -48.0;
/// Accepted per-stem gain range in dB.
pub const MAX_STEM_GAIN_DB: f64 = 12.0;
/// Lowest accepted tone/filter frequency in Hz.
pub const MIN_TONE_HZ: f64 = 20.0;
/// Highest accepted tone/filter frequency in Hz (also capped at 45% of sample rate).
pub const MAX_TONE_HZ: f64 = 20_000.0;
/// Minimum EQ Q factor.
pub const MIN_EQ_Q: f64 = 0.1;
/// Maximum EQ Q factor.
pub const MAX_EQ_Q: f64 = 20.0;
/// Maximum EQ band boost/cut in dB.
pub const MAX_EQ_GAIN_DB: f64 = 24.0;
/// Maximum master limiter lookahead in sample frames.
pub const MAX_MASTER_LOOKAHEAD: usize = 256;
/// Maximum byte length of mixdown and stem identifiers.
pub const MAX_NAME_LEN: usize = 48;
/// Allowed deviation of the shipped master from `target_lufs` when not peak-limited.
pub const LUFS_TOLERANCE_LU: f64 = 0.2;
/// Allowed true-peak overshoot from PCM16 quantization in dB.
pub const TRUE_PEAK_TOLERANCE_DB: f64 = 0.15;
/// Allowed disagreement between the `nle` and `daw` loudness meters.
pub const CROSS_METER_TOLERANCE: f64 = 0.5;
/// Headroom kept below `max_true_peak_dbtp` when limiting or trimming peaks.
pub const TRUE_PEAK_MARGIN_DB: f64 = 0.1;

const MAX_MASTER_GAIN_DB: f64 = 48.0;
const MIN_MASTER_GAIN_DB: f64 = -60.0;
const DAW_SESSION_HEADROOM: f64 = 4.0;
const DSP_BLOCK_FRAMES: usize = 1024;
/// Rounding slack for a PCM stem at exactly full scale.
const PCM_PEAK_TOLERANCE: f64 = 1e-6;
const STEM_ASSET_BASE: u32 = 2_000;

const WINDOWS_RESERVED: [&str; 22] = [
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

// ------------------------------------------------------------------ errors

/// Failure of a [`run_daw_mixdown_bridge`] run. Nothing is committed on error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DawMixdownError {
    /// The specification or output directory path failed validation.
    InvalidSpec(String),
    /// DAW session setup or stem synthesis failed.
    DawSession(String),
    /// `audio_dsp` EQ, compressor, or limiter processing failed.
    Dsp(String),
    /// `nle` timeline assembly, integrity check, or audio mixing failed.
    Timeline(String),
    /// Loudness measurement, normalization, or compliance verification failed.
    Loudness(String),
    /// `mediaio` WAV encoding or round-trip decoding failed.
    MediaIo(String),
    /// Filesystem failure (including refused symlinks or atomic rename errors).
    Io { path: String, message: String },
    /// `AssetDb` registration, dependency edge, or digest verification failed.
    AssetDb(String),
}

impl fmt::Display for DawMixdownError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSpec(m) => write!(f, "invalid DAW mixdown spec: {m}"),
            Self::DawSession(m) => write!(f, "DAW session failure: {m}"),
            Self::Dsp(m) => write!(f, "audio DSP failure: {m}"),
            Self::Timeline(m) => write!(f, "NLE timeline alignment failure: {m}"),
            Self::Loudness(m) => write!(f, "loudness compliance failure: {m}"),
            Self::MediaIo(m) => write!(f, "MediaIO WAV failure: {m}"),
            Self::Io { path, message } => write!(f, "I/O error at {path}: {message}"),
            Self::AssetDb(m) => write!(f, "AssetDb publish failure: {m}"),
        }
    }
}

impl std::error::Error for DawMixdownError {}

type BridgeResult<T> = Result<T, DawMixdownError>;

fn invalid(msg: impl Into<String>) -> DawMixdownError {
    DawMixdownError::InvalidSpec(msg.into())
}

// -------------------------------------------------------------------- spec

/// One MIDI note inside a [`StemSource::MidiPattern`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MidiNoteSpec {
    /// MIDI note pitch (`0..=127`).
    pub pitch: u8,
    /// MIDI velocity (`1..=127`).
    pub velocity: u8,
    /// Start offset in MIDI ticks from the start of the stem.
    pub start_tick: u64,
    /// Note duration in MIDI ticks (`>= 1`).
    pub duration_ticks: u64,
}

/// Decoded stereo PCM audio behind a [`StemSource::Pcm`] stem.
#[derive(Clone, PartialEq)]
pub struct PcmAudio {
    /// Sample rate of `frames` in Hz; must equal the mixdown's `sample_rate`.
    pub sample_rate: u32,
    /// Stereo frames with full scale at `1.0`, starting at the stem's first frame.
    pub frames: Arc<[StereoF32]>,
}

impl PcmAudio {
    /// Wraps decoded PCM16 stereo frames (`-32768` maps to `-1.0`).
    pub fn from_pcm16(sample_rate: u32, frames: &[[i16; 2]]) -> Self {
        Self {
            sample_rate,
            frames: pcm16_to_f32(frames).into(),
        }
    }
}

impl fmt::Debug for PcmAudio {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PcmAudio")
            .field("sample_rate", &self.sample_rate)
            .field("frames", &self.frames.len())
            .finish()
    }
}

/// Deterministic audio source for a stem.
#[derive(Debug, Clone, PartialEq)]
pub enum StemSource {
    /// Pure fundamental + optional 2nd-harmonic sine synthesizer.
    Tone {
        /// Fundamental frequency in Hz.
        freq_hz: f64,
        /// Relative amplitude of the 2nd harmonic in `[0.0, 1.0]`.
        harmonic_mix: f64,
        /// Peak amplitude in `(0.0, 1.0]`.
        amplitude: f64,
    },
    /// Polyphonic MIDI pattern rendered by [`daw::MidiClip`] inside [`daw::DawSession`].
    MidiPattern {
        /// MIDI ticks per quarter-note beat (`24..=9600`).
        ticks_per_beat: u32,
        /// Notes in the pattern (`1..=MAX_MIDI_NOTES_PER_STEM`).
        notes: Vec<MidiNoteSpec>,
    },
    /// Real PCM audio. Audio shorter than the stem is followed by silence;
    /// longer audio is refused, as is a level above full scale after gain,
    /// pan and aux send.
    Pcm(PcmAudio),
}

/// Filter shape for a stem EQ band (mapped to [`audio_dsp::filters::RbjKind`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum EqBandKind {
    LowPass,
    HighPass,
    Notch,
    Peaking { gain_db: f64 },
    LowShelf { gain_db: f64 },
    HighShelf { gain_db: f64 },
}

impl EqBandKind {
    fn to_rbj(self) -> RbjKind {
        match self {
            Self::LowPass => RbjKind::LowPass,
            Self::HighPass => RbjKind::HighPass,
            Self::Notch => RbjKind::Notch,
            Self::Peaking { gain_db } => RbjKind::Peaking { gain_db },
            Self::LowShelf { gain_db } => RbjKind::LowShelf { gain_db },
            Self::HighShelf { gain_db } => RbjKind::HighShelf { gain_db },
        }
    }

    fn gain_db(self) -> Option<f64> {
        match self {
            Self::Peaking { gain_db }
            | Self::LowShelf { gain_db }
            | Self::HighShelf { gain_db } => Some(gain_db),
            Self::LowPass | Self::HighPass | Self::Notch => None,
        }
    }
}

/// One parametric EQ band processed by [`audio_dsp::filters::EqChain`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EqBandSpec {
    pub kind: EqBandKind,
    pub freq_hz: f64,
    pub q: f64,
}

/// Per-stem dynamics compressor processed by [`audio_dsp::dynamics::Compressor`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompressorSpec {
    pub threshold_db: f64,
    pub ratio: f64,
    pub knee_db: f64,
    pub attack_ms: f64,
    pub release_ms: f64,
    pub makeup_db: f64,
}

/// Lookahead brick-wall master limiter processed by [`audio_dsp::dynamics::Limiter`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MasterLimiterSpec {
    pub ceiling_db: f64,
    pub release_ms: f64,
    pub lookahead_samples: usize,
}

/// Specification for one audio stem in the mixdown.
#[derive(Debug, Clone, PartialEq)]
pub struct StemSpec {
    /// Unique path-safe stem identifier.
    pub name: String,
    /// Deterministic signal generator for this stem.
    pub source: StemSource,
    /// Timeline start offset in video frames.
    pub start_frame: u64,
    /// Stem duration in video frames (`>= 1`).
    pub duration_frames: u64,
    /// Equal-power pan in `[-1.0, 1.0]`.
    pub pan: f64,
    /// DAW track gain in dB (`MIN_STEM_GAIN_DB..=MAX_STEM_GAIN_DB`).
    pub gain_db: f64,
    /// Equal-power fade-in duration in video frames.
    pub fade_in_frames: u64,
    /// Equal-power fade-out duration in video frames.
    pub fade_out_frames: u64,
    /// Optional `audio_dsp` EQ chain bands.
    pub eq_bands: Vec<EqBandSpec>,
    /// Optional `audio_dsp` feed-forward compressor.
    pub compressor: Option<CompressorSpec>,
    /// Post-fader send level to the DAW aux delay bus (`0.0..=1.0`).
    pub aux_send_gain: f64,
    /// When `true`, this stem produces silence and is muted in the master mix.
    pub mute: bool,
}

/// Complete input specification for [`run_daw_mixdown_bridge`].
#[derive(Debug, Clone, PartialEq)]
pub struct DawMixdownSpec {
    /// Path-safe delivery/mixdown name; artifacts land in `<out_dir>/<name>/`.
    pub name: String,
    /// Audio sample rate in Hz (see [`SUPPORTED_SAMPLE_RATES`]).
    pub sample_rate: u32,
    /// NLE timeline integer frame rate (see [`SUPPORTED_FPS`]).
    pub fps: u32,
    /// Total program length on the NLE timeline in video frames.
    pub program_frames: u64,
    /// Session tempo in beats per minute (used for MIDI synthesis).
    pub bpm: f64,
    /// DAW aux bus delay time in ms (`0.0` disables aux delay).
    pub aux_delay_ms: f64,
    /// DAW aux bus delay feedback (`0.0..=0.75`).
    pub aux_feedback: f64,
    /// Target integrated loudness of the master mixdown in LUFS.
    pub target_lufs: f64,
    /// Maximum allowed true peak of the master mixdown in dBTP.
    pub max_true_peak_dbtp: f64,
    /// Optional latency-compensated master lookahead limiter.
    pub master_limiter: Option<MasterLimiterSpec>,
    /// Ordered list of stems (`1..=MAX_STEMS`).
    pub stems: Vec<StemSpec>,
}

impl DawMixdownSpec {
    /// A deterministic 4-second, 48 kHz / 25 fps, 3-stem mixdown spec:
    /// - `bass`: filtered & compressed tone stem spanning `0..100` frames
    /// - `lead`: MIDI arpeggio stem with EQ, compression, and aux delay send
    /// - `pad`: offset stereo tone stem spanning `10..90` frames with low-pass EQ
    ///
    /// Normalized to `-16.0 LUFS` under a `-1.0 dBTP` true-peak ceiling.
    pub fn demo(name: &str) -> Self {
        let notes = vec![
            MidiNoteSpec { pitch: 60, velocity: 105, start_tick: 0, duration_ticks: 420 },
            MidiNoteSpec { pitch: 64, velocity: 100, start_tick: 480, duration_ticks: 420 },
            MidiNoteSpec { pitch: 67, velocity: 110, start_tick: 960, duration_ticks: 420 },
            MidiNoteSpec { pitch: 72, velocity: 105, start_tick: 1440, duration_ticks: 420 },
            MidiNoteSpec { pitch: 69, velocity: 100, start_tick: 1920, duration_ticks: 420 },
            MidiNoteSpec { pitch: 67, velocity: 98, start_tick: 2400, duration_ticks: 420 },
            MidiNoteSpec { pitch: 64, velocity: 102, start_tick: 2880, duration_ticks: 420 },
            MidiNoteSpec { pitch: 60, velocity: 108, start_tick: 3360, duration_ticks: 440 },
        ];
        Self {
            name: name.to_string(),
            sample_rate: 48_000,
            fps: 25,
            program_frames: 100, // 4.0 seconds @ 25 fps
            bpm: 120.0,
            aux_delay_ms: 125.0,
            aux_feedback: 0.25,
            target_lufs: -16.0,
            max_true_peak_dbtp: -1.0,
            master_limiter: Some(MasterLimiterSpec {
                ceiling_db: -1.0,
                release_ms: 50.0,
                lookahead_samples: 64,
            }),
            stems: vec![
                StemSpec {
                    name: "bass".to_string(),
                    source: StemSource::Tone {
                        freq_hz: 110.0,
                        harmonic_mix: 0.25,
                        amplitude: 0.35,
                    },
                    start_frame: 0,
                    duration_frames: 100,
                    pan: 0.0,
                    gain_db: 0.0,
                    fade_in_frames: 3,
                    fade_out_frames: 4,
                    eq_bands: vec![
                        EqBandSpec {
                            kind: EqBandKind::HighPass,
                            freq_hz: 30.0,
                            q: 0.707,
                        },
                        EqBandSpec {
                            kind: EqBandKind::LowShelf { gain_db: 2.0 },
                            freq_hz: 120.0,
                            q: 0.707,
                        },
                    ],
                    compressor: Some(CompressorSpec {
                        threshold_db: -18.0,
                        ratio: 3.0,
                        knee_db: 4.0,
                        attack_ms: 8.0,
                        release_ms: 80.0,
                        makeup_db: 1.0,
                    }),
                    aux_send_gain: 0.0,
                    mute: false,
                },
                StemSpec {
                    name: "lead".to_string(),
                    source: StemSource::MidiPattern {
                        ticks_per_beat: 480,
                        notes,
                    },
                    start_frame: 0,
                    duration_frames: 100,
                    pan: -0.25,
                    gain_db: 0.5,
                    fade_in_frames: 2,
                    fade_out_frames: 3,
                    eq_bands: vec![
                        EqBandSpec {
                            kind: EqBandKind::Peaking { gain_db: 1.5 },
                            freq_hz: 1_000.0,
                            q: 1.2,
                        },
                        EqBandSpec {
                            kind: EqBandKind::HighShelf { gain_db: 1.0 },
                            freq_hz: 6_000.0,
                            q: 0.707,
                        },
                    ],
                    compressor: Some(CompressorSpec {
                        threshold_db: -16.0,
                        ratio: 2.5,
                        knee_db: 6.0,
                        attack_ms: 5.0,
                        release_ms: 60.0,
                        makeup_db: 0.5,
                    }),
                    aux_send_gain: 0.15,
                    mute: false,
                },
                StemSpec {
                    name: "pad".to_string(),
                    source: StemSource::Tone {
                        freq_hz: 330.0,
                        harmonic_mix: 0.30,
                        amplitude: 0.22,
                    },
                    start_frame: 10,
                    duration_frames: 80,
                    pan: 0.35,
                    gain_db: -1.5,
                    fade_in_frames: 5,
                    fade_out_frames: 5,
                    eq_bands: vec![EqBandSpec {
                        kind: EqBandKind::LowPass,
                        freq_hz: 4_000.0,
                        q: 0.707,
                    }],
                    compressor: None,
                    aux_send_gain: 0.10,
                    mute: false,
                },
            ],
        }
    }

    /// Number of audio sample frames per NLE video frame, if `sample_rate` is divisible by `fps`.
    pub fn samples_per_frame(&self) -> Option<u64> {
        if self.fps == 0 || !self.sample_rate.is_multiple_of(self.fps) {
            return None;
        }
        Some(u64::from(self.sample_rate / self.fps))
    }

    /// Check program settings before live audio for the stems is available.
    /// Returns the number of samples per frame. Call [`Self::validate`] on
    /// the completed spec to also check the stems and their aggregate length.
    pub fn validate_program_settings(&self) -> BridgeResult<u64> {
        validate_safe_name("mixdown name", &self.name)?;
        if !SUPPORTED_SAMPLE_RATES.contains(&self.sample_rate) {
            return Err(invalid(format!(
                "sample_rate {} unsupported (expected one of {SUPPORTED_SAMPLE_RATES:?})",
                self.sample_rate
            )));
        }
        if !SUPPORTED_FPS.contains(&self.fps) {
            return Err(invalid(format!(
                "fps {} unsupported (expected one of {SUPPORTED_FPS:?})",
                self.fps
            )));
        }
        let spf = self.samples_per_frame().ok_or_else(|| {
            invalid(format!(
                "sample_rate {} is not divisible by fps {}",
                self.sample_rate, self.fps
            ))
        })?;
        let fps_u64 = u64::from(self.fps);
        let min_frames = MIN_PROGRAM_SECS * fps_u64;
        let max_frames = MAX_PROGRAM_SECS * fps_u64;
        if !(min_frames..=max_frames).contains(&self.program_frames) {
            return Err(invalid(format!(
                "program_frames {} outside {min_frames}..={max_frames} ({MIN_PROGRAM_SECS}..={MAX_PROGRAM_SECS}s @ {} fps)",
                self.program_frames, self.fps
            )));
        }
        in_range("bpm", self.bpm, MIN_BPM, MAX_BPM)?;
        in_range("aux_delay_ms", self.aux_delay_ms, 0.0, MAX_AUX_DELAY_MS)?;
        in_range("aux_feedback", self.aux_feedback, 0.0, MAX_AUX_FEEDBACK)?;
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

        if let Some(lim) = self.master_limiter {
            in_range(
                "master_limiter.ceiling_db",
                lim.ceiling_db,
                MIN_TRUE_PEAK_CEILING_DBTP,
                MAX_TRUE_PEAK_CEILING_DBTP,
            )?;
            in_range("master_limiter.release_ms", lim.release_ms, 1.0, 2_000.0)?;
            if lim.lookahead_samples > MAX_MASTER_LOOKAHEAD {
                return Err(invalid(format!(
                    "master_limiter.lookahead_samples {} exceeds {MAX_MASTER_LOOKAHEAD}",
                    lim.lookahead_samples
                )));
            }
        }

        Ok(spf)
    }

    /// Fail-closed validation of every spec field before any synthesis or I/O runs.
    pub fn validate(&self) -> BridgeResult<()> {
        let spf = self.validate_program_settings()?;
        if self.stems.is_empty() || self.stems.len() > MAX_STEMS {
            return Err(invalid(format!(
                "stem count {} outside 1..={MAX_STEMS}",
                self.stems.len()
            )));
        }

        let nyquist_cap = (f64::from(self.sample_rate) * 0.45).min(MAX_TONE_HZ);
        let mut seen_names = BTreeSet::new();
        let mut total_stem_samples: u64 = 0;
        for stem in &self.stems {
            validate_safe_name("stem name", &stem.name)?;
            if !seen_names.insert(stem.name.as_str()) {
                return Err(invalid(format!("duplicate stem name {:?}", stem.name)));
            }
            let what = format!("stem {:?}", stem.name);
            if stem.duration_frames == 0 {
                return Err(invalid(format!("{what}: duration_frames must be >= 1")));
            }
            let end_frame = stem
                .start_frame
                .checked_add(stem.duration_frames)
                .ok_or_else(|| invalid(format!("{what}: frame range overflows")))?;
            if end_frame > self.program_frames {
                return Err(invalid(format!(
                    "{what}: ends at frame {end_frame}, past program_frames {}",
                    self.program_frames
                )));
            }
            in_range(&format!("{what} pan"), stem.pan, -1.0, 1.0)?;
            in_range(
                &format!("{what} gain_db"),
                stem.gain_db,
                MIN_STEM_GAIN_DB,
                MAX_STEM_GAIN_DB,
            )?;
            in_range(
                &format!("{what} aux_send_gain"),
                stem.aux_send_gain,
                0.0,
                1.0,
            )?;
            if stem
                .fade_in_frames
                .checked_add(stem.fade_out_frames)
                .is_none_or(|f| f > stem.duration_frames)
            {
                return Err(invalid(format!(
                    "{what}: fade_in_frames + fade_out_frames exceeds duration_frames"
                )));
            }

            match &stem.source {
                StemSource::Tone {
                    freq_hz,
                    harmonic_mix,
                    amplitude,
                } => {
                    in_range(
                        &format!("{what} freq_hz"),
                        *freq_hz,
                        MIN_TONE_HZ,
                        nyquist_cap,
                    )?;
                    in_range(&format!("{what} harmonic_mix"), *harmonic_mix, 0.0, 1.0)?;
                    finite(&format!("{what} amplitude"), *amplitude)?;
                    if *amplitude <= 0.0 || *amplitude > 1.0 {
                        return Err(invalid(format!(
                            "{what}: amplitude {amplitude} must be in (0, 1]"
                        )));
                    }
                }
                StemSource::MidiPattern {
                    ticks_per_beat,
                    notes,
                } => {
                    if !(24..=9_600).contains(ticks_per_beat) {
                        return Err(invalid(format!(
                            "{what}: ticks_per_beat {ticks_per_beat} outside 24..=9600"
                        )));
                    }
                    if notes.is_empty() || notes.len() > MAX_MIDI_NOTES_PER_STEM {
                        return Err(invalid(format!(
                            "{what}: MIDI note count {} outside 1..={MAX_MIDI_NOTES_PER_STEM}",
                            notes.len()
                        )));
                    }
                    for (idx, note) in notes.iter().enumerate() {
                        if note.pitch > 127 || note.velocity == 0 || note.velocity > 127 {
                            return Err(invalid(format!(
                                "{what}: MIDI note #{idx} has invalid pitch {} or velocity {}",
                                note.pitch, note.velocity
                            )));
                        }
                        if note.duration_ticks == 0
                            || note.start_tick.checked_add(note.duration_ticks).is_none()
                        {
                            return Err(invalid(format!(
                                "{what}: MIDI note #{idx} has invalid duration {}",
                                note.duration_ticks
                            )));
                        }
                    }
                }
                StemSource::Pcm(pcm) => {
                    validate_pcm(&what, pcm, self.sample_rate, stem.duration_frames, spf)?;
                }
            }

            if stem.eq_bands.len() > MAX_EQ_BANDS_PER_STEM {
                return Err(invalid(format!(
                    "{what}: eq_bands count {} exceeds {MAX_EQ_BANDS_PER_STEM}",
                    stem.eq_bands.len()
                )));
            }
            for (b, band) in stem.eq_bands.iter().enumerate() {
                in_range(
                    &format!("{what} eq[{b}].freq_hz"),
                    band.freq_hz,
                    MIN_TONE_HZ,
                    nyquist_cap,
                )?;
                in_range(&format!("{what} eq[{b}].q"), band.q, MIN_EQ_Q, MAX_EQ_Q)?;
                if let Some(g) = band.kind.gain_db() {
                    in_range(
                        &format!("{what} eq[{b}].gain_db"),
                        g,
                        -MAX_EQ_GAIN_DB,
                        MAX_EQ_GAIN_DB,
                    )?;
                }
            }

            if let Some(c) = stem.compressor {
                in_range(
                    &format!("{what} compressor.threshold_db"),
                    c.threshold_db,
                    -60.0,
                    0.0,
                )?;
                in_range(&format!("{what} compressor.ratio"), c.ratio, 1.0, 20.0)?;
                in_range(&format!("{what} compressor.knee_db"), c.knee_db, 0.0, 24.0)?;
                in_range(
                    &format!("{what} compressor.attack_ms"),
                    c.attack_ms,
                    0.0,
                    500.0,
                )?;
                in_range(
                    &format!("{what} compressor.release_ms"),
                    c.release_ms,
                    1.0,
                    2_000.0,
                )?;
                in_range(
                    &format!("{what} compressor.makeup_db"),
                    c.makeup_db,
                    -24.0,
                    24.0,
                )?;
            }

            let stem_samples = stem
                .duration_frames
                .checked_mul(spf)
                .ok_or_else(|| invalid(format!("{what}: sample count overflows")))?;
            total_stem_samples = total_stem_samples.saturating_add(stem_samples);
        }

        if total_stem_samples > MAX_TOTAL_STEM_FRAMES {
            return Err(invalid(format!(
                "total stem sample frames {total_stem_samples} exceeds cap {MAX_TOTAL_STEM_FRAMES}"
            )));
        }
        Ok(())
    }
}

// --------------------------------------------------------------- validation

/// AssetDb URI prefix for a mixdown name.
pub fn bridge_uri_prefix(name: &str) -> String {
    format!("{URI_PREFIX}/{name}")
}

/// Validates a path-safe, cross-platform identifier (ASCII `[A-Za-z0-9_-]`,
/// no leading `-`, no separators or `..`, not a Windows reserved device name).
pub fn validate_safe_name(what: &str, name: &str) -> BridgeResult<()> {
    if name.is_empty() || name.len() > MAX_NAME_LEN {
        return Err(invalid(format!("{what} must be 1..={MAX_NAME_LEN} bytes")));
    }
    if name.contains("..") || name.contains('/') || name.contains('\\') {
        return Err(invalid(format!("{what} {name:?} must not contain a path")));
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return Err(invalid(format!(
            "{what} {name:?} may only use ASCII letters, digits, '_' and '-'"
        )));
    }
    if name.starts_with('-') {
        return Err(invalid(format!("{what} {name:?} must not start with '-'")));
    }
    let lower = name.to_ascii_lowercase();
    if WINDOWS_RESERVED.contains(&lower.as_str()) {
        return Err(invalid(format!(
            "{what} {name:?} is a reserved device name"
        )));
    }
    Ok(())
}

fn finite(what: &str, v: f64) -> BridgeResult<f64> {
    if v.is_finite() {
        Ok(v)
    } else {
        Err(invalid(format!("{what} must be finite (got {v})")))
    }
}

fn in_range(what: &str, v: f64, lo: f64, hi: f64) -> BridgeResult<()> {
    finite(what, v)?;
    if !(lo..=hi).contains(&v) {
        return Err(invalid(format!("{what} {v} outside {lo}..={hi}")));
    }
    Ok(())
}

fn validate_pcm(
    what: &str,
    pcm: &PcmAudio,
    sample_rate: u32,
    duration_frames: u64,
    spf: u64,
) -> BridgeResult<()> {
    if pcm.sample_rate != sample_rate {
        return Err(invalid(format!(
            "{what}: PCM sample rate {} does not match the mixdown's {sample_rate}",
            pcm.sample_rate
        )));
    }
    if pcm.frames.is_empty() {
        return Err(invalid(format!("{what}: PCM audio is empty")));
    }
    if pcm.frames.len() as u64 > duration_frames.saturating_mul(spf) {
        return Err(invalid(format!(
            "{what}: {} PCM frames do not fit in {duration_frames} video frames of {spf} samples",
            pcm.frames.len()
        )));
    }
    if let Some(at) = pcm
        .frames
        .iter()
        .position(|f| f.iter().any(|s| !s.is_finite()))
    {
        return Err(invalid(format!(
            "{what}: PCM frame {at} holds a non-finite sample"
        )));
    }
    Ok(())
}

/// Rejects output directories containing non-UTF-8 bytes, control characters,
/// or `..` components, and normalizes trailing slashes / `.` segments so
/// symlink checks inspect the directory itself.
pub fn validate_out_dir(out_dir: &Path) -> BridgeResult<PathBuf> {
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

// ------------------------------------------------------------------ report

/// Per-stem processing, timeline alignment, and loudness summary.
#[derive(Debug, Clone, PartialEq)]
pub struct StemMixdownSummary {
    pub name: String,
    pub track: String,
    pub clip_id: ClipId,
    pub start_frame: u64,
    pub duration_frames: u64,
    pub start_tc: String,
    pub end_tc: String,
    pub sample_frames: u64,
    pub mute: bool,
    pub pan: f64,
    pub gain_db: f64,
    pub eq_band_count: usize,
    pub compressed: bool,
    pub aux_send_gain: f64,
    /// Integrated loudness of the rendered stem WAV (`None` if silent/muted).
    pub integrated_lufs: Option<f64>,
    /// True peak of the rendered stem WAV (`None` if silent/muted).
    pub true_peak_dbtp: Option<f64>,
    /// Sample peak of the rendered stem WAV (`None` if silent/muted).
    pub sample_peak_dbfs: Option<f64>,
    pub wav_file: String,
    pub wav_sha256: String,
    pub wav_bytes: usize,
}

/// Master loudness and dynamics measurements before and after normalization/limiting.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MasterLoudnessSummary {
    /// Integrated loudness of the summed stems before master gain/limiting (`nle` meter).
    pub source_integrated_lufs: f64,
    /// True peak of the summed stems before master gain/limiting (`nle` meter).
    pub source_true_peak_dbtp: f64,
    /// Master normalization gain applied prior to limiting/trim in dB.
    pub applied_gain_db: f64,
    /// Peak gain reduction applied by the master lookahead limiter in dB (`0.0` if disabled).
    pub limiter_max_gr_db: f64,
    /// `true` when the true-peak ceiling or master limiter constrained loudness below target.
    pub peak_limited: bool,
    /// Integrated loudness of the shipped PCM16 master WAV (`nle` meter).
    pub integrated_lufs: f64,
    /// True peak of the shipped PCM16 master WAV (`nle` meter).
    pub true_peak_dbtp: f64,
    /// Sample peak of the shipped PCM16 master WAV (`nle` meter).
    pub sample_peak_dbfs: f64,
    /// RMS level of the shipped PCM16 master WAV (`daw` meter).
    pub rms_dbfs: f64,
    /// Crest factor (`sample_peak_dbfs - rms_dbfs`) of the shipped master WAV.
    pub crest_factor_db: f64,
    /// Loudness range of the shipped master WAV in LU, when enough short-term blocks exist.
    pub loudness_range_lu: Option<f64>,
    /// Integrated loudness of the shipped PCM16 master WAV (`daw::measure_pcm16`).
    pub daw_integrated_lufs: f64,
    /// True peak of the shipped PCM16 master WAV (`daw::measure_pcm16`).
    pub daw_true_peak_dbtp: f64,
    /// Number of clipped samples (`|x| >= 1.0`) in the shipped master WAV.
    pub clipped_samples: u64,
}

/// One written and registered artifact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MixdownArtifact {
    pub role: String,
    pub file: String,
    pub uri: String,
    pub path: PathBuf,
    pub asset_id: AssetId,
    pub kind: AssetKind,
    pub sha256: String,
    pub byte_len: usize,
    pub dependencies: Vec<String>,
}

/// Output of a successful [`run_daw_mixdown_bridge`] execution.
#[derive(Debug, Clone, PartialEq)]
pub struct DawMixdownReport {
    pub name: String,
    /// Directory `<out_dir>/<name>` containing all emitted files.
    pub out_dir: PathBuf,
    pub sample_rate: u32,
    pub fps: u32,
    pub timecode_rate: TimecodeRate,
    pub program_frames: u64,
    pub program_duration_tc: String,
    pub program_duration_secs: f64,
    pub total_audio_frames: u64,
    pub nle_audio_tracks: usize,
    pub nle_clip_count: usize,
    pub stems: Vec<StemMixdownSummary>,
    pub master_loudness: MasterLoudnessSummary,
    pub report_json: String,
    pub manifest_json: String,
    pub artifacts: Vec<MixdownArtifact>,
}

impl DawMixdownReport {
    /// Returns the artifact matching `role` (e.g. `"master_wav"`, `"delivery_report"`,
    /// `"manifest"`, or `"stem:<stem_name>"`).
    pub fn artifact(&self, role: &str) -> Option<&MixdownArtifact> {
        self.artifacts.iter().find(|a| a.role == role)
    }
}

// ------------------------------------------------------ synthesis & DSP

fn db_to_lin(db: f64) -> f64 {
    10.0_f64.powf(db / 20.0)
}

fn stem_wav_file(stem_name: &str) -> String {
    format!("stem_{stem_name}.wav")
}

/// Canonical artifact file names for the fixed master/report/manifest files.
pub fn master_artifact_files(name: &str) -> [String; 3] {
    [
        format!("{name}_master.wav"),
        format!("{name}_delivery_report.json"),
        format!("{name}_manifest.json"),
    ]
}

fn synthesize_tone(
    freq_hz: f64,
    harmonic_mix: f64,
    amplitude: f64,
    sample_rate: u32,
    frames: usize,
) -> Vec<[f64; 2]> {
    let w = TAU * freq_hz / f64::from(sample_rate);
    let norm = 1.0 / (1.0 + harmonic_mix);
    (0..frames)
        .map(|n| {
            let phase = (w * n as f64) % TAU;
            let phase2 = (2.0 * phase) % TAU;
            let s = amplitude * norm * (phase.sin() + harmonic_mix * phase2.sin());
            [s, s]
        })
        .collect()
}

struct RenderedStem {
    spec_index: usize,
    /// Processed stereo `f32` samples aligned to the stem's active window.
    stereo_f32: Arc<[StereoF32]>,
    /// Encoded PCM16 stereo WAV bytes for this stem.
    wav_bytes: Vec<u8>,
    integrated_lufs: Option<f64>,
    true_peak_dbtp: Option<f64>,
    sample_peak_dbfs: Option<f64>,
}

fn encode_and_verify_pcm16_wav(
    sample_rate: u32,
    samples: &[[f64; 2]],
) -> BridgeResult<(Vec<u8>, Vec<[i16; 2]>)> {
    let mut interleaved = Vec::with_capacity(samples.len() * 2);
    for frame in samples {
        for &ch in frame {
            if !ch.is_finite() {
                return Err(DawMixdownError::MediaIo(
                    "refusing to encode non-finite audio sample".into(),
                ));
            }
            let q = (ch.clamp(-1.0, 1.0) * 32_767.0).round() as i16;
            interleaved.push(q);
        }
    }
    let wav = mediaio::encode_pcm16_stereo_wav_bytes(sample_rate, &interleaved);
    let decoded = decode_wav(&wav, &DecodeLimits::standard_4k())
        .map_err(|e| DawMixdownError::MediaIo(format!("WAV round-trip decode failed: {e}")))?;
    if decoded.sample_rate != sample_rate
        || decoded.channels != 2
        || decoded.format != AudioSampleFormat::I16
    {
        return Err(DawMixdownError::MediaIo(format!(
            "WAV round-trip format mismatch: sr={}, ch={}, fmt={:?}",
            decoded.sample_rate, decoded.channels, decoded.format
        )));
    }
    let expected_bytes = samples.len() * 4;
    if decoded.data.len() != expected_bytes {
        return Err(DawMixdownError::MediaIo(format!(
            "WAV round-trip byte length {} != expected {expected_bytes}",
            decoded.data.len()
        )));
    }
    let pcm: Vec<[i16; 2]> = decoded
        .data
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&[a, b, c, d]| [i16::from_le_bytes([a, b]), i16::from_le_bytes([c, d])])
        .collect();
    Ok((wav, pcm))
}

fn process_interleaved_in_chunks(
    processor: &mut dyn Processor,
    sample_rate: u32,
    interleaved: &mut [f32],
) -> BridgeResult<()> {
    let total_frames = interleaved.len() / 2;
    processor
        .prepare(sample_rate, DSP_BLOCK_FRAMES)
        .map_err(|e| DawMixdownError::Dsp(format!("processor prepare failed: {e}")))?;
    let mut offset = 0usize;
    while offset < total_frames {
        let chunk_frames = (total_frames - offset).min(DSP_BLOCK_FRAMES);
        let start = offset * 2;
        let end = start + chunk_frames * 2;
        let mut block = Block::from_interleaved(
            chunk_frames,
            2,
            sample_rate,
            interleaved[start..end].to_vec(),
        )
        .map_err(|e| DawMixdownError::Dsp(e.to_string()))?;
        processor
            .process(&mut block)
            .map_err(|e| DawMixdownError::Dsp(e.to_string()))?;
        interleaved[start..end].copy_from_slice(block.samples());
        offset += chunk_frames;
    }
    Ok(())
}

fn render_stem(
    spec: &DawMixdownSpec,
    spec_index: usize,
    stem: &StemSpec,
    spf: u64,
) -> BridgeResult<RenderedStem> {
    let sr = spec.sample_rate;
    let stem_frames_u64 = stem
        .duration_frames
        .checked_mul(spf)
        .ok_or_else(|| DawMixdownError::DawSession("stem sample count overflow".into()))?;
    let stem_frames = usize::try_from(stem_frames_u64)
        .map_err(|_| DawMixdownError::DawSession("stem sample count exceeds usize".into()))?;

    if stem.mute {
        let zeros_f64 = vec![[0.0_f64; 2]; stem_frames];
        let (wav_bytes, _) = encode_and_verify_pcm16_wav(sr, &zeros_f64)?;
        let stereo_f32: Arc<[StereoF32]> = vec![[0.0_f32; 2]; stem_frames].into();
        return Ok(RenderedStem {
            spec_index,
            stereo_f32,
            wav_bytes,
            integrated_lufs: None,
            true_peak_dbtp: None,
            sample_peak_dbfs: None,
        });
    }

    // 1. Synthesize stem inside a real `daw::DawSession` (gain automation, pan, MIDI, aux delay).
    let mut session = DawSession::new(sr, 4, 4, DAW_SESSION_HEADROOM);
    let track_id = session
        .add_track(&stem.name)
        .map_err(|e| DawMixdownError::DawSession(e.to_string()))?;

    let use_aux = stem.aux_send_gain > 0.0 && spec.aux_delay_ms > 0.0;
    let aux_bus_id = if use_aux {
        let delay_samples = ((spec.aux_delay_ms * 1e-3) * f64::from(sr)).round() as usize;
        let id = session
            .add_bus("AuxDelay", 1.0, delay_samples, spec.aux_feedback)
            .map_err(|e| DawMixdownError::DawSession(e.to_string()))?;
        Some(id)
    } else {
        None
    };

    let linear_gain = db_to_lin(stem.gain_db);
    let mut lane = AutomationLane::new(linear_gain);
    lane.add_point(0, linear_gain)
        .map_err(|e| DawMixdownError::DawSession(e.to_string()))?;
    if stem_frames > 1 {
        lane.add_point((stem_frames - 1) as u64, linear_gain)
            .map_err(|e| DawMixdownError::DawSession(e.to_string()))?;
    }

    {
        let tr = session
            .tracks
            .get_mut(&track_id)
            .ok_or_else(|| DawMixdownError::DawSession("missing stem track".into()))?;
        tr.pan = stem.pan;
        tr.gain_lane = lane;
        match &stem.source {
            StemSource::Tone {
                freq_hz,
                harmonic_mix,
                amplitude,
            } => {
                tr.audio_clip = synthesize_tone(*freq_hz, *harmonic_mix, *amplitude, sr, stem_frames);
            }
            StemSource::MidiPattern {
                ticks_per_beat,
                notes,
            } => {
                let mut clip = MidiClip::new(*ticks_per_beat);
                for n in notes {
                    clip.add_note(MidiNote {
                        pitch: n.pitch,
                        velocity: n.velocity,
                        start_tick: n.start_tick,
                        duration_ticks: n.duration_ticks,
                    })
                    .map_err(|e| DawMixdownError::DawSession(e.to_string()))?;
                }
                tr.midi_clip = Some(clip);
            }
            StemSource::Pcm(pcm) => {
                tr.audio_clip = pcm.frames.iter().map(|f| f.map(f64::from)).collect();
            }
        }
    }

    if let Some(bus_id) = aux_bus_id {
        session
            .add_send(
                track_id,
                BusSend {
                    target_bus: bus_id,
                    gain: stem.aux_send_gain,
                    pre_fader: false,
                },
            )
            .map_err(|e| DawMixdownError::DawSession(e.to_string()))?;
    }

    let (daw_buf, _stats) = session
        .mixdown_stereo(stem_frames, spec.bpm)
        .map_err(|e| DawMixdownError::DawSession(e.to_string()))?;

    // Real audio must keep its level: refuse what the session or WAV would clip.
    if matches!(stem.source, StemSource::Pcm(_)) {
        let peak = daw_buf
            .iter()
            .flatten()
            .fold(0.0_f64, |m, s| m.max(s.abs()));
        if peak > 1.0 + PCM_PEAK_TOLERANCE {
            return Err(DawMixdownError::DawSession(format!(
                "stem {:?} peaks at {:.2} dBFS after gain and pan; lower its level",
                stem.name,
                20.0 * peak.log10()
            )));
        }
    }

    // 2. Convert to interleaved f32 and apply equal-power clip fades via `daw::clip_fades`.
    let mut interleaved = Vec::with_capacity(stem_frames * 2);
    for frame in &daw_buf {
        if !frame[0].is_finite() || !frame[1].is_finite() {
            return Err(DawMixdownError::DawSession(format!(
                "stem {:?} produced non-finite DAW samples",
                stem.name
            )));
        }
        interleaved.push(frame[0] as f32);
        interleaved.push(frame[1] as f32);
    }

    let fade_in = (stem.fade_in_frames > 0).then_some(DawFade {
        curve: DawFadeCurve::EqualPower,
        length_samples: stem.fade_in_frames * spf,
    });
    let fade_out = (stem.fade_out_frames > 0).then_some(DawFade {
        curve: DawFadeCurve::EqualPower,
        length_samples: stem.fade_out_frames * spf,
    });
    apply_fades(&mut interleaved, 2, fade_in, fade_out)
        .map_err(|e| DawMixdownError::DawSession(format!("clip fades failed: {e}")))?;

    // 3. Process per-stem `audio_dsp` EQ chain.
    if !stem.eq_bands.is_empty() {
        let mut filters = Vec::with_capacity(stem.eq_bands.len());
        for band in &stem.eq_bands {
            let f = FilterEffect::new(band.kind.to_rbj(), band.freq_hz, band.q)
                .map_err(|e| DawMixdownError::Dsp(e.to_string()))?;
            filters.push(f);
        }
        let mut eq = EqChain::new(filters).map_err(|e| DawMixdownError::Dsp(e.to_string()))?;
        process_interleaved_in_chunks(&mut eq, sr, &mut interleaved)?;
    }

    // 4. Process per-stem `audio_dsp` compressor.
    if let Some(c) = stem.compressor {
        let params = DynamicsParams {
            threshold_db: c.threshold_db,
            ratio: c.ratio,
            knee_db: c.knee_db,
            attack_ms: c.attack_ms,
            release_ms: c.release_ms,
            makeup_db: c.makeup_db,
            lookahead_samples: 0,
        };
        let mut comp = Compressor::new(params, Detector::Peak)
            .map_err(|e| DawMixdownError::Dsp(e.to_string()))?;
        process_interleaved_in_chunks(&mut comp, sr, &mut interleaved)?;
    }

    // 5. Verify finiteness, convert for NLE timeline and WAV export, and measure stem loudness.
    if interleaved.iter().any(|s| !s.is_finite()) {
        return Err(DawMixdownError::Dsp(format!(
            "stem {:?} produced non-finite samples after DSP",
            stem.name
        )));
    }
    let mut stereo_f32_vec = Vec::with_capacity(stem_frames);
    let mut stereo_f64_vec = Vec::with_capacity(stem_frames);
    for &[l, r] in interleaved.as_chunks::<2>().0 {
        stereo_f32_vec.push([l, r]);
        stereo_f64_vec.push([f64::from(l), f64::from(r)]);
    }
    let (wav_bytes, pcm) = encode_and_verify_pcm16_wav(sr, &stereo_f64_vec)?;
    let meter = measure_pcm16(&pcm, sr).map_err(|e| DawMixdownError::Loudness(e.to_string()))?;

    Ok(RenderedStem {
        spec_index,
        stereo_f32: stereo_f32_vec.into(),
        wav_bytes,
        integrated_lufs: meter.integrated_lufs.is_finite().then_some(meter.integrated_lufs),
        true_peak_dbtp: meter.true_peak_dbtp.is_finite().then_some(meter.true_peak_dbtp),
        sample_peak_dbfs: meter
            .sample_peak_dbfs
            .is_finite()
            .then_some(meter.sample_peak_dbfs),
    })
}

// ------------------------------------------------ NLE alignment & master

struct AlignedTimeline {
    timeline: NleTimeline,
    rate: TimecodeRate,
    track_names: Vec<String>,
    clip_ids: Vec<ClipId>,
    audio_tracks: usize,
}

fn assemble_nle_timeline(spec: &DawMixdownSpec) -> BridgeResult<AlignedTimeline> {
    let rate = TimecodeRate::from_integer_fps(spec.fps)
        .ok_or_else(|| invalid(format!("fps {} has no timecode rate", spec.fps)))?;
    let tps = u64::from(spec.sample_rate);
    let fps = u64::from(spec.fps);
    let ft = tps / fps;
    let count = spec.stems.len();
    let mut tl = NleTimeline::new(tps, fps, count, count);
    if tl.state().frame_ticks() != Some(ft) {
        return Err(DawMixdownError::Timeline(
            "sample rate is not an exact multiple of fps".into(),
        ));
    }

    let mut track_names = Vec::with_capacity(count);
    let mut clip_ids = Vec::with_capacity(count);
    for (idx, stem) in spec.stems.iter().enumerate() {
        let track_name = format!("A{}", idx + 1);
        let track_id: TrackId = tl
            .add_track_kind(&track_name, TrackKind::Audio)
            .map_err(|e| DawMixdownError::Timeline(format!("add track {track_name}: {e}")))?;
        let asset_id = STEM_ASSET_BASE + idx as u32 + 1;
        let clip_id = tl
            .add_clip(
                track_id,
                asset_id,
                stem.start_frame * ft,
                stem.duration_frames * ft,
                0,
                stem.duration_frames * ft,
            )
            .map_err(|e| {
                DawMixdownError::Timeline(format!("place stem {:?} on {track_name}: {e}", stem.name))
            })?;
        track_names.push(track_name);
        clip_ids.push(clip_id);
    }

    let integrity = tl.check_integrity();
    if !integrity.is_clean() {
        return Err(DawMixdownError::Timeline(format!(
            "timeline integrity check failed: {:?}",
            integrity.issues
        )));
    }
    let max_ticks = spec.program_frames * ft;
    if tl.total_duration_ticks() > max_ticks {
        return Err(DawMixdownError::Timeline(format!(
            "timeline duration {} ticks exceeds program length {max_ticks} ticks",
            tl.total_duration_ticks()
        )));
    }

    Ok(AlignedTimeline {
        timeline: tl,
        rate,
        track_names,
        clip_ids,
        audio_tracks: count,
    })
}

fn measure_nle(
    sample_rate: u32,
    frames: &[StereoF32],
) -> BridgeResult<nle::loudness_meter::LoudnessReport> {
    let mut meter = LoudnessMeter::new(sample_rate, &[ChannelRole::Left, ChannelRole::Right])
        .map_err(|e| DawMixdownError::Loudness(e.to_string()))?;
    let interleaved: Vec<f32> = frames.iter().flatten().copied().collect();
    meter
        .push_interleaved(&interleaved)
        .map_err(|e| DawMixdownError::Loudness(e.to_string()))?;
    Ok(meter.report())
}

struct MasterMixOutcome {
    wav_bytes: Vec<u8>,
    total_frames: u64,
    loudness: MasterLoudnessSummary,
}

fn mix_and_master(
    spec: &DawMixdownSpec,
    aligned: &AlignedTimeline,
    rendered: &[RenderedStem],
    spf: u64,
    progress: &mut dyn FnMut(f32, &'static str) -> BridgeResult<()>,
) -> BridgeResult<MasterMixOutcome> {
    let sr = spec.sample_rate;
    let total_frames_u64 = spec
        .program_frames
        .checked_mul(spf)
        .ok_or_else(|| DawMixdownError::Timeline("program sample count overflow".into()))?;
    let total_frames = usize::try_from(total_frames_u64)
        .map_err(|_| DawMixdownError::Timeline("program sample count exceeds usize".into()))?;

    let mut sources: BTreeMap<u32, Arc<[StereoF32]>> = BTreeMap::new();
    let mut fades: BTreeMap<ClipId, (NleFade, NleFade)> = BTreeMap::new();
    let mut gains: BTreeMap<ClipId, f32> = BTreeMap::new();
    for (stem, &clip_id) in rendered.iter().zip(&aligned.clip_ids) {
        let asset_id = STEM_ASSET_BASE + stem.spec_index as u32 + 1;
        sources.insert(asset_id, stem.stereo_f32.clone());
        fades.insert(clip_id, (NleFade::NONE, NleFade::NONE));
        gains.insert(clip_id, 0.0_f32);
    }

    let mixer = AudioMixer::from_timeline(&aligned.timeline, sr, &sources, &fades, &gains)
        .map_err(DawMixdownError::Timeline)?;
    if mixer.duration_frames() > total_frames_u64 {
        return Err(DawMixdownError::Timeline(
            "aligned stems extend past program end".into(),
        ));
    }

    let mut raw_mix = vec![[0.0_f32; 2]; total_frames];
    let stats = mixer.mix_into(0, &mut raw_mix);
    if stats.non_finite > 0 {
        return Err(DawMixdownError::Timeline(format!(
            "summed mix contains {} non-finite samples",
            stats.non_finite
        )));
    }

    progress(0.58, "measuring source loudness")?;
    let raw_nle = measure_nle(sr, &raw_mix)?;
    let source_lufs = raw_nle
        .integrated_lufs
        .ok_or_else(|| DawMixdownError::Loudness("master mix is silent or below gating threshold".into()))?;
    let source_tp = raw_nle
        .true_peak_dbtp_approx
        .ok_or_else(|| DawMixdownError::Loudness("master mix has no measurable true peak".into()))?;

    let loudness_gain_db = spec.target_lufs - source_lufs;
    let safe_ceiling_db = spec.max_true_peak_dbtp - TRUE_PEAK_MARGIN_DB;
    let mut applied_gain_db = loudness_gain_db;
    let mut peak_limited = false;
    let mut limiter_max_gr_db = 0.0_f64;

    if spec.master_limiter.is_none() {
        let peak_gain_db = safe_ceiling_db - source_tp;
        if peak_gain_db < loudness_gain_db {
            applied_gain_db = peak_gain_db;
            peak_limited = true;
        }
    }

    if !applied_gain_db.is_finite()
        || !(MIN_MASTER_GAIN_DB..=MAX_MASTER_GAIN_DB).contains(&applied_gain_db)
    {
        return Err(DawMixdownError::Loudness(format!(
            "required master gain {applied_gain_db:.2} dB outside {MIN_MASTER_GAIN_DB}..={MAX_MASTER_GAIN_DB} dB"
        )));
    }

    progress(0.61, "normalizing the master")?;
    let gain_lin = db_to_lin(applied_gain_db);
    let mut mastered_f64: Vec<[f64; 2]> = raw_mix
        .iter()
        .map(|f| [f64::from(f[0]) * gain_lin, f64::from(f[1]) * gain_lin])
        .collect();

    // Optional latency-compensated lookahead brick-wall limiter from `audio_dsp`.
    if let Some(lim_spec) = spec.master_limiter {
        progress(0.64, "limiting the master")?;
        let effective_ceiling = lim_spec.ceiling_db.min(safe_ceiling_db);
        let lookahead = lim_spec.lookahead_samples;
        let mut limiter = Limiter::new(effective_ceiling, lim_spec.release_ms, lookahead)
            .map_err(|e| DawMixdownError::Dsp(e.to_string()))?;
        limiter
            .prepare(sr, DSP_BLOCK_FRAMES)
            .map_err(|e| DawMixdownError::Dsp(e.to_string()))?;

        // Append `lookahead` zero frames to flush the delay line so output stays aligned.
        let padded_frames = total_frames + lookahead;
        let mut padded_interleaved = Vec::with_capacity(padded_frames * 2);
        for frame in &mastered_f64 {
            padded_interleaved.push(frame[0] as f32);
            padded_interleaved.push(frame[1] as f32);
        }
        padded_interleaved.resize(padded_frames * 2, 0.0_f32);

        let mut offset = 0usize;
        while offset < padded_frames {
            let chunk_frames = (padded_frames - offset).min(DSP_BLOCK_FRAMES);
            let start = offset * 2;
            let end = start + chunk_frames * 2;
            let mut block = Block::from_interleaved(
                chunk_frames,
                2,
                sr,
                padded_interleaved[start..end].to_vec(),
            )
            .map_err(|e| DawMixdownError::Dsp(e.to_string()))?;
            limiter
                .process(&mut block)
                .map_err(|e| DawMixdownError::Dsp(e.to_string()))?;
            limiter_max_gr_db = limiter_max_gr_db.max(f64::from(limiter.gain_reduction_db()));
            padded_interleaved[start..end].copy_from_slice(block.samples());
            offset += chunk_frames;
        }
        if limiter_max_gr_db > 0.01 {
            peak_limited = true;
        }
        let aligned_slice = &padded_interleaved[lookahead * 2..(lookahead + total_frames) * 2];
        for (dst, &[l, r]) in mastered_f64
            .iter_mut()
            .zip(aligned_slice.as_chunks::<2>().0)
        {
            dst[0] = f64::from(l);
            dst[1] = f64::from(r);
        }
    }

    // Final 4x oversampled true-peak ceiling guard (protects against inter-sample overs).
    progress(0.68, "checking the master peak")?;
    let pre_encode_daw =
        measure_stereo(&mastered_f64, sr).map_err(|e| DawMixdownError::Loudness(e.to_string()))?;
    if pre_encode_daw.true_peak_dbtp > safe_ceiling_db {
        let trim_db = safe_ceiling_db - pre_encode_daw.true_peak_dbtp;
        let trim_lin = db_to_lin(trim_db);
        for frame in &mut mastered_f64 {
            frame[0] *= trim_lin;
            frame[1] *= trim_lin;
        }
        applied_gain_db += trim_db;
        peak_limited = true;
    }

    // Encode PCM16 stereo WAV via `mediaio` and round-trip verify.
    progress(0.71, "encoding the master")?;
    let (wav_bytes, pcm) = encode_and_verify_pcm16_wav(sr, &mastered_f64)?;

    // Cross-verify shipped PCM16 audio with both `nle` and `daw` BS.1770 meters.
    progress(0.74, "measuring the encoded master")?;
    let shipped_nle = measure_nle(sr, &pcm16_to_f32(&pcm))?;
    let integrated_lufs = shipped_nle
        .integrated_lufs
        .ok_or_else(|| DawMixdownError::Loudness("shipped master WAV is silent".into()))?;
    let true_peak_dbtp = shipped_nle
        .true_peak_dbtp_approx
        .ok_or_else(|| DawMixdownError::Loudness("shipped master WAV has no true peak".into()))?;
    let sample_peak_dbfs = shipped_nle
        .sample_peak_dbfs
        .ok_or_else(|| DawMixdownError::Loudness("shipped master WAV has no sample peak".into()))?;

    progress(0.77, "cross-checking master loudness")?;
    let shipped_daw =
        measure_pcm16(&pcm, sr).map_err(|e| DawMixdownError::Loudness(e.to_string()))?;

    if shipped_daw.clipped_samples > 0 {
        return Err(DawMixdownError::Loudness(format!(
            "shipped master WAV contains {} clipped samples",
            shipped_daw.clipped_samples
        )));
    }
    if true_peak_dbtp > spec.max_true_peak_dbtp + TRUE_PEAK_TOLERANCE_DB
        || shipped_daw.true_peak_dbtp > spec.max_true_peak_dbtp + TRUE_PEAK_TOLERANCE_DB
    {
        return Err(DawMixdownError::Loudness(format!(
            "shipped true peak (nle={true_peak_dbtp:.2} dBTP, daw={:.2} dBTP) exceeds ceiling {:.2} dBTP",
            shipped_daw.true_peak_dbtp, spec.max_true_peak_dbtp
        )));
    }
    if !peak_limited && (integrated_lufs - spec.target_lufs).abs() > LUFS_TOLERANCE_LU {
        return Err(DawMixdownError::Loudness(format!(
            "shipped integrated loudness {integrated_lufs:.2} LUFS misses target {:.2} LUFS",
            spec.target_lufs
        )));
    }
    if !shipped_daw.integrated_lufs.is_finite()
        || (shipped_daw.integrated_lufs - integrated_lufs).abs() > CROSS_METER_TOLERANCE
        || !shipped_daw.true_peak_dbtp.is_finite()
        || (shipped_daw.true_peak_dbtp - true_peak_dbtp).abs() > CROSS_METER_TOLERANCE
    {
        return Err(DawMixdownError::Loudness(format!(
            "nle ({integrated_lufs:.2} LUFS, {true_peak_dbtp:.2} dBTP) and daw ({:.2} LUFS, {:.2} dBTP) meters disagree",
            shipped_daw.integrated_lufs, shipped_daw.true_peak_dbtp
        )));
    }

    Ok(MasterMixOutcome {
        wav_bytes,
        total_frames: total_frames_u64,
        loudness: MasterLoudnessSummary {
            source_integrated_lufs: source_lufs,
            source_true_peak_dbtp: source_tp,
            applied_gain_db,
            limiter_max_gr_db,
            peak_limited,
            integrated_lufs,
            true_peak_dbtp,
            sample_peak_dbfs,
            rms_dbfs: shipped_daw.rms_dbfs,
            crest_factor_db: shipped_daw.crest_factor_db,
            loudness_range_lu: shipped_nle.loudness_range_lu,
            daw_integrated_lufs: shipped_daw.integrated_lufs,
            daw_true_peak_dbtp: shipped_daw.true_peak_dbtp,
            clipped_samples: shipped_daw.clipped_samples,
        },
    })
}

// ------------------------------------------------------ JSON serialization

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

fn opt_fixed(v: Option<f64>) -> String {
    v.map_or_else(|| "null".to_string(), fixed)
}

#[allow(clippy::too_many_arguments)]
fn format_delivery_report_json(
    spec: &DawMixdownSpec,
    rate: TimecodeRate,
    duration_tc: &str,
    duration_secs: f64,
    total_audio_frames: u64,
    nle_audio_tracks: usize,
    nle_clip_count: usize,
    master_wav_file: &str,
    master_wav_sha256: &str,
    master_wav_bytes: usize,
    loudness: &MasterLoudnessSummary,
    stems: &[StemMixdownSummary],
) -> String {
    let mut o = String::from("{\n");
    let _ = writeln!(o, "  \"schema\": {},", json_quoted(REPORT_SCHEMA));
    let _ = writeln!(o, "  \"name\": {},", json_quoted(&spec.name));
    let _ = writeln!(
        o,
        "  \"timeline\": {{\"fps\": {}, \"timecode\": {}, \"drop_frame\": {}, \"program_frames\": {}, \"duration_tc\": {}, \"duration_secs\": {}, \"audio_tracks\": {nle_audio_tracks}, \"clip_count\": {nle_clip_count}, \"integrity_clean\": true}},",
        spec.fps,
        json_quoted(&format!("{}fps", rate.nominal_fps())),
        rate.is_drop_frame(),
        spec.program_frames,
        json_quoted(duration_tc),
        fixed(duration_secs),
    );
    let _ = writeln!(
        o,
        "  \"master\": {{\"file\": {}, \"sha256\": {}, \"bytes\": {master_wav_bytes}, \"sample_rate\": {}, \"channels\": 2, \"bits\": 16, \"frames\": {total_audio_frames}, \"bpm\": {}, \"target_lufs\": {}, \"max_true_peak_dbtp\": {}, \"source_integrated_lufs\": {}, \"source_true_peak_dbtp\": {}, \"applied_gain_db\": {}, \"limiter_max_gr_db\": {}, \"peak_limited\": {}, \"integrated_lufs\": {}, \"true_peak_dbtp\": {}, \"sample_peak_dbfs\": {}, \"rms_dbfs\": {}, \"crest_factor_db\": {}, \"loudness_range_lu\": {}, \"daw_integrated_lufs\": {}, \"daw_true_peak_dbtp\": {}, \"clipped_samples\": {}}},",
        json_quoted(master_wav_file),
        json_quoted(master_wav_sha256),
        spec.sample_rate,
        fixed(spec.bpm),
        fixed(spec.target_lufs),
        fixed(spec.max_true_peak_dbtp),
        fixed(loudness.source_integrated_lufs),
        fixed(loudness.source_true_peak_dbtp),
        fixed(loudness.applied_gain_db),
        fixed(loudness.limiter_max_gr_db),
        loudness.peak_limited,
        fixed(loudness.integrated_lufs),
        fixed(loudness.true_peak_dbtp),
        fixed(loudness.sample_peak_dbfs),
        fixed(loudness.rms_dbfs),
        fixed(loudness.crest_factor_db),
        opt_fixed(loudness.loudness_range_lu),
        fixed(loudness.daw_integrated_lufs),
        fixed(loudness.daw_true_peak_dbtp),
        loudness.clipped_samples,
    );
    let stem_rows: Vec<String> = stems
        .iter()
        .map(|s| {
            format!(
                "{{\"name\": {}, \"track\": {}, \"clip_id\": {}, \"start_frame\": {}, \"duration_frames\": {}, \"start_tc\": {}, \"end_tc\": {}, \"sample_frames\": {}, \"mute\": {}, \"pan\": {}, \"gain_db\": {}, \"eq_band_count\": {}, \"compressed\": {}, \"aux_send_gain\": {}, \"integrated_lufs\": {}, \"true_peak_dbtp\": {}, \"sample_peak_dbfs\": {}, \"wav_file\": {}, \"wav_sha256\": {}, \"wav_bytes\": {}}}",
                json_quoted(&s.name),
                json_quoted(&s.track),
                s.clip_id,
                s.start_frame,
                s.duration_frames,
                json_quoted(&s.start_tc),
                json_quoted(&s.end_tc),
                s.sample_frames,
                s.mute,
                fixed(s.pan),
                fixed(s.gain_db),
                s.eq_band_count,
                s.compressed,
                fixed(s.aux_send_gain),
                opt_fixed(s.integrated_lufs),
                opt_fixed(s.true_peak_dbtp),
                opt_fixed(s.sample_peak_dbfs),
                json_quoted(&s.wav_file),
                json_quoted(&s.wav_sha256),
                s.wav_bytes,
            )
        })
        .collect();
    let _ = writeln!(o, "  \"stems\": [\n    {}\n  ]", stem_rows.join(",\n    "));
    o.push_str("}\n");
    o
}

struct PendingArtifact {
    role: String,
    file: String,
    kind: AssetKind,
    bytes: Vec<u8>,
    dependencies: Vec<String>,
}

fn format_manifest_json(name: &str, prefix: &str, entries: &[PendingArtifact]) -> String {
    let mut o = String::from("{\n");
    let _ = writeln!(o, "  \"schema\": {},", json_quoted(MANIFEST_SCHEMA));
    let _ = writeln!(o, "  \"name\": {},", json_quoted(name));
    let _ = writeln!(o, "  \"uri_prefix\": {},", json_quoted(prefix));
    let rows: Vec<String> = entries
        .iter()
        .map(|e| {
            let deps: Vec<String> = e.dependencies.iter().map(|d| json_quoted(d)).collect();
            let uri = format!("{prefix}/{}", e.file);
            format!(
                "{{\"role\": {}, \"file\": {}, \"uri\": {}, \"kind\": {}, \"bytes\": {}, \"sha256\": {}, \"dependencies\": [{}]}}",
                json_quoted(&e.role),
                json_quoted(&e.file),
                json_quoted(&uri),
                json_quoted(e.kind.as_str()),
                e.bytes.len(),
                json_quoted(&sha256_hex(&e.bytes)),
                deps.join(", "),
            )
        })
        .collect();
    let _ = writeln!(o, "  \"artifacts\": [\n    {}\n  ]", rows.join(",\n    "));
    o.push_str("}\n");
    o
}

// ------------------------------------------------------------ atomic I/O

fn io_err(path: &Path, e: std::io::Error) -> DawMixdownError {
    DawMixdownError::Io {
        path: path.display().to_string(),
        message: e.to_string(),
    }
}

fn io_msg(path: &Path, message: &str) -> DawMixdownError {
    DawMixdownError::Io {
        path: path.display().to_string(),
        message: message.to_string(),
    }
}

/// Rebuilds `path` from its components, dropping trailing `/` and `/.` so
/// `symlink_metadata` inspects the path itself rather than dereferencing a
/// trailing slash on POSIX.
fn normalize_path(path: &Path) -> BridgeResult<PathBuf> {
    let normalized: PathBuf = path.components().collect();
    if normalized.as_os_str().is_empty() {
        return Err(io_msg(path, "empty path"));
    }
    Ok(normalized)
}

fn lstat(path: &Path) -> BridgeResult<Option<std::fs::Metadata>> {
    let path = normalize_path(path)?;
    match std::fs::symlink_metadata(&path) {
        Ok(m) => Ok(Some(m)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io_err(&path, e)),
    }
}

fn require_real_dir(path: &Path, meta: &std::fs::Metadata) -> BridgeResult<()> {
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

fn create_real_dir_all(dir: &Path) -> BridgeResult<()> {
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

fn create_staging_dir(out_dir: &Path, name: &str) -> BridgeResult<PathBuf> {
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

fn require_real_ancestors(path: &Path) -> BridgeResult<()> {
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
    fn check_file(&self, path: &Path) -> BridgeResult<()> {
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

    fn finish(&self, staging: &Path) -> BridgeResult<()> {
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

fn write_new_file(path: &Path, bytes: &[u8], cleanup: &mut StageCleanup) -> BridgeResult<()> {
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

fn write_artifacts_atomically(
    out_dir: &Path,
    job_dir: &Path,
    name: &str,
    files: &[(&str, &[u8])],
) -> BridgeResult<()> {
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
        if let Err(DawMixdownError::Io { message, .. }) = &mut result {
            message.push_str(&format!(" (cleanup failed: {error})"));
        } else {
            // The files are committed. A warning must not prevent DB adoption,
            // even if the diagnostic stream itself is unavailable.
            use std::io::Write as _;
            let _ = writeln!(
                std::io::stderr().lock(),
                "DAW mixdown published, cleanup failed: {error}"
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
) -> BridgeResult<()> {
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
            if let DawMixdownError::Io { message, .. } = &mut err {
                message.push_str(&format!(" ({detail})"));
            }
        }
    }
    Err(err)
}

// -------------------------------------------------------------- entry point

/// Runs the full DAW + Audio-DSP <-> NLE / MediaIO / AssetDb multi-stem
/// mixdown pipeline, writes all artifacts atomically to `<out_dir>/<name>/`,
/// and registers them in `db` with dependency edges.
///
/// Fails closed: validation, DSP, timeline alignment, loudness/peak compliance,
/// WAV round-trip verification, and staged `AssetDb` publication all complete
/// before touching disk or mutating `db`. Any failure leaves `db` unchanged.
pub fn run_daw_mixdown_bridge(
    spec: &DawMixdownSpec,
    out_dir: &Path,
    db: &mut AssetDb,
) -> Result<DawMixdownReport, DawMixdownError> {
    run_with_progress(spec, out_dir, db, |_, _| Ok(()))
}

/// Same bridge with cooperative cancellation at safe boundaries. The final
/// file transaction completes or rolls back as a unit once started.
pub(crate) fn run_with_progress(
    spec: &DawMixdownSpec,
    out_dir: &Path,
    db: &mut AssetDb,
    mut progress: impl FnMut(f32, &'static str) -> BridgeResult<()>,
) -> BridgeResult<DawMixdownReport> {
    progress(0.0, "checking mixdown inputs")?;
    spec.validate()?;
    let out_dir = validate_out_dir(out_dir)?;
    let spf = spec
        .samples_per_frame()
        .ok_or_else(|| invalid("sample_rate is not divisible by fps"))?;

    // 1. Synthesize and DSP-process each stem via `daw` + `audio_dsp`, bounce stem WAVs.
    let mut rendered = Vec::with_capacity(spec.stems.len());
    for (idx, stem) in spec.stems.iter().enumerate() {
        progress(
            0.5 * idx as f32 / spec.stems.len() as f32,
            "encoding mixdown stems",
        )?;
        rendered.push(render_stem(spec, idx, stem, spf)?);
    }

    // 2. Align all stems on an `nle::NleTimeline` and verify timeline integrity.
    progress(0.5, "aligning mixdown stems")?;
    let aligned = assemble_nle_timeline(spec)?;

    // 3. Sum aligned stems through `nle::AudioMixer`, normalize/limit, bounce master WAV.
    progress(0.55, "mixing and mastering audio")?;
    let master = mix_and_master(spec, &aligned, &rendered, spf, &mut progress)?;
    progress(0.8, "checking master and stem outputs")?;

    let duration_tc = Timecode::from_frame_index(spec.program_frames, aligned.rate)
        .map_err(|e| DawMixdownError::Timeline(e.to_string()))?
        .to_string();
    let duration_secs = spec.program_frames as f64 / f64::from(spec.fps);

    // 4. Build stem summaries and pending artifact list.
    let mut stem_summaries = Vec::with_capacity(spec.stems.len());
    let mut pending: Vec<PendingArtifact> = Vec::with_capacity(spec.stems.len() + 3);
    let mut stem_roles = Vec::with_capacity(spec.stems.len());

    for (idx, (stem, rend)) in spec.stems.iter().zip(rendered).enumerate() {
        let wav_file = stem_wav_file(&stem.name);
        let wav_sha256 = sha256_hex(&rend.wav_bytes);
        let wav_bytes_len = rend.wav_bytes.len();
        let start_tc = Timecode::from_frame_index(stem.start_frame, aligned.rate)
            .map_err(|e| DawMixdownError::Timeline(e.to_string()))?
            .to_string();
        let end_tc =
            Timecode::from_frame_index(stem.start_frame + stem.duration_frames, aligned.rate)
                .map_err(|e| DawMixdownError::Timeline(e.to_string()))?
                .to_string();

        stem_summaries.push(StemMixdownSummary {
            name: stem.name.clone(),
            track: aligned.track_names[idx].clone(),
            clip_id: aligned.clip_ids[idx],
            start_frame: stem.start_frame,
            duration_frames: stem.duration_frames,
            start_tc,
            end_tc,
            sample_frames: stem.duration_frames * spf,
            mute: stem.mute,
            pan: stem.pan,
            gain_db: stem.gain_db,
            eq_band_count: stem.eq_bands.len(),
            compressed: stem.compressor.is_some(),
            aux_send_gain: stem.aux_send_gain,
            integrated_lufs: rend.integrated_lufs,
            true_peak_dbtp: rend.true_peak_dbtp,
            sample_peak_dbfs: rend.sample_peak_dbfs,
            wav_file: wav_file.clone(),
            wav_sha256,
            wav_bytes: wav_bytes_len,
        });

        let role = format!("stem:{}", stem.name);
        stem_roles.push(role.clone());
        pending.push(PendingArtifact {
            role,
            file: wav_file,
            kind: AssetKind::Audio,
            bytes: rend.wav_bytes,
            dependencies: Vec::new(),
        });
    }

    let [master_wav_file, report_file, manifest_file] = master_artifact_files(&spec.name);
    let master_wav_sha256 = sha256_hex(&master.wav_bytes);
    let master_wav_bytes_len = master.wav_bytes.len();

    pending.push(PendingArtifact {
        role: "master_wav".to_string(),
        file: master_wav_file.clone(),
        kind: AssetKind::Audio,
        bytes: master.wav_bytes,
        dependencies: stem_roles.clone(),
    });

    let report_json = format_delivery_report_json(
        spec,
        aligned.rate,
        &duration_tc,
        duration_secs,
        master.total_frames,
        aligned.audio_tracks,
        aligned.clip_ids.len(),
        &master_wav_file,
        &master_wav_sha256,
        master_wav_bytes_len,
        &master.loudness,
        &stem_summaries,
    );
    let mut report_deps = stem_roles.clone();
    report_deps.push("master_wav".to_string());
    pending.push(PendingArtifact {
        role: "delivery_report".to_string(),
        file: report_file,
        kind: AssetKind::Generic,
        bytes: report_json.clone().into_bytes(),
        dependencies: report_deps,
    });

    let prefix = bridge_uri_prefix(&spec.name);
    let manifest_json = format_manifest_json(&spec.name, &prefix, &pending);
    let mut manifest_deps = stem_roles;
    manifest_deps.push("master_wav".to_string());
    manifest_deps.push("delivery_report".to_string());
    pending.push(PendingArtifact {
        role: "manifest".to_string(),
        file: manifest_file,
        kind: AssetKind::Generic,
        bytes: manifest_json.clone().into_bytes(),
        dependencies: manifest_deps,
    });

    // 5. Stage AssetDb mutations on a clone so any failure leaves `db` untouched.
    let job_dir = out_dir.join(&spec.name);
    let mut staged = db.clone();
    let mut role_to_id: BTreeMap<String, AssetId> = BTreeMap::new();
    let mut artifacts = Vec::with_capacity(pending.len());

    for (i, entry) in pending.iter().enumerate() {
        progress(
            0.85 + 0.1 * i as f32 / pending.len() as f32,
            "staging mixdown records",
        )?;
        let sha256 = sha256_hex(&entry.bytes);
        let uri = format!("{prefix}/{}", entry.file);
        let format_ext = entry.file.rsplit('.').next().unwrap_or("").to_string();
        let metadata = BTreeMap::from([
            ("bridge".to_string(), spec.name.clone()),
            ("format".to_string(), format_ext),
            ("role".to_string(), entry.role.clone()),
            ("sha256".to_string(), sha256.clone()),
            ("source".to_string(), "daw_mixdown".to_string()),
        ]);
        let asset_id = staged.upsert(uri.clone(), entry.kind, entry.bytes.clone(), metadata);
        role_to_id.insert(entry.role.clone(), asset_id);
        artifacts.push(MixdownArtifact {
            role: entry.role.clone(),
            file: entry.file.clone(),
            uri,
            path: job_dir.join(&entry.file),
            asset_id,
            kind: entry.kind,
            sha256,
            byte_len: entry.bytes.len(),
            dependencies: entry.dependencies.clone(),
        });
    }

    for entry in &pending {
        let dep_id = *role_to_id
            .get(&entry.role)
            .ok_or_else(|| DawMixdownError::AssetDb(format!("missing role {}", entry.role)))?;
        for target_role in &entry.dependencies {
            let target_id = *role_to_id.get(target_role).ok_or_else(|| {
                DawMixdownError::AssetDb(format!("missing dependency role {target_role}"))
            })?;
            staged
                .add_dependency(dep_id, target_id)
                .map_err(|e| DawMixdownError::AssetDb(e.to_string()))?;
        }
    }

    for a in &artifacts {
        let ok = staged
            .get_by_uri(&a.uri)
            .is_some_and(|rec| rec.id == a.asset_id && sha256_hex(&rec.payload) == a.sha256);
        if !ok {
            return Err(DawMixdownError::AssetDb(format!(
                "{} failed post-publish digest verification",
                a.uri
            )));
        }
    }

    // 6. Write all artifacts atomically, then commit `db`.
    let files: Vec<(&str, &[u8])> = pending
        .iter()
        .map(|e| (e.file.as_str(), e.bytes.as_slice()))
        .collect();
    progress(0.98, "writing mixdown files")?;
    write_artifacts_atomically(&out_dir, &job_dir, &spec.name, &files)?;
    *db = staged;

    Ok(DawMixdownReport {
        name: spec.name.clone(),
        out_dir: job_dir,
        sample_rate: spec.sample_rate,
        fps: spec.fps,
        timecode_rate: aligned.rate,
        program_frames: spec.program_frames,
        program_duration_tc: duration_tc,
        program_duration_secs: duration_secs,
        total_audio_frames: master.total_frames,
        nle_audio_tracks: aligned.audio_tracks,
        nle_clip_count: aligned.clip_ids.len(),
        stems: stem_summaries,
        master_loudness: master.loudness,
        report_json,
        manifest_json,
        artifacts,
    })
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
                    fs::write(job.join("repeat_master.wav"), "foreign").unwrap();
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
        let root = Scratch(crate::scratch::create_dir(std::env::temp_dir(), "audio"));
        let mut spec = DawMixdownSpec::demo("repeat");
        spec.program_frames = 25;
        spec.stems.truncate(1);
        spec.stems[0].duration_frames = 25;
        let mut db = AssetDb::new();
        let first = run_daw_mixdown_bridge(&spec, &root.0, &mut db).unwrap();
        let old = db.clone();
        let job = &first.out_dir;
        fs::write(job.join("notes"), "keep").unwrap();
        #[cfg(unix)]
        let permissions = [&root.0, job].map(|p| (p, p.metadata().unwrap().permissions()));
        spec.stems[0].pan = 0.5;
        CHANGE.set(Some(change));
        let result = run_daw_mixdown_bridge(&spec, &root.0, &mut db);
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
            assert!(matches!(error, DawMixdownError::Io { .. }));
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
                    Change::EditedInstall => art.role == "master_wav",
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
        let retry = run_daw_mixdown_bridge(&spec, &root.0, &mut db).unwrap();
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
        const CHILD: &str = "FORGE_TEST_AUDIO_CLEANUP";
        if std::env::var_os(CHILD).is_some() {
            check(Change::DenyCleanup);
            return;
        }
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "daw_mixdown_bridge::rollback_tests::cleanup_denied_after_publication_adopts_assets_and_reports_stage", "--nocapture"])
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
