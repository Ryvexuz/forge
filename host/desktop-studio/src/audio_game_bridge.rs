//! Audio DAW <-> Game/Media bridge.
//!
//! Builds a multi-track `daw::DawSession` from an [`AudioGameBridgeSpec`] (MIDI and
//! synthesized PCM stems routed through Music / Sfx / Ambience aux buses), mixes the
//! master and one solo bounce per stem, measures loudness with `daw::metering`
//! (integrated LUFS + true peak), optionally normalizes to a target LUFS under a
//! true-peak ceiling, bounces PCM16 WAV files via `daw::encode_pcm16_wav` (verified by
//! a bit-exact `daw::decode_pcm16_wav` round trip and a disk read-back), and emits a
//! deterministic JSON cue sheet that maps each stem to a
//! `game_runtime::audio_fx::SpatialAudioEvent` computed by `GameAudioEngine`.
//!
//! Artifacts are written under `<out_dir>/<name>/` and registered in `AssetDb` under
//! `audio://game_bridge/<name>/...` (`AssetKind::Audio` for WAVs, `AssetKind::Generic`
//! for the cue sheet) with dependency edges `master -> stems` and
//! `cue_sheet -> {master, stems}`.
//!
//! The pipeline fails closed: every spec field is validated before any rendering, and
//! nothing is written to disk or registered in the database unless every render,
//! loudness and round-trip check has passed.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use asset_db::{AssetDb, AssetId, AssetKind, sha256_hex};
use daw::{
    BusSend, DawSession, LoudnessReport, MeterError, MidiClip, MidiNote, MixStats, SessionError,
    decode_pcm16_wav, encode_pcm16_wav, measure_pcm16, measure_stereo, normalize_to_lufs,
};
use game_runtime::audio_fx::{GameAudioEngine, GameAudioKind, SpatialAudioEvent};

/// Minimum accepted session sample rate in Hz.
pub const MIN_SAMPLE_RATE: u32 = 22_050;
/// Maximum accepted session sample rate in Hz.
pub const MAX_SAMPLE_RATE: u32 = 96_000;
/// Minimum accepted bounce duration in seconds (one 400 ms loudness block plus margin).
pub const MIN_DURATION_SECS: f64 = 0.5;
/// Maximum accepted bounce duration in seconds.
pub const MAX_DURATION_SECS: f64 = 20.0;
/// Minimum accepted tempo in beats per minute.
pub const MIN_BPM: f64 = 30.0;
/// Maximum accepted tempo in beats per minute.
pub const MAX_BPM: f64 = 300.0;
/// Maximum number of stems in one bridge run.
pub const MAX_STEMS: usize = 12;
/// Quietest accepted normalization target in LUFS.
pub const MIN_TARGET_LUFS: f64 = -36.0;
/// Loudest accepted normalization target in LUFS.
pub const MAX_TARGET_LUFS: f64 = -6.0;
/// Lowest accepted true-peak ceiling in dBTP.
pub const MIN_TRUE_PEAK_CEILING_DBTP: f64 = -12.0;
/// Highest accepted true-peak ceiling in dBTP.
pub const MAX_TRUE_PEAK_CEILING_DBTP: f64 = 0.0;
/// Accepted stem fader range in dB.
pub const MIN_STEM_GAIN_DB: f64 = -40.0;
/// Accepted stem fader range in dB.
pub const MAX_STEM_GAIN_DB: f64 = 12.0;
/// Maximum byte length of the bridge name and each stem name.
pub const MAX_NAME_LEN: usize = 64;
/// Maximum MIDI notes per stem.
pub const MAX_NOTES_PER_STEM: usize = 256;
/// Accepted MIDI resolution range (ticks per beat).
pub const MIN_TICKS_PER_BEAT: u32 = 24;
/// Accepted MIDI resolution range (ticks per beat).
pub const MAX_TICKS_PER_BEAT: u32 = 960;
/// Largest accepted MIDI note start or duration in ticks.
pub const MAX_NOTE_TICKS: u64 = 1 << 32;
/// Lowest accepted tone frequency in Hz.
pub const MIN_TONE_HZ: f64 = 20.0;
/// Highest accepted tone frequency in Hz (further limited to 45% of the sample rate).
pub const MAX_TONE_HZ: f64 = 20_000.0;
/// Largest accepted absolute world coordinate for cue and listener positions.
pub const MAX_WORLD_COORD: f32 = 100_000.0;
/// Largest accepted cue base gain (matches `GameAudioEngine::emit` clamping).
pub const MAX_CUE_BASE_GAIN: f32 = 2.0;
/// Game simulation tick rate used to convert cue ticks to seconds.
pub const GAME_TICK_HZ: u32 = 60;
/// Allowed deviation of the shipped master from the LUFS target (PCM16 quantization).
pub const LUFS_TOLERANCE_LU: f64 = 0.1;
/// Allowed overshoot of the shipped master above the true-peak ceiling (PCM16 quantization).
pub const TRUE_PEAK_TOLERANCE_DB: f64 = 0.1;
/// Cue sheet schema identifier.
pub const CUE_SHEET_SCHEMA: &str = "forge.audio.game_cue_sheet.v1";
/// AssetDb URI scheme prefix for bridge artifacts.
pub const URI_PREFIX: &str = "audio://game_bridge";

const LIMITER_CEILING: f64 = 1.0;
const MAX_BUSES: usize = 4;
const AMBIENCE_BUS_GAIN: f64 = 0.8;
const AMBIENCE_DELAY_SECS: f64 = 0.12;
const AMBIENCE_DELAY_FEEDBACK: f64 = 0.3;
const SFX_AMBIENCE_SEND_GAIN: f64 = 0.25;
const PCM_FADE_SECS: f64 = 0.02;

const WINDOWS_RESERVED: [&str; 22] = [
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

/// Aux bus a stem is routed through before the master bus.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum StemBus {
    Music,
    Sfx,
    Ambience,
}

impl StemBus {
    /// Stable identifier used in the cue sheet and asset metadata.
    pub const fn id(self) -> &'static str {
        match self {
            Self::Music => "music",
            Self::Sfx => "sfx",
            Self::Ambience => "ambience",
        }
    }
}

/// Audio content of one stem.
#[derive(Debug, Clone, PartialEq)]
pub enum StemSource {
    /// MIDI notes rendered by the DAW's polyphonic synth at the session tempo.
    Midi {
        ticks_per_beat: u32,
        notes: Vec<MidiNote>,
    },
    /// A faded sine tone recorded as a PCM audio clip.
    Tone { freq_hz: f64, amplitude: f64 },
    /// Seeded, low-passed noise recorded as a PCM audio clip.
    Noise { seed: u64, amplitude: f64 },
}

impl StemSource {
    /// Stable identifier used in the cue sheet and asset metadata.
    pub const fn id(&self) -> &'static str {
        match self {
            Self::Midi { .. } => "midi",
            Self::Tone { .. } => "tone",
            Self::Noise { .. } => "noise",
        }
    }
}

/// Game-side trigger for a stem: where and when the runtime plays it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StemCue {
    pub kind: GameAudioKind,
    pub world_pos: [f32; 3],
    pub base_gain: f32,
    /// Game tick (at [`GAME_TICK_HZ`]) at which the cue fires; must fall inside the bounce.
    pub trigger_tick: u64,
    pub looped: bool,
}

/// One DAW track bounced to its own stem WAV and mapped to a game cue.
#[derive(Debug, Clone, PartialEq)]
pub struct StemSpec {
    pub name: String,
    pub bus: StemBus,
    pub source: StemSource,
    pub gain_db: f64,
    pub pan: f64,
    pub cue: StemCue,
}

/// Input specification for one bridge run.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioGameBridgeSpec {
    pub name: String,
    pub sample_rate: u32,
    pub duration_secs: f64,
    pub bpm: f64,
    /// Integrated-loudness target for the master; `None` keeps the mix level and only
    /// enforces the true-peak ceiling.
    pub target_lufs: Option<f64>,
    pub max_true_peak_dbtp: f64,
    pub listener_pos: [f32; 3],
    pub listener_right: [f32; 3],
    pub stems: Vec<StemSpec>,
}

impl AudioGameBridgeSpec {
    /// A three-stem demo session (MIDI melody, tone SFX, noise ambience) at 48 kHz.
    pub fn demo(name: &str) -> Self {
        let melody = [60_u8, 64, 67, 72, 67, 64, 62, 65];
        let notes = melody
            .iter()
            .enumerate()
            .map(|(i, &pitch)| MidiNote {
                pitch,
                velocity: 100,
                start_tick: i as u64 * 240,
                duration_ticks: 220,
            })
            .collect();
        Self {
            name: name.to_string(),
            sample_rate: 48_000,
            duration_secs: 2.0,
            bpm: 120.0,
            target_lufs: Some(-16.0),
            max_true_peak_dbtp: -1.0,
            listener_pos: [0.0, 0.0, 0.0],
            listener_right: [1.0, 0.0, 0.0],
            stems: vec![
                StemSpec {
                    name: "theme".to_string(),
                    bus: StemBus::Music,
                    source: StemSource::Midi {
                        ticks_per_beat: 480,
                        notes,
                    },
                    gain_db: 0.0,
                    pan: 0.0,
                    cue: StemCue {
                        kind: GameAudioKind::MissionComplete,
                        world_pos: [0.0, 0.0, 0.0],
                        base_gain: 1.0,
                        trigger_tick: 0,
                        looped: true,
                    },
                },
                StemSpec {
                    name: "pickup".to_string(),
                    bus: StemBus::Sfx,
                    source: StemSource::Tone {
                        freq_hz: 880.0,
                        amplitude: 0.3,
                    },
                    gain_db: -3.0,
                    pan: 0.4,
                    cue: StemCue {
                        kind: GameAudioKind::CrystalPickup,
                        world_pos: [6.0, 0.0, 2.0],
                        base_gain: 1.2,
                        trigger_tick: 30,
                        looped: false,
                    },
                },
                StemSpec {
                    name: "wind".to_string(),
                    bus: StemBus::Ambience,
                    source: StemSource::Noise {
                        seed: 0x5eed_a0d1,
                        amplitude: 0.2,
                    },
                    gain_db: -6.0,
                    pan: -0.3,
                    cue: StemCue {
                        kind: GameAudioKind::Footstep,
                        world_pos: [-4.0, 0.0, -3.0],
                        base_gain: 0.8,
                        trigger_tick: 0,
                        looped: true,
                    },
                },
            ],
        }
    }

    /// Number of frames in the bounce (`round(duration_secs * sample_rate)`).
    pub fn frames(&self) -> usize {
        (self.duration_secs * f64::from(self.sample_rate)).round() as usize
    }

    /// Fail-closed validation of every numeric field, name, stem and cue.
    pub fn validate(&self) -> Result<(), AudioGameBridgeError> {
        validate_path_name("bridge name", &self.name)?;
        if !(MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&self.sample_rate) {
            return Err(invalid(format!(
                "sample_rate {} outside {MIN_SAMPLE_RATE}..={MAX_SAMPLE_RATE} Hz",
                self.sample_rate
            )));
        }
        check_range(
            "duration_secs",
            self.duration_secs,
            MIN_DURATION_SECS,
            MAX_DURATION_SECS,
        )?;
        check_range("bpm", self.bpm, MIN_BPM, MAX_BPM)?;
        if let Some(target) = self.target_lufs {
            check_range("target_lufs", target, MIN_TARGET_LUFS, MAX_TARGET_LUFS)?;
        }
        check_range(
            "max_true_peak_dbtp",
            self.max_true_peak_dbtp,
            MIN_TRUE_PEAK_CEILING_DBTP,
            MAX_TRUE_PEAK_CEILING_DBTP,
        )?;
        check_world_pos("listener_pos", self.listener_pos)?;
        check_world_pos("listener_right", self.listener_right)?;
        let r = self.listener_right;
        if (r[0] * r[0] + r[1] * r[1] + r[2] * r[2]).sqrt() < 1e-3 {
            return Err(invalid("listener_right must be a non-zero direction"));
        }
        if self.stems.is_empty() || self.stems.len() > MAX_STEMS {
            return Err(invalid(format!(
                "stem count {} outside 1..={MAX_STEMS}",
                self.stems.len()
            )));
        }
        let mut seen = BTreeSet::new();
        for stem in &self.stems {
            validate_path_name("stem name", &stem.name)?;
            if !seen.insert(stem.name.to_ascii_lowercase()) {
                return Err(invalid(format!(
                    "duplicate stem name '{}' (names compare case-insensitively)",
                    stem.name
                )));
            }
            self.validate_stem(stem)?;
        }
        Ok(())
    }

    fn validate_stem(&self, stem: &StemSpec) -> Result<(), AudioGameBridgeError> {
        let label = |field: &str| format!("stem '{}' {field}", stem.name);
        check_range(
            &label("gain_db"),
            stem.gain_db,
            MIN_STEM_GAIN_DB,
            MAX_STEM_GAIN_DB,
        )?;
        check_range(&label("pan"), stem.pan, -1.0, 1.0)?;
        match &stem.source {
            StemSource::Midi {
                ticks_per_beat,
                notes,
            } => {
                if !(MIN_TICKS_PER_BEAT..=MAX_TICKS_PER_BEAT).contains(ticks_per_beat) {
                    return Err(invalid(format!(
                        "{} {ticks_per_beat} outside {MIN_TICKS_PER_BEAT}..={MAX_TICKS_PER_BEAT}",
                        label("ticks_per_beat")
                    )));
                }
                if notes.is_empty() || notes.len() > MAX_NOTES_PER_STEM {
                    return Err(invalid(format!(
                        "{} {} outside 1..={MAX_NOTES_PER_STEM}",
                        label("note count"),
                        notes.len()
                    )));
                }
                let ticks_per_sec = f64::from(*ticks_per_beat) * self.bpm / 60.0;
                for (i, n) in notes.iter().enumerate() {
                    if n.pitch > 127 || n.velocity == 0 || n.velocity > 127 {
                        return Err(invalid(format!(
                            "{} pitch/velocity out of MIDI range",
                            label(&format!("note {i}"))
                        )));
                    }
                    if n.duration_ticks == 0
                        || n.duration_ticks > MAX_NOTE_TICKS
                        || n.start_tick > MAX_NOTE_TICKS
                    {
                        return Err(invalid(format!(
                            "{} start/duration ticks outside 0..={MAX_NOTE_TICKS} (duration > 0)",
                            label(&format!("note {i}"))
                        )));
                    }
                    if n.start_tick as f64 / ticks_per_sec >= self.duration_secs {
                        return Err(invalid(format!(
                            "{} starts after the end of the bounce",
                            label(&format!("note {i}"))
                        )));
                    }
                }
            }
            StemSource::Tone { freq_hz, amplitude } => {
                let nyquist_cap = (f64::from(self.sample_rate) * 0.45).min(MAX_TONE_HZ);
                check_range(&label("freq_hz"), *freq_hz, MIN_TONE_HZ, nyquist_cap)?;
                check_amplitude(&label("amplitude"), *amplitude)?;
            }
            StemSource::Noise { amplitude, .. } => {
                check_amplitude(&label("amplitude"), *amplitude)?;
            }
        }
        check_world_pos(&label("cue world_pos"), stem.cue.world_pos)?;
        let g = stem.cue.base_gain;
        if !g.is_finite() || !(0.0..=MAX_CUE_BASE_GAIN).contains(&g) {
            return Err(invalid(format!(
                "{} {g} outside 0..={MAX_CUE_BASE_GAIN}",
                label("cue base_gain")
            )));
        }
        let max_tick = (self.duration_secs * f64::from(GAME_TICK_HZ)).floor() as u64;
        if stem.cue.trigger_tick > max_tick {
            return Err(invalid(format!(
                "{} {} after the bounce end (max {max_tick})",
                label("cue trigger_tick"),
                stem.cue.trigger_tick
            )));
        }
        Ok(())
    }
}

/// Errors raised by [`run_audio_game_bridge`].
#[derive(Debug, Clone, PartialEq)]
pub enum AudioGameBridgeError {
    /// The spec failed validation; nothing was rendered.
    InvalidSpec(String),
    /// The DAW session rejected the routing or mixdown.
    Session(SessionError),
    /// Loudness metering or normalization failed.
    Meter(MeterError),
    /// The named buffer (master or a stem) measured silent.
    Silent(String),
    /// The shipped master violated the LUFS target or true-peak ceiling.
    LoudnessOutOfBounds(String),
    /// A WAV failed decode, bit-exact comparison or disk read-back.
    RoundTrip(String),
    /// Writing artifacts failed.
    Io(String),
    /// Registering artifacts in `AssetDb` failed.
    AssetDb(String),
}

impl fmt::Display for AudioGameBridgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSpec(m) => write!(f, "invalid audio/game bridge spec: {m}"),
            Self::Session(e) => write!(f, "DAW session error: {e}"),
            Self::Meter(e) => write!(f, "loudness meter error: {e}"),
            Self::Silent(what) => write!(f, "{what} rendered silent"),
            Self::LoudnessOutOfBounds(m) => write!(f, "loudness out of bounds: {m}"),
            Self::RoundTrip(m) => write!(f, "WAV round trip failed: {m}"),
            Self::Io(m) => write!(f, "I/O error: {m}"),
            Self::AssetDb(m) => write!(f, "AssetDb error: {m}"),
        }
    }
}

impl std::error::Error for AudioGameBridgeError {}

impl From<SessionError> for AudioGameBridgeError {
    fn from(e: SessionError) -> Self {
        Self::Session(e)
    }
}

impl From<MeterError> for AudioGameBridgeError {
    fn from(e: MeterError) -> Self {
        Self::Meter(e)
    }
}

/// A bounced PCM16 stereo WAV file registered in `AssetDb`.
#[derive(Debug, Clone, PartialEq)]
pub struct WavArtifact {
    pub uri: String,
    /// Path relative to `<out_dir>/<name>/`, using `/` separators.
    pub relative_path: String,
    pub path: PathBuf,
    pub asset_id: AssetId,
    pub sha256: String,
    pub byte_len: usize,
    pub frames: usize,
    /// Loudness of the decoded (shipped) PCM16 samples.
    pub loudness: LoudnessReport,
}

/// A stem WAV plus the game cue it maps to.
#[derive(Debug, Clone, PartialEq)]
pub struct StemArtifact {
    pub name: String,
    pub bus: StemBus,
    pub source: &'static str,
    pub wav: WavArtifact,
    pub cue: SpatialAudioEvent,
    pub looped: bool,
}

/// The JSON cue sheet registered in `AssetDb`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CueSheetArtifact {
    pub uri: String,
    pub relative_path: String,
    pub path: PathBuf,
    pub asset_id: AssetId,
    pub sha256: String,
    pub byte_len: usize,
    pub json: String,
}

/// Full result of one bridge run.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioGameBridgeReport {
    pub name: String,
    pub sample_rate: u32,
    pub frames: usize,
    pub duration_secs: f64,
    pub bpm: f64,
    pub target_lufs: Option<f64>,
    pub max_true_peak_dbtp: f64,
    /// Master loudness straight out of the mixdown, before any gain.
    pub pre_normalization: LoudnessReport,
    /// Gain applied to the master and every stem, in dB.
    pub applied_gain_db: f64,
    /// `true` when the true-peak ceiling reduced the gain below what the LUFS target needed.
    pub limited_by_true_peak: bool,
    pub mix_stats: MixStats,
    pub master: WavArtifact,
    pub stems: Vec<StemArtifact>,
    pub cue_sheet: CueSheetArtifact,
}

/// Root directory of a run's artifacts: `<out_dir>/<name>`.
pub fn bridge_dir(out_dir: &Path, name: &str) -> PathBuf {
    out_dir.join(name)
}

/// AssetDb URI prefix of a run: `audio://game_bridge/<name>`.
pub fn bridge_uri_prefix(name: &str) -> String {
    format!("{URI_PREFIX}/{name}")
}

/// Stable identifier of a game audio kind used in the cue sheet.
pub const fn game_audio_kind_id(kind: GameAudioKind) -> &'static str {
    match kind {
        GameAudioKind::CrystalPickup => "crystal_pickup",
        GameAudioKind::PlayerJump => "player_jump",
        GameAudioKind::DroneAlert => "drone_alert",
        GameAudioKind::DamageHit => "damage_hit",
        GameAudioKind::Footstep => "footstep",
        GameAudioKind::MissionComplete => "mission_complete",
    }
}

fn invalid(msg: impl Into<String>) -> AudioGameBridgeError {
    AudioGameBridgeError::InvalidSpec(msg.into())
}

fn check_range(what: &str, v: f64, lo: f64, hi: f64) -> Result<(), AudioGameBridgeError> {
    if !v.is_finite() || v < lo || v > hi {
        return Err(invalid(format!("{what} {v} outside {lo}..={hi}")));
    }
    Ok(())
}

fn check_amplitude(what: &str, v: f64) -> Result<(), AudioGameBridgeError> {
    if !v.is_finite() || v <= 0.0 || v > 1.0 {
        return Err(invalid(format!("{what} {v} outside (0, 1]")));
    }
    Ok(())
}

fn check_world_pos(what: &str, p: [f32; 3]) -> Result<(), AudioGameBridgeError> {
    if p.iter()
        .any(|c| !c.is_finite() || c.abs() > MAX_WORLD_COORD)
    {
        return Err(invalid(format!(
            "{what} must be finite with |component| <= {MAX_WORLD_COORD}"
        )));
    }
    Ok(())
}

/// Accepts a single portable path component: ASCII letters, digits, `_`, `-` and `.`,
/// not starting or ending with `.`, without `..`, and not a Windows device name.
fn validate_path_name(what: &str, s: &str) -> Result<(), AudioGameBridgeError> {
    if s.is_empty() || s.len() > MAX_NAME_LEN {
        return Err(invalid(format!("{what} must be 1..={MAX_NAME_LEN} bytes")));
    }
    if !s
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    {
        return Err(invalid(format!(
            "{what} {s:?} may only use ASCII letters, digits, '_', '-' and '.'"
        )));
    }
    if s.starts_with('.') || s.ends_with('.') || s.contains("..") {
        return Err(invalid(format!(
            "{what} {s:?} may not start or end with '.' or contain '..'"
        )));
    }
    let stem = s.split('.').next().unwrap_or(s).to_ascii_lowercase();
    if WINDOWS_RESERVED.contains(&stem.as_str()) {
        return Err(invalid(format!("{what} {s:?} is a reserved device name")));
    }
    Ok(())
}

fn db_to_gain(db: f64) -> f64 {
    10f64.powf(db / 20.0)
}

/// Linear fade-in/out envelope over `PCM_FADE_SECS` at each end.
fn fade_env(i: usize, frames: usize, fade: usize) -> f64 {
    let fade = fade.max(1);
    let head = i as f64 / fade as f64;
    let tail = (frames - i) as f64 / fade as f64;
    head.min(tail).min(1.0)
}

fn render_pcm_source(source: &StemSource, frames: usize, sample_rate: u32) -> Vec<[f64; 2]> {
    let sr = f64::from(sample_rate);
    let fade = (sr * PCM_FADE_SECS) as usize;
    match *source {
        StemSource::Tone { freq_hz, amplitude } => (0..frames)
            .map(|i| {
                let t = i as f64 / sr;
                let s = (std::f64::consts::TAU * freq_hz * t).sin()
                    * amplitude
                    * fade_env(i, frames, fade);
                [s, s]
            })
            .collect(),
        StemSource::Noise { seed, amplitude } => {
            // xorshift64* with a one-pole low-pass per channel; seed 0 is remapped.
            let mut state = if seed == 0 {
                0x9e37_79b9_7f4a_7c15
            } else {
                seed
            };
            let mut next = || {
                state ^= state >> 12;
                state ^= state << 25;
                state ^= state >> 27;
                let r = state.wrapping_mul(0x2545_f491_4f6c_dd1d);
                (r >> 11) as f64 / (1u64 << 53) as f64 * 2.0 - 1.0
            };
            let alpha = 0.15;
            let mut lp = [0.0_f64; 2];
            (0..frames)
                .map(|i| {
                    let env = amplitude * fade_env(i, frames, fade);
                    lp[0] += alpha * (next() - lp[0]);
                    lp[1] += alpha * (next() - lp[1]);
                    // The low-pass shrinks noise RMS; restore roughly unit scale.
                    [lp[0] * 2.5 * env, lp[1] * 2.5 * env]
                })
                .collect()
        }
        StemSource::Midi { .. } => vec![[0.0; 2]; frames],
    }
}

/// Builds the routed DAW session; track ids follow stem order.
fn build_session(
    spec: &AudioGameBridgeSpec,
    frames: usize,
) -> Result<(DawSession, Vec<usize>), AudioGameBridgeError> {
    let mut session = DawSession::new(
        spec.sample_rate,
        spec.stems.len(),
        MAX_BUSES,
        LIMITER_CEILING,
    );
    let music_bus = session.add_bus("Music", 1.0, 0, 0.0)?;
    let sfx_bus = session.add_bus("Sfx", 1.0, 0, 0.0)?;
    let delay = (AMBIENCE_DELAY_SECS * f64::from(spec.sample_rate)).round() as usize;
    let ambience_bus = session.add_bus(
        "Ambience",
        AMBIENCE_BUS_GAIN,
        delay,
        AMBIENCE_DELAY_FEEDBACK,
    )?;
    let bus_id = |b: StemBus| match b {
        StemBus::Music => music_bus,
        StemBus::Sfx => sfx_bus,
        StemBus::Ambience => ambience_bus,
    };

    let mut track_ids = Vec::with_capacity(spec.stems.len());
    for stem in &spec.stems {
        let id = session.add_track(&stem.name)?;
        if stem.bus == StemBus::Sfx {
            session.add_send(
                id,
                BusSend {
                    target_bus: ambience_bus,
                    gain: SFX_AMBIENCE_SEND_GAIN,
                    pre_fader: false,
                },
            )?;
        }
        let track = session
            .tracks
            .get_mut(&id)
            .ok_or(SessionError::MissingTrack(id))?;
        track.output_bus = bus_id(stem.bus);
        track.pan = stem.pan;
        track.gain_lane = daw::AutomationLane::new(db_to_gain(stem.gain_db));
        match &stem.source {
            StemSource::Midi {
                ticks_per_beat,
                notes,
            } => {
                let mut clip = MidiClip::new(*ticks_per_beat);
                for n in notes {
                    clip.add_note(*n).map_err(|e| {
                        invalid(format!("stem '{}' MIDI note rejected: {e}", stem.name))
                    })?;
                }
                track.midi_clip = Some(clip);
            }
            pcm => track.audio_clip = render_pcm_source(pcm, frames, spec.sample_rate),
        }
        track_ids.push(id);
    }
    Ok((session, track_ids))
}

fn solo_mixdown(
    session: &mut DawSession,
    track_id: usize,
    frames: usize,
    bpm: f64,
) -> Result<Vec<[f64; 2]>, AudioGameBridgeError> {
    session
        .tracks
        .get_mut(&track_id)
        .ok_or(SessionError::MissingTrack(track_id))?
        .solo = true;
    let result = session.mixdown_stereo(frames, bpm);
    if let Some(t) = session.tracks.get_mut(&track_id) {
        t.solo = false;
    }
    Ok(result?.0)
}

fn quantize_pcm16(samples: &[[f64; 2]]) -> Vec<[i16; 2]> {
    let q = |x: f64| (x.clamp(-1.0, 1.0) * 32767.0).round() as i16;
    samples.iter().map(|s| [q(s[0]), q(s[1])]).collect()
}

struct EncodedWav {
    bytes: Vec<u8>,
    loudness: LoudnessReport,
}

/// Encodes, decodes and checks a bit-exact round trip, then measures the shipped PCM.
fn encode_verified(
    what: &str,
    samples: &[[f64; 2]],
    sample_rate: u32,
) -> Result<EncodedWav, AudioGameBridgeError> {
    let bytes = encode_pcm16_wav(sample_rate, samples);
    let (sr, pcm) = decode_pcm16_wav(&bytes)
        .map_err(|e| AudioGameBridgeError::RoundTrip(format!("{what}: {e}")))?;
    if sr != sample_rate {
        return Err(AudioGameBridgeError::RoundTrip(format!(
            "{what}: decoded sample rate {sr} != {sample_rate}"
        )));
    }
    if pcm.len() != samples.len() || pcm != quantize_pcm16(samples) {
        return Err(AudioGameBridgeError::RoundTrip(format!(
            "{what}: decoded PCM differs from the bounced samples"
        )));
    }
    let loudness = measure_pcm16(&pcm, sample_rate)?;
    Ok(EncodedWav { bytes, loudness })
}

fn apply_gain(samples: &[[f64; 2]], gain: f64) -> Vec<[f64; 2]> {
    samples.iter().map(|s| [s[0] * gain, s[1] * gain]).collect()
}

/// Formats a float for JSON with fixed precision; non-finite values become `null` and
/// negative zero is printed without a sign.
fn jnum(v: f64, prec: usize) -> String {
    if !v.is_finite() {
        return "null".to_string();
    }
    let s = format!("{v:.prec$}");
    if s.starts_with('-') && s[1..].bytes().all(|b| b == b'0' || b == b'.') {
        s[1..].to_string()
    } else {
        s
    }
}

fn jvec3(p: [f32; 3]) -> String {
    format!(
        "[{}, {}, {}]",
        jnum(f64::from(p[0]), 4),
        jnum(f64::from(p[1]), 4),
        jnum(f64::from(p[2]), 4)
    )
}

fn loudness_json(l: &LoudnessReport) -> String {
    format!(
        "{{\"integrated_lufs\": {}, \"true_peak_dbtp\": {}, \"sample_peak_dbfs\": {}, \"rms_dbfs\": {}, \"loudness_range_lu\": {}, \"clipped_samples\": {}}}",
        jnum(l.integrated_lufs, 3),
        jnum(l.true_peak_dbtp, 3),
        jnum(l.sample_peak_dbfs, 3),
        jnum(l.rms_dbfs, 3),
        jnum(l.loudness_range_lu, 3),
        l.clipped_samples
    )
}

struct CueSheetInput<'a> {
    spec: &'a AudioGameBridgeSpec,
    frames: usize,
    applied_gain_db: f64,
    limited_by_true_peak: bool,
    master_sha: &'a str,
    master_bytes: usize,
    master_loudness: &'a LoudnessReport,
    stems: &'a [(String, usize, LoudnessReport, SpatialAudioEvent)],
}

fn cue_sheet_json(input: &CueSheetInput<'_>) -> String {
    let spec = input.spec;
    let mut j = String::new();
    let _ = writeln!(j, "{{");
    let _ = writeln!(j, "  \"schema\": \"{CUE_SHEET_SCHEMA}\",");
    let _ = writeln!(j, "  \"name\": \"{}\",", spec.name);
    let _ = writeln!(j, "  \"sample_rate\": {},", spec.sample_rate);
    let _ = writeln!(j, "  \"frames\": {},", input.frames);
    let _ = writeln!(j, "  \"duration_secs\": {},", jnum(spec.duration_secs, 6));
    let _ = writeln!(j, "  \"bpm\": {},", jnum(spec.bpm, 3));
    let _ = writeln!(j, "  \"game_tick_hz\": {GAME_TICK_HZ},");
    let target = spec
        .target_lufs
        .map_or_else(|| "null".to_string(), |t| jnum(t, 3));
    let _ = writeln!(
        j,
        "  \"loudness_policy\": {{\"target_lufs\": {target}, \"max_true_peak_dbtp\": {}, \"applied_gain_db\": {}, \"limited_by_true_peak\": {}}},",
        jnum(spec.max_true_peak_dbtp, 3),
        jnum(input.applied_gain_db, 4),
        input.limited_by_true_peak
    );
    let _ = writeln!(
        j,
        "  \"listener\": {{\"pos\": {}, \"right\": {}}},",
        jvec3(spec.listener_pos),
        jvec3(spec.listener_right)
    );
    let _ = writeln!(
        j,
        "  \"master\": {{\"file\": \"master.wav\", \"sha256\": \"{}\", \"bytes\": {}, \"loudness\": {}}},",
        input.master_sha,
        input.master_bytes,
        loudness_json(input.master_loudness)
    );
    let _ = writeln!(j, "  \"cues\": [");
    for (i, ((sha, bytes, loud, ev), stem)) in input.stems.iter().zip(&spec.stems).enumerate() {
        let comma = if i + 1 < spec.stems.len() { "," } else { "" };
        let _ = writeln!(
            j,
            "    {{\"stem\": \"{}\", \"file\": \"stems/{}.wav\", \"sha256\": \"{sha}\", \"bytes\": {bytes}, \"bus\": \"{}\", \"source\": \"{}\", \"kind\": \"{}\", \"tick\": {}, \"start_secs\": {}, \"looped\": {}, \"world_pos\": {}, \"gain\": {}, \"pan\": {}, \"freq_hz\": {}, \"loudness\": {}}}{comma}",
            stem.name,
            stem.name,
            stem.bus.id(),
            stem.source.id(),
            game_audio_kind_id(ev.kind),
            ev.tick,
            jnum(ev.tick as f64 / f64::from(GAME_TICK_HZ), 6),
            stem.cue.looped,
            jvec3(ev.world_pos),
            jnum(f64::from(ev.gain), 6),
            jnum(f64::from(ev.pan), 6),
            jnum(f64::from(ev.freq_hz), 3),
            loudness_json(loud)
        );
    }
    let _ = writeln!(j, "  ]");
    let _ = writeln!(j, "}}");
    j
}

/// Rejects `path` if it is a symlink or exists as anything other than a directory.
/// A missing path is accepted (it will be created).
fn check_dir_target(path: &Path) -> Result<(), AudioGameBridgeError> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => Err(AudioGameBridgeError::Io(format!(
            "refusing symlinked directory {}",
            path.display()
        ))),
        Ok(m) if !m.is_dir() => Err(AudioGameBridgeError::Io(format!(
            "{} exists and is not a directory",
            path.display()
        ))),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(AudioGameBridgeError::Io(format!(
            "stat {}: {e}",
            path.display()
        ))),
    }
}

/// Rejects `path` if it is a symlink or exists as anything other than a regular file.
/// A missing path is accepted (it will be created).
fn check_file_target(path: &Path) -> Result<(), AudioGameBridgeError> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => Err(AudioGameBridgeError::Io(format!(
            "refusing symlinked output file {}",
            path.display()
        ))),
        Ok(m) if !m.is_file() => Err(AudioGameBridgeError::Io(format!(
            "{} exists and is not a regular file",
            path.display()
        ))),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(AudioGameBridgeError::Io(format!(
            "stat {}: {e}",
            path.display()
        ))),
    }
}

/// Validates the whole output tree (`out_dir`, `<out_dir>/<name>`, `stems/` and every
/// artifact file) before anything is created or written.
fn check_output_tree(dirs: &[&Path], files: &[&Path]) -> Result<(), AudioGameBridgeError> {
    for d in dirs {
        check_dir_target(d)?;
    }
    for f in files {
        check_file_target(f)?;
    }
    Ok(())
}

/// Fails if adding the bridge's dependency edges (each `(dependent, depends_on)` URI
/// pair) would close a cycle through edges already in `db`. Read-only, so it runs
/// before any upsert and `add_dependency` cannot fail after partial registration.
///
/// New edges only point down the rank order cue > master > stems, so a cycle needs an
/// existing path from a lower-ranked target back up to a higher-ranked one; that is
/// exactly an existing dependent relation checked here for every new pair.
fn check_no_reverse_dependencies(
    db: &AssetDb,
    edges: &[(&str, &str)],
) -> Result<(), AudioGameBridgeError> {
    for &(from, to) in edges {
        if from == to {
            return Err(AudioGameBridgeError::AssetDb(format!(
                "self dependency on {from}"
            )));
        }
        let (Some(from_rec), Some(to_rec)) = (db.get_by_uri(from), db.get_by_uri(to)) else {
            // A URI not yet in the db has no edges, so it cannot close a cycle.
            continue;
        };
        if db.transitive_dependents(from_rec.id).contains(&to_rec.id) {
            return Err(AudioGameBridgeError::AssetDb(format!(
                "existing dependency {to} -> {from} would form a cycle with {from} -> {to}"
            )));
        }
    }
    Ok(())
}

fn write_and_verify(path: &Path, bytes: &[u8]) -> Result<(), AudioGameBridgeError> {
    check_file_target(path)?;
    fs::write(path, bytes)
        .map_err(|e| AudioGameBridgeError::Io(format!("write {}: {e}", path.display())))?;
    let back = fs::read(path)
        .map_err(|e| AudioGameBridgeError::Io(format!("read back {}: {e}", path.display())))?;
    if back != bytes {
        return Err(AudioGameBridgeError::RoundTrip(format!(
            "{} read back differs from written bytes",
            path.display()
        )));
    }
    Ok(())
}

/// Runs the full DAW -> loudness -> WAV -> game cue sheet -> AssetDb pipeline.
///
/// Writes `master.wav`, `stems/<stem>.wav` and `cue_sheet.json` under
/// `<out_dir>/<spec.name>/` and registers them in `db`. Fails closed: on any error
/// nothing is registered, and no file is written unless rendering and verification of
/// every buffer has succeeded.
pub fn run_audio_game_bridge(
    spec: &AudioGameBridgeSpec,
    out_dir: &Path,
    db: &mut AssetDb,
) -> Result<AudioGameBridgeReport, AudioGameBridgeError> {
    spec.validate()?;
    let frames = spec.frames();
    let sr = spec.sample_rate;

    // 1. Render master and solo stems through the routed session.
    let (mut session, track_ids) = build_session(spec, frames)?;
    let (master_raw, mix_stats) = session.mixdown_stereo(frames, spec.bpm)?;
    let mut stems_raw = Vec::with_capacity(track_ids.len());
    for &id in &track_ids {
        stems_raw.push(solo_mixdown(&mut session, id, frames, spec.bpm)?);
    }

    // 2. Measure and normalize.
    let pre = measure_stereo(&master_raw, sr)?;
    if !pre.integrated_lufs.is_finite() || pre.true_peak <= 0.0 {
        return Err(AudioGameBridgeError::Silent("master mix".to_string()));
    }
    for (stem, raw) in spec.stems.iter().zip(&stems_raw) {
        let r = measure_stereo(raw, sr)?;
        if !r.integrated_lufs.is_finite() {
            return Err(AudioGameBridgeError::Silent(format!(
                "stem '{}'",
                stem.name
            )));
        }
    }
    let ceiling = spec.max_true_peak_dbtp;
    let (master, applied_gain_db, limited_by_true_peak) = match spec.target_lufs {
        Some(target) => {
            let (out, gain_db) = normalize_to_lufs(&master_raw, sr, target, Some(ceiling))?;
            let wanted = target - pre.integrated_lufs;
            (out, gain_db, gain_db < wanted - 1e-9)
        }
        None => {
            let gain_db = (ceiling - pre.true_peak_dbtp).min(0.0);
            (
                apply_gain(&master_raw, db_to_gain(gain_db)),
                gain_db,
                gain_db < 0.0,
            )
        }
    };
    if !applied_gain_db.is_finite() {
        return Err(AudioGameBridgeError::LoudnessOutOfBounds(
            "normalization gain is not finite".to_string(),
        ));
    }
    let gain = db_to_gain(applied_gain_db);
    let stems: Vec<Vec<[f64; 2]>> = stems_raw.iter().map(|s| apply_gain(s, gain)).collect();

    // 3. Encode + round-trip verify every WAV, then check loudness bounds on shipped PCM.
    let master_wav = encode_verified("master.wav", &master, sr)?;
    let ml = &master_wav.loudness;
    if ml.true_peak_dbtp > ceiling + TRUE_PEAK_TOLERANCE_DB {
        return Err(AudioGameBridgeError::LoudnessOutOfBounds(format!(
            "master true peak {:.3} dBTP exceeds ceiling {ceiling:.3} dBTP",
            ml.true_peak_dbtp
        )));
    }
    if let Some(target) = spec.target_lufs {
        let lufs = ml.integrated_lufs;
        let ok = if limited_by_true_peak {
            lufs <= target + LUFS_TOLERANCE_LU
        } else {
            (lufs - target).abs() <= LUFS_TOLERANCE_LU
        };
        if !lufs.is_finite() || !ok {
            return Err(AudioGameBridgeError::LoudnessOutOfBounds(format!(
                "master integrated loudness {lufs:.3} LUFS misses target {target:.3} LUFS"
            )));
        }
    }
    let mut stem_wavs = Vec::with_capacity(stems.len());
    for (stem, samples) in spec.stems.iter().zip(&stems) {
        stem_wavs.push(encode_verified(
            &format!("stems/{}.wav", stem.name),
            samples,
            sr,
        )?);
    }

    // 4. Map stems to game spatial audio events.
    let mut engine = GameAudioEngine::new();
    engine.set_listener(spec.listener_pos, spec.listener_right);
    let events: Vec<SpatialAudioEvent> = spec
        .stems
        .iter()
        .map(|s| {
            engine.emit(
                s.cue.trigger_tick,
                s.cue.kind,
                s.cue.world_pos,
                s.cue.base_gain,
            )
        })
        .collect();
    if let Some(bad) = events
        .iter()
        .zip(&spec.stems)
        .find(|(e, _)| !e.gain.is_finite() || !e.pan.is_finite())
    {
        return Err(invalid(format!(
            "stem '{}' cue produced non-finite spatial gain/pan",
            bad.1.name
        )));
    }

    let master_sha = sha256_hex(&master_wav.bytes);
    let stem_rows: Vec<(String, usize, LoudnessReport, SpatialAudioEvent)> = stem_wavs
        .iter()
        .zip(&events)
        .map(|(w, e)| (sha256_hex(&w.bytes), w.bytes.len(), w.loudness, *e))
        .collect();
    let cue_json = cue_sheet_json(&CueSheetInput {
        spec,
        frames,
        applied_gain_db,
        limited_by_true_peak,
        master_sha: &master_sha,
        master_bytes: master_wav.bytes.len(),
        master_loudness: &master_wav.loudness,
        stems: &stem_rows,
    });

    // 5. Pre-check AssetDb dependency edges so registration cannot fail half-way.
    let prefix = bridge_uri_prefix(&spec.name);
    let master_uri = format!("{prefix}/master.wav");
    let cue_uri = format!("{prefix}/cue_sheet.json");
    let stem_uris: Vec<String> = spec
        .stems
        .iter()
        .map(|s| format!("{prefix}/stems/{}.wav", s.name))
        .collect();
    let mut planned_edges: Vec<(&str, &str)> = Vec::with_capacity(2 * stem_uris.len() + 1);
    for u in &stem_uris {
        planned_edges.push((&master_uri, u));
        planned_edges.push((&cue_uri, u));
    }
    planned_edges.push((&cue_uri, &master_uri));
    check_no_reverse_dependencies(db, &planned_edges)?;

    // 6. Validate the output tree (no symlinks, no non-regular targets), then write.
    let root = bridge_dir(out_dir, &spec.name);
    let stems_dir = root.join("stems");
    let master_path = root.join("master.wav");
    let cue_path = root.join("cue_sheet.json");
    let stem_paths: Vec<PathBuf> = spec
        .stems
        .iter()
        .map(|s| stems_dir.join(format!("{}.wav", s.name)))
        .collect();
    let dirs = [out_dir, root.as_path(), stems_dir.as_path()];
    let mut files: Vec<&Path> = vec![master_path.as_path(), cue_path.as_path()];
    files.extend(stem_paths.iter().map(PathBuf::as_path));
    check_output_tree(&dirs, &files)?;
    for (i, d) in dirs.iter().enumerate() {
        if fs::symlink_metadata(d).is_err() {
            // `out_dir` may need missing ancestors; the run's own subdirectories are
            // created one level at a time so nothing outside the checked tree appears.
            let made = if i == 0 {
                fs::create_dir_all(d)
            } else {
                fs::create_dir(d)
            };
            made.map_err(|e| AudioGameBridgeError::Io(format!("create {}: {e}", d.display())))?;
        }
    }
    // Re-check after creation so a directory swapped for a symlink in between is caught.
    check_output_tree(&dirs, &files)?;
    write_and_verify(&master_path, &master_wav.bytes)?;
    for (p, wav) in stem_paths.iter().zip(&stem_wavs) {
        write_and_verify(p, &wav.bytes)?;
    }
    write_and_verify(&cue_path, cue_json.as_bytes())?;

    // 7. Register in AssetDb with dependency edges.
    let base_meta = |format: &str, sha: &str| {
        let mut m = BTreeMap::new();
        m.insert("format".to_string(), format.to_string());
        m.insert("bridge".to_string(), spec.name.clone());
        m.insert("sha256".to_string(), sha.to_string());
        m
    };
    let wav_meta = |sha: &str, l: &LoudnessReport| {
        let mut m = base_meta("wav", sha);
        m.insert("encoding".to_string(), "pcm16_stereo".to_string());
        m.insert("sample_rate".to_string(), sr.to_string());
        m.insert("frames".to_string(), frames.to_string());
        m.insert("integrated_lufs".to_string(), jnum(l.integrated_lufs, 3));
        m.insert("true_peak_dbtp".to_string(), jnum(l.true_peak_dbtp, 3));
        m
    };

    let mut stem_artifacts = Vec::with_capacity(spec.stems.len());
    for (i, stem) in spec.stems.iter().enumerate() {
        let (sha, byte_len, loudness, event) = stem_rows[i].clone();
        let relative_path = format!("stems/{}.wav", stem.name);
        let uri = stem_uris[i].clone();
        let mut meta = wav_meta(&sha, &loudness);
        meta.insert("role".to_string(), "stem".to_string());
        meta.insert("stem".to_string(), stem.name.clone());
        meta.insert("bus".to_string(), stem.bus.id().to_string());
        meta.insert("source".to_string(), stem.source.id().to_string());
        meta.insert(
            "cue_kind".to_string(),
            game_audio_kind_id(event.kind).to_string(),
        );
        let asset_id = db.upsert(
            uri.clone(),
            AssetKind::Audio,
            stem_wavs[i].bytes.clone(),
            meta,
        );
        stem_artifacts.push(StemArtifact {
            name: stem.name.clone(),
            bus: stem.bus,
            source: stem.source.id(),
            wav: WavArtifact {
                uri,
                relative_path,
                path: stem_paths[i].clone(),
                asset_id,
                sha256: sha,
                byte_len,
                frames,
                loudness,
            },
            cue: event,
            looped: stem.cue.looped,
        });
    }

    let mut master_meta = wav_meta(&master_sha, &master_wav.loudness);
    master_meta.insert("role".to_string(), "master".to_string());
    master_meta.insert("applied_gain_db".to_string(), jnum(applied_gain_db, 4));
    let master_len = master_wav.bytes.len();
    let master_id = db.upsert(
        master_uri.clone(),
        AssetKind::Audio,
        master_wav.bytes,
        master_meta,
    );

    let cue_sha = sha256_hex(cue_json.as_bytes());
    let mut cue_meta = base_meta("json", &cue_sha);
    cue_meta.insert("schema".to_string(), CUE_SHEET_SCHEMA.to_string());
    cue_meta.insert("cue_count".to_string(), spec.stems.len().to_string());
    let cue_id = db.upsert(
        cue_uri.clone(),
        AssetKind::Generic,
        cue_json.clone().into_bytes(),
        cue_meta,
    );

    let link = |db: &mut AssetDb, from: AssetId, to: AssetId| {
        db.add_dependency(from, to)
            .map_err(|e| AudioGameBridgeError::AssetDb(format!("link {from:?} -> {to:?}: {e}")))
    };
    for s in &stem_artifacts {
        link(db, master_id, s.wav.asset_id)?;
        link(db, cue_id, s.wav.asset_id)?;
    }
    link(db, cue_id, master_id)?;

    Ok(AudioGameBridgeReport {
        name: spec.name.clone(),
        sample_rate: sr,
        frames,
        duration_secs: spec.duration_secs,
        bpm: spec.bpm,
        target_lufs: spec.target_lufs,
        max_true_peak_dbtp: ceiling,
        pre_normalization: pre,
        applied_gain_db,
        limited_by_true_peak,
        mix_stats,
        master: WavArtifact {
            uri: master_uri,
            relative_path: "master.wav".to_string(),
            path: master_path,
            asset_id: master_id,
            sha256: master_sha,
            byte_len: master_len,
            frames,
            loudness: master_wav.loudness,
        },
        stems: stem_artifacts,
        cue_sheet: CueSheetArtifact {
            uri: cue_uri,
            relative_path: "cue_sheet.json".to_string(),
            path: cue_path,
            asset_id: cue_id,
            sha256: cue_sha,
            byte_len: cue_json.len(),
            json: cue_json,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_names_reject_traversal_and_devices() {
        for bad in [
            "", "..", "a/b", "a\\b", ".hidden", "trail.", "a..b", "CON", "nul.wav", "lpt1", "é",
            "a b", "x\n",
        ] {
            assert!(validate_path_name("n", bad).is_err(), "{bad:?} accepted");
        }
        for good in ["theme", "Stem_01", "a-b.c", "console"] {
            assert!(validate_path_name("n", good).is_ok(), "{good:?} rejected");
        }
        assert!(validate_path_name("n", &"a".repeat(MAX_NAME_LEN + 1)).is_err());
    }

    #[test]
    fn jnum_is_stable() {
        assert_eq!(jnum(f64::NEG_INFINITY, 3), "null");
        assert_eq!(jnum(f64::NAN, 3), "null");
        assert_eq!(jnum(-0.00001, 3), "0.000");
        assert_eq!(jnum(-1.25, 2), "-1.25");
    }

    #[test]
    fn noise_and_tone_are_deterministic_and_bounded() {
        let a = render_pcm_source(
            &StemSource::Noise {
                seed: 7,
                amplitude: 1.0,
            },
            4800,
            48_000,
        );
        let b = render_pcm_source(
            &StemSource::Noise {
                seed: 7,
                amplitude: 1.0,
            },
            4800,
            48_000,
        );
        let c = render_pcm_source(
            &StemSource::Noise {
                seed: 8,
                amplitude: 1.0,
            },
            4800,
            48_000,
        );
        assert_eq!(a, b);
        assert_ne!(a, c);
        let t = render_pcm_source(
            &StemSource::Tone {
                freq_hz: 440.0,
                amplitude: 0.5,
            },
            4800,
            48_000,
        );
        assert!(t.iter().flatten().all(|s| s.abs() <= 0.5 + 1e-12));
        assert_eq!(t[0], [0.0, 0.0]);
    }
}
