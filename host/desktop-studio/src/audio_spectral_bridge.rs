//! Audio DSP Spectral Mastering & Diagnostics Bridge.
//!
//! Synthesizes a deterministic stereo multi-tone / noise test signal, routes it
//! through an `audio_dsp` mastering chain (`EqChain` -> optional `Compressor` ->
//! lookahead brick-wall `Limiter`), enforces optional 4× oversampled true-peak
//! ceiling trimming measured by `daw::measure_stereo`, runs overlapping
//! Hann-windowed STFT analysis via `audio_dsp::spectral::SpectralAnalyzer`
//! (five mastering frequency bands: sub / bass / mid / presence / air,
//! parabolic-interpolated tonal peak detection, centroid, rolloff, and
//! flatness), evaluates mastering compliance, and emits four deterministic
//! artifacts under `<out_dir>/<spec.name>/`:
//!
//! 1. `mastered.wav` — PCM16 stereo WAV (`daw::encode_pcm16_wav`), verified by
//!    a `daw::decode_pcm16_wav` round-trip and `daw::measure_pcm16` re-check.
//! 2. `spectral_bands.csv` — tabular pre/post frequency-band energy breakdown.
//! 3. `spectrogram.png` — split time-frequency spectrogram heatmap + pre/post
//!    averaged log-frequency spectrum curve (`mediaio::export_rgba_png_bytes`).
//! 4. `diagnostics.json` — canonical diagnostics report with compliance
//!    pass/fail, detected peaks, loudness/dynamics metrics, and artifact hashes.
//!
//! All artifacts are written atomically via temp files with full rollback on
//! failure and registered in `AssetDb` under `audio://spectral_bridge/<name>/...`
//! with dependency edges:
//!
//! - `spectral_bands.csv` -> `mastered.wav`
//! - `spectrogram.png` -> `mastered.wav`
//! - `diagnostics.json` -> `{mastered.wav, spectral_bands.csv, spectrogram.png}`
//!
//! The pipeline fails closed: invalid specs, path traversal, symlinks,
//! non-finite values, DSP/IO/round-trip failures, and cyclic AssetDb edges are
//! rejected cleanly without panicking or leaving partial state behind.

use std::collections::BTreeMap;
use std::f64::consts::{PI, TAU};
use std::fmt;
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};

use asset_db::{AssetDb, AssetId, AssetKind, AssetRecord, sha256_hex};
use audio_dsp::block::{Block, XorShift64};
use audio_dsp::dynamics::{Compressor, Detector, DynamicsParams, Limiter, MAX_LOOKAHEAD_SAMPLES};
use audio_dsp::filters::{EqChain, FilterEffect, MAX_EQ_BANDS, MAX_FILTER_GAIN_DB, RbjKind};
use audio_dsp::processor::Processor;
use audio_dsp::spectral::{SpectralAnalyzer, hann_window};
use daw::{LoudnessReport, decode_pcm16_wav, encode_pcm16_wav, measure_pcm16, measure_stereo};

/// Minimum accepted sample rate in Hz.
pub const MIN_SAMPLE_RATE: u32 = 22_050;
/// Maximum accepted sample rate in Hz.
pub const MAX_SAMPLE_RATE: u32 = 96_000;
/// Minimum accepted FFT size (power of two).
pub const MIN_FFT_SIZE: usize = 256;
/// Maximum accepted FFT size (power of two).
pub const MAX_FFT_SIZE: usize = 16_384;
/// Maximum accepted number of STFT analysis windows per run.
pub const MAX_STFT_WINDOWS: usize = 4_096;
/// Minimum accepted signal duration in seconds.
pub const MIN_DURATION_SECS: f64 = 0.1;
/// Maximum accepted signal duration in seconds.
pub const MAX_DURATION_SECS: f64 = 20.0;
/// Maximum accepted number of tonal sine components.
pub const MAX_TONES: usize = 32;
/// Lowest accepted tone frequency in Hz.
pub const MIN_TONE_HZ: f64 = 20.0;
/// Maximum accepted single-tone linear amplitude before pre-gain.
pub const MAX_TONE_AMPLITUDE: f64 = 2.0;
/// Maximum accepted noise amplitude before pre-gain.
pub const MAX_NOISE_AMPLITUDE: f64 = 1.0;
/// Minimum accepted pre-gain in dB.
pub const MIN_PRE_GAIN_DB: f64 = -60.0;
/// Maximum accepted pre-gain in dB.
pub const MAX_PRE_GAIN_DB: f64 = 24.0;
/// Lowest accepted limiter ceiling in dBTP.
pub const MIN_LIMITER_CEILING_DBTP: f64 = -24.0;
/// Highest accepted limiter ceiling in dBTP.
pub const MAX_LIMITER_CEILING_DBTP: f64 = 0.0;
/// Maximum accepted limiter release time in ms.
pub const MAX_TIME_MS: f64 = 60_000.0;
/// Minimum accepted EQ Q factor.
pub const MIN_EQ_Q: f64 = 0.05;
/// Maximum accepted EQ Q factor.
pub const MAX_EQ_Q: f64 = 40.0;
/// Maximum byte length of the bridge run name.
pub const MAX_NAME_LEN: usize = 64;
/// Maximum number of reported tonal peaks.
pub const MAX_TOP_PEAKS: usize = 32;
/// Maximum tolerated true-peak overshoot (dB) caused by PCM16 quantization.
pub const WAV_TRUE_PEAK_TOLERANCE_DB: f64 = 0.05;
/// Floor used when converting zero energy/magnitude to dBFS.
pub const DB_FLOOR: f64 = -120.0;
/// Width of the emitted spectrogram/spectrum PNG in pixels.
pub const PLOT_WIDTH: u32 = 640;
/// Height of the emitted spectrogram/spectrum PNG in pixels.
pub const PLOT_HEIGHT: u32 = 400;
/// Diagnostics JSON schema identifier.
pub const DIAGNOSTICS_SCHEMA: &str = "forge.audio.spectral_diagnostics.v1";
/// AssetDb URI prefix for bridge artifacts.
pub const URI_PREFIX: &str = "audio://spectral_bridge";

const SPECTROGRAM_MIN_DB: f64 = -96.0;
const SPECTROGRAM_MAX_DB: f64 = 0.0;
const SPECTROGRAM_TOP_HEIGHT: u32 = 250;
const PLOT_MARGIN_X: u32 = 48;
const PLOT_MARGIN_RIGHT: u32 = 16;
const PLOT_MARGIN_TOP: u32 = 14;
const PLOT_GAP: u32 = 18;
const PLOT_MARGIN_BOTTOM: u32 = 16;
const SPECTROGRAM_PLOT_WIDTH: usize = (PLOT_WIDTH - PLOT_MARGIN_X - PLOT_MARGIN_RIGHT) as usize;
const BAND_BOUNDARIES_HZ: [f64; 4] = [60.0, 250.0, 2_000.0, 6_000.0];

const WINDOWS_RESERVED: [&str; 22] = [
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

/// Mastering frequency band definition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SpectralBandId {
    Sub,
    Bass,
    Mid,
    Presence,
    Air,
}

impl SpectralBandId {
    /// Ordered list of the five standard mastering bands.
    pub const ALL: [Self; 5] = [Self::Sub, Self::Bass, Self::Mid, Self::Presence, Self::Air];

    /// Stable lowercase identifier used in CSV, JSON, and AssetDb metadata.
    pub const fn id(self) -> &'static str {
        match self {
            Self::Sub => "sub",
            Self::Bass => "bass",
            Self::Mid => "mid",
            Self::Presence => "presence",
            Self::Air => "air",
        }
    }

    /// Nominal `(low_hz, high_hz)` range for this band before Nyquist clamping.
    pub const fn range_hz(self) -> (f64, f64) {
        match self {
            Self::Sub => (20.0, 60.0),
            Self::Bass => (60.0, 250.0),
            Self::Mid => (250.0, 2_000.0),
            Self::Presence => (2_000.0, 6_000.0),
            Self::Air => (6_000.0, 20_000.0),
        }
    }
}

/// One deterministic sinusoidal component in the synthesized test signal.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ToneComponent {
    pub freq_hz: f64,
    pub amplitude: f64,
    pub phase_rad: f64,
}

/// RBJ biquad filter shape for an EQ stage.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum EqBandKind {
    LowPass,
    HighPass,
    BandPass,
    Notch,
    AllPass,
    Peaking { gain_db: f64 },
    LowShelf { gain_db: f64 },
    HighShelf { gain_db: f64 },
}

impl EqBandKind {
    fn to_rbj(self) -> RbjKind {
        match self {
            Self::LowPass => RbjKind::LowPass,
            Self::HighPass => RbjKind::HighPass,
            Self::BandPass => RbjKind::BandPassConstantPeak,
            Self::Notch => RbjKind::Notch,
            Self::AllPass => RbjKind::AllPass,
            Self::Peaking { gain_db } => RbjKind::Peaking { gain_db },
            Self::LowShelf { gain_db } => RbjKind::LowShelf { gain_db },
            Self::HighShelf { gain_db } => RbjKind::HighShelf { gain_db },
        }
    }

    pub const fn id(self) -> &'static str {
        match self {
            Self::LowPass => "low_pass",
            Self::HighPass => "high_pass",
            Self::BandPass => "band_pass",
            Self::Notch => "notch",
            Self::AllPass => "all_pass",
            Self::Peaking { .. } => "peaking",
            Self::LowShelf { .. } => "low_shelf",
            Self::HighShelf { .. } => "high_shelf",
        }
    }

    pub const fn gain_db(self) -> Option<f64> {
        match self {
            Self::Peaking { gain_db }
            | Self::LowShelf { gain_db }
            | Self::HighShelf { gain_db } => Some(gain_db),
            _ => None,
        }
    }
}

/// One serial EQ band specification.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EqBandSpec {
    pub kind: EqBandKind,
    pub freq_hz: f64,
    pub q: f64,
}

/// Optional dynamics compressor stage specification.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompressorSpec {
    pub threshold_db: f64,
    pub ratio: f64,
    pub knee_db: f64,
    pub attack_ms: f64,
    pub release_ms: f64,
    pub makeup_db: f64,
    pub lookahead_samples: usize,
    pub use_rms_detector: bool,
    pub rms_window_ms: f64,
}

impl Default for CompressorSpec {
    fn default() -> Self {
        Self {
            threshold_db: -18.0,
            ratio: 3.0,
            knee_db: 6.0,
            attack_ms: 8.0,
            release_ms: 80.0,
            makeup_db: 0.0,
            lookahead_samples: 0,
            use_rms_detector: false,
            rms_window_ms: 10.0,
        }
    }
}

/// Lookahead brick-wall limiter stage specification.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LimiterSpec {
    /// Ceiling in dBTP / dBFS (`-24.0..=0.0`).
    pub ceiling_dbtp: f64,
    /// Release time constant in ms (`0.0..=60000.0`).
    pub release_ms: f64,
    /// Lookahead delay in samples (`0..=MAX_LOOKAHEAD_SAMPLES`).
    pub lookahead_samples: usize,
    /// When true, applies an additional exact linear trim if 4× oversampled
    /// true peak exceeds `ceiling_dbtp`.
    pub enforce_true_peak: bool,
}

impl Default for LimiterSpec {
    fn default() -> Self {
        Self {
            ceiling_dbtp: -1.0,
            release_ms: 50.0,
            lookahead_samples: 64,
            enforce_true_peak: true,
        }
    }
}

/// Mastering compliance thresholds evaluated on the round-tripped PCM16 WAV.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompliancePolicy {
    pub max_true_peak_dbtp: f64,
    pub min_rms_dbfs: f64,
    pub max_rms_dbfs: f64,
    pub max_crest_factor_db: f64,
    pub max_dc_offset: f64,
    pub allow_clipped_samples: bool,
}

impl Default for CompliancePolicy {
    fn default() -> Self {
        Self {
            max_true_peak_dbtp: -1.0,
            min_rms_dbfs: -30.0,
            max_rms_dbfs: -6.0,
            max_crest_factor_db: 20.0,
            max_dc_offset: 0.01,
            allow_clipped_samples: false,
        }
    }
}

/// Complete input specification for one Audio Spectral Mastering & Diagnostics run.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioSpectralSpec {
    pub name: String,
    pub sample_rate: u32,
    pub duration_secs: f64,
    pub fft_size: usize,
    pub hop_size: usize,
    pub pre_gain_db: f64,
    pub tones: Vec<ToneComponent>,
    pub noise_seed: u64,
    pub noise_amplitude: f64,
    pub eq_bands: Vec<EqBandSpec>,
    pub compressor: Option<CompressorSpec>,
    pub limiter: LimiterSpec,
    pub compliance: CompliancePolicy,
    pub top_peaks: usize,
}

impl AudioSpectralSpec {
    /// Builds a deterministic multi-tone mastering demo covering sub, bass, mid,
    /// presence, and air bands at 48 kHz with a 2048-point FFT.
    pub fn demo(name: &str) -> Self {
        Self {
            name: name.to_string(),
            sample_rate: 48_000,
            duration_secs: 0.5,
            fft_size: 2048,
            hop_size: 512,
            pre_gain_db: 0.0,
            tones: vec![
                ToneComponent {
                    freq_hz: 45.0,
                    amplitude: 0.22,
                    phase_rad: 0.0,
                },
                ToneComponent {
                    freq_hz: 125.0,
                    amplitude: 0.25,
                    phase_rad: 0.25,
                },
                ToneComponent {
                    freq_hz: 1_000.0,
                    amplitude: 0.30,
                    phase_rad: 0.5,
                },
                ToneComponent {
                    freq_hz: 3_500.0,
                    amplitude: 0.16,
                    phase_rad: 1.0,
                },
                ToneComponent {
                    freq_hz: 9_000.0,
                    amplitude: 0.10,
                    phase_rad: 1.5,
                },
            ],
            noise_seed: 0x1A7C_2026_u64,
            noise_amplitude: 0.02,
            eq_bands: vec![
                EqBandSpec {
                    kind: EqBandKind::HighPass,
                    freq_hz: 28.0,
                    q: 0.707,
                },
                EqBandSpec {
                    kind: EqBandKind::Peaking { gain_db: -2.0 },
                    freq_hz: 1_000.0,
                    q: 1.4,
                },
                EqBandSpec {
                    kind: EqBandKind::HighShelf { gain_db: 1.5 },
                    freq_hz: 6_500.0,
                    q: 0.707,
                },
            ],
            compressor: Some(CompressorSpec::default()),
            limiter: LimiterSpec::default(),
            compliance: CompliancePolicy::default(),
            top_peaks: 5,
        }
    }

    /// Validates every field fail-closed and returns the exact frame count.
    pub fn validate(&self) -> Result<usize, AudioSpectralError> {
        validate_path_name("spec.name", &self.name)?;
        if !(MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&self.sample_rate) {
            return Err(invalid(format!(
                "sample_rate {} must be in [{MIN_SAMPLE_RATE}, {MAX_SAMPLE_RATE}]",
                self.sample_rate
            )));
        }
        if !self.fft_size.is_power_of_two()
            || !(MIN_FFT_SIZE..=MAX_FFT_SIZE).contains(&self.fft_size)
        {
            return Err(invalid(format!(
                "fft_size {} must be a power of two in [{MIN_FFT_SIZE}, {MAX_FFT_SIZE}]",
                self.fft_size
            )));
        }
        let min_hop = (self.fft_size / 8).max(1);
        if self.hop_size < min_hop || self.hop_size > self.fft_size {
            return Err(invalid(format!(
                "hop_size {} must be in [{min_hop}, fft_size={}]",
                self.hop_size, self.fft_size
            )));
        }
        check_finite_range(
            "duration_secs",
            self.duration_secs,
            MIN_DURATION_SECS,
            MAX_DURATION_SECS,
        )?;
        let frames_f64 = (self.duration_secs * f64::from(self.sample_rate)).round();
        if !frames_f64.is_finite() || frames_f64 < self.fft_size as f64 {
            return Err(invalid(format!(
                "duration {} s at {} Hz yields {frames_f64} frames, fewer than fft_size {}",
                self.duration_secs, self.sample_rate, self.fft_size
            )));
        }
        let max_frames = (MAX_DURATION_SECS * f64::from(MAX_SAMPLE_RATE)).round();
        if frames_f64 > max_frames {
            return Err(invalid(format!(
                "frame count {frames_f64} exceeds maximum {max_frames}"
            )));
        }
        let frames = frames_f64 as usize;
        let stft_windows = (frames - self.fft_size) / self.hop_size + 1;
        if stft_windows > MAX_STFT_WINDOWS {
            return Err(invalid(format!(
                "STFT window count {stft_windows} exceeds maximum {MAX_STFT_WINDOWS}"
            )));
        }
        check_finite_range(
            "pre_gain_db",
            self.pre_gain_db,
            MIN_PRE_GAIN_DB,
            MAX_PRE_GAIN_DB,
        )?;
        if self.tones.len() > MAX_TONES {
            return Err(invalid(format!(
                "tone count {} exceeds maximum {MAX_TONES}",
                self.tones.len()
            )));
        }
        let max_tone_hz = f64::from(self.sample_rate) * 0.48;
        let mut has_energy = false;
        for (i, tone) in self.tones.iter().enumerate() {
            check_finite_range(
                &format!("tones[{i}].freq_hz"),
                tone.freq_hz,
                MIN_TONE_HZ,
                max_tone_hz,
            )?;
            check_finite_range(
                &format!("tones[{i}].amplitude"),
                tone.amplitude,
                0.0,
                MAX_TONE_AMPLITUDE,
            )?;
            if !tone.phase_rad.is_finite() || tone.phase_rad.abs() > 16.0 * PI {
                return Err(invalid(format!(
                    "tones[{i}].phase_rad ({}) must be finite and in [-16π, 16π]",
                    tone.phase_rad
                )));
            }
            if tone.amplitude > 0.0 {
                has_energy = true;
            }
        }
        check_finite_range(
            "noise_amplitude",
            self.noise_amplitude,
            0.0,
            MAX_NOISE_AMPLITUDE,
        )?;
        if self.noise_amplitude > 0.0 {
            has_energy = true;
        }
        if !has_energy {
            return Err(invalid(
                "signal specification has no energy (all tone amplitudes and noise_amplitude are 0)",
            ));
        }

        if self.eq_bands.len() > MAX_EQ_BANDS {
            return Err(invalid(format!(
                "eq_bands count {} exceeds maximum {MAX_EQ_BANDS}",
                self.eq_bands.len()
            )));
        }
        let nyquist = f64::from(self.sample_rate) * 0.5;
        for (i, band) in self.eq_bands.iter().enumerate() {
            if !band.freq_hz.is_finite() || band.freq_hz <= 0.0 || band.freq_hz >= nyquist {
                return Err(invalid(format!(
                    "eq_bands[{i}].freq_hz ({}) must be finite and in (0, {nyquist})",
                    band.freq_hz
                )));
            }
            check_finite_range(&format!("eq_bands[{i}].q"), band.q, MIN_EQ_Q, MAX_EQ_Q)?;
            if let Some(gain_db) = band.kind.gain_db() {
                check_finite_range(
                    &format!("eq_bands[{i}].gain_db"),
                    gain_db,
                    -MAX_FILTER_GAIN_DB,
                    MAX_FILTER_GAIN_DB,
                )?;
            }
        }

        if let Some(comp) = &self.compressor {
            let params = DynamicsParams {
                threshold_db: comp.threshold_db,
                ratio: comp.ratio,
                knee_db: comp.knee_db,
                attack_ms: comp.attack_ms,
                release_ms: comp.release_ms,
                makeup_db: comp.makeup_db,
                lookahead_samples: comp.lookahead_samples,
            };
            params
                .validate()
                .map_err(|e| invalid(format!("compressor: {e}")))?;
            if comp.lookahead_samples > frames {
                return Err(invalid(format!(
                    "compressor.lookahead_samples ({}) exceeds frame count ({frames})",
                    comp.lookahead_samples
                )));
            }
            if comp.use_rms_detector {
                check_finite_range("compressor.rms_window_ms", comp.rms_window_ms, 0.01, MAX_TIME_MS)?;
            }
        }

        check_finite_range(
            "limiter.ceiling_dbtp",
            self.limiter.ceiling_dbtp,
            MIN_LIMITER_CEILING_DBTP,
            MAX_LIMITER_CEILING_DBTP,
        )?;
        check_finite_range(
            "limiter.release_ms",
            self.limiter.release_ms,
            0.0,
            MAX_TIME_MS,
        )?;
        if self.limiter.lookahead_samples > MAX_LOOKAHEAD_SAMPLES
            || self.limiter.lookahead_samples > frames
        {
            return Err(invalid(format!(
                "limiter.lookahead_samples ({}) must be <= min({MAX_LOOKAHEAD_SAMPLES}, frames={frames})",
                self.limiter.lookahead_samples
            )));
        }

        check_finite_range(
            "compliance.max_true_peak_dbtp",
            self.compliance.max_true_peak_dbtp,
            -60.0,
            6.0,
        )?;
        check_finite_range(
            "compliance.min_rms_dbfs",
            self.compliance.min_rms_dbfs,
            DB_FLOOR,
            0.0,
        )?;
        check_finite_range(
            "compliance.max_rms_dbfs",
            self.compliance.max_rms_dbfs,
            DB_FLOOR,
            6.0,
        )?;
        if self.compliance.min_rms_dbfs > self.compliance.max_rms_dbfs {
            return Err(invalid(
                "compliance.min_rms_dbfs must be <= compliance.max_rms_dbfs",
            ));
        }
        check_finite_range(
            "compliance.max_crest_factor_db",
            self.compliance.max_crest_factor_db,
            0.0,
            60.0,
        )?;
        check_finite_range(
            "compliance.max_dc_offset",
            self.compliance.max_dc_offset,
            0.0,
            1.0,
        )?;

        if self.top_peaks > MAX_TOP_PEAKS {
            return Err(invalid(format!(
                "top_peaks ({}) exceeds maximum {MAX_TOP_PEAKS}",
                self.top_peaks
            )));
        }

        Ok(frames)
    }
}

/// Typed error returned by the Audio Spectral Mastering & Diagnostics Bridge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudioSpectralError {
    InvalidSpec(String),
    PathUnsafe(String),
    Dsp(String),
    Metering(String),
    Wav(String),
    PngEncode(String),
    Io(String),
    RoundTrip(String),
    AssetDb(String),
}

impl fmt::Display for AudioSpectralError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSpec(msg) => write!(f, "invalid spectral spec: {msg}"),
            Self::PathUnsafe(msg) => write!(f, "unsafe path: {msg}"),
            Self::Dsp(msg) => write!(f, "audio DSP error: {msg}"),
            Self::Metering(msg) => write!(f, "metering error: {msg}"),
            Self::Wav(msg) => write!(f, "WAV error: {msg}"),
            Self::PngEncode(msg) => write!(f, "PNG encode error: {msg}"),
            Self::Io(msg) => write!(f, "I/O error: {msg}"),
            Self::RoundTrip(msg) => write!(f, "round-trip verification failed: {msg}"),
            Self::AssetDb(msg) => write!(f, "AssetDb error: {msg}"),
        }
    }
}

impl std::error::Error for AudioSpectralError {}

/// Time-domain and loudness metrics for a stereo signal snapshot.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SignalMetrics {
    pub sample_rate: u32,
    pub frames: usize,
    pub sample_peak: f64,
    pub sample_peak_dbfs: f64,
    pub true_peak: f64,
    pub true_peak_dbtp: f64,
    pub rms_linear: f64,
    pub rms_dbfs: f64,
    pub crest_factor_db: f64,
    pub dc_offset: [f64; 2],
    pub clipped_samples: u64,
    pub integrated_lufs: f64,
    pub loudness_range_lu: f64,
}

impl SignalMetrics {
    fn from_loudness(r: LoudnessReport) -> Self {
        let rms_linear = if r.rms_dbfs.is_finite() {
            db_to_lin(r.rms_dbfs)
        } else {
            0.0
        };
        Self {
            sample_rate: r.sample_rate,
            frames: r.frames,
            sample_peak: r.sample_peak,
            sample_peak_dbfs: r.sample_peak_dbfs,
            true_peak: r.true_peak,
            true_peak_dbtp: r.true_peak_dbtp,
            rms_linear,
            rms_dbfs: r.rms_dbfs,
            crest_factor_db: r.crest_factor_db,
            dc_offset: r.dc_offset,
            clipped_samples: r.clipped_samples,
            integrated_lufs: r.integrated_lufs,
            loudness_range_lu: r.loudness_range_lu,
        }
    }
}

/// Energy and peak summary for one mastering frequency band.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpectralBandReport {
    pub band: SpectralBandId,
    pub freq_low_hz: f64,
    pub freq_high_hz: f64,
    pub bin_count: usize,
    pub pre_energy: f64,
    pub post_energy: f64,
    pub pre_rms_dbfs: f64,
    pub post_rms_dbfs: f64,
    pub delta_db: f64,
    pub energy_share: f64,
    pub peak_freq_hz: f64,
    pub peak_dbfs: f64,
}

/// One parabolic-interpolated tonal peak in the averaged post-DSP spectrum.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DetectedPeak {
    pub bin: usize,
    pub freq_hz: f64,
    pub mag_linear: f64,
    pub mag_dbfs: f64,
}

/// Summary of the overlapping Hann-windowed STFT spectral analysis.
#[derive(Debug, Clone, PartialEq)]
pub struct SpectralSummary {
    pub fft_size: usize,
    pub hop_size: usize,
    pub frame_count: usize,
    pub bin_resolution_hz: f64,
    pub pre_centroid_hz: f64,
    pub centroid_hz: f64,
    pub rolloff_85_hz: f64,
    pub flatness: f64,
    pub peaks: Vec<DetectedPeak>,
    pub bands: Vec<SpectralBandReport>,
}

/// Result of checking the mastered WAV metrics against [`CompliancePolicy`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComplianceReport {
    pub passed: bool,
    pub violations: Vec<String>,
}

/// Metadata for one emitted and registered artifact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactInfo {
    pub uri: String,
    pub relative_path: String,
    pub path: PathBuf,
    pub asset_id: AssetId,
    pub sha256: String,
    pub byte_len: usize,
}

/// Complete report returned by [`run_audio_spectral_bridge`].
#[derive(Debug, Clone, PartialEq)]
pub struct AudioSpectralReport {
    pub name: String,
    pub sample_rate: u32,
    pub frames: usize,
    pub duration_secs: f64,
    pub pre_metrics: SignalMetrics,
    pub post_metrics: SignalMetrics,
    pub wav_metrics: SignalMetrics,
    pub limiter_trim_db: f64,
    pub spectral: SpectralSummary,
    pub compliance: ComplianceReport,
    pub wav: ArtifactInfo,
    pub bands_csv: ArtifactInfo,
    pub spectrogram_png: ArtifactInfo,
    pub diagnostics_json: ArtifactInfo,
    pub json: String,
}

fn invalid(msg: impl Into<String>) -> AudioSpectralError {
    AudioSpectralError::InvalidSpec(msg.into())
}

fn path_unsafe(msg: impl Into<String>) -> AudioSpectralError {
    AudioSpectralError::PathUnsafe(msg.into())
}

fn check_finite_range(name: &str, v: f64, lo: f64, hi: f64) -> Result<(), AudioSpectralError> {
    if !v.is_finite() || v < lo || v > hi {
        return Err(invalid(format!(
            "{name} ({v}) must be finite and in [{lo}, {hi}]"
        )));
    }
    Ok(())
}

fn db_to_lin(db: f64) -> f64 {
    10.0_f64.powf(db / 20.0)
}

fn lin_to_db(lin: f64) -> f64 {
    if lin > 0.0 && lin.is_finite() {
        (20.0 * lin.log10()).max(DB_FLOOR)
    } else {
        DB_FLOOR
    }
}

fn power_to_db(power: f64) -> f64 {
    if power > 0.0 && power.is_finite() {
        (10.0 * power.log10()).max(DB_FLOOR)
    } else {
        DB_FLOOR
    }
}

fn jnum(v: f64, decimals: usize) -> String {
    if !v.is_finite() {
        return "null".to_string();
    }
    let formatted = format!("{v:.decimals$}");
    if formatted.starts_with('-') && formatted[1..].bytes().all(|b| b == b'0' || b == b'.') {
        formatted[1..].to_string()
    } else {
        formatted
    }
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}

/// Validates a single ASCII filename segment, rejecting traversal, separators,
/// control characters, trailing dots/spaces, and Windows reserved device names.
fn validate_path_name(field: &str, name: &str) -> Result<(), AudioSpectralError> {
    if name.is_empty() || name.len() > MAX_NAME_LEN {
        return Err(path_unsafe(format!(
            "{field} length {} must be in [1, {MAX_NAME_LEN}]",
            name.len()
        )));
    }
    if name.starts_with('.') || name.ends_with('.') || name.contains("..") {
        return Err(path_unsafe(format!(
            "{field} {name:?} must not start/end with '.' or contain '..'"
        )));
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.')
    {
        return Err(path_unsafe(format!(
            "{field} {name:?} contains disallowed characters"
        )));
    }
    let stem = name.split('.').next().unwrap_or(name).to_ascii_lowercase();
    if WINDOWS_RESERVED.contains(&stem.as_str()) {
        return Err(path_unsafe(format!(
            "{field} {name:?} uses a reserved device name"
        )));
    }
    Ok(())
}

/// Validates and lexically normalizes `out_dir`, rejecting empty paths, control
/// characters, parent-directory traversal (`..`), and any symlinked component
/// along existing prefixes.
fn validate_and_normalize_out_dir(out_dir: &Path) -> Result<PathBuf, AudioSpectralError> {
    let raw = out_dir.to_string_lossy();
    if raw.is_empty() {
        return Err(path_unsafe("out_dir must not be empty"));
    }
    if raw.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(path_unsafe("out_dir contains control characters"));
    }
    let mut normalized = PathBuf::new();
    for comp in out_dir.components() {
        match comp {
            Component::ParentDir => {
                return Err(path_unsafe(format!(
                    "out_dir {} must not contain '..'",
                    out_dir.display()
                )));
            }
            Component::CurDir => {
                if normalized.as_os_str().is_empty() {
                    normalized.push(comp);
                }
            }
            other => normalized.push(other),
        }
    }
    if normalized.as_os_str().is_empty() {
        return Err(path_unsafe("out_dir resolved to an empty path"));
    }
    // Check every existing prefix with symlink_metadata (without trailing slashes).
    let mut prefix = PathBuf::new();
    for comp in normalized.components() {
        prefix.push(comp);
        if matches!(comp, Component::RootDir | Component::Prefix(_)) {
            continue;
        }
        check_dir_not_symlink(&prefix)?;
    }
    Ok(normalized)
}

fn check_dir_not_symlink(path: &Path) -> Result<(), AudioSpectralError> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => Err(path_unsafe(format!(
            "refusing symlinked directory {}",
            path.display()
        ))),
        Ok(m) if !m.is_dir() => Err(path_unsafe(format!(
            "{} exists and is not a directory",
            path.display()
        ))),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(AudioSpectralError::Io(format!(
            "stat {}: {e}",
            path.display()
        ))),
    }
}

fn check_file_not_symlink(path: &Path) -> Result<(), AudioSpectralError> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => Err(path_unsafe(format!(
            "refusing symlinked output file {}",
            path.display()
        ))),
        Ok(m) if !m.is_file() => Err(path_unsafe(format!(
            "{} exists and is not a regular file",
            path.display()
        ))),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(AudioSpectralError::Io(format!(
            "stat {}: {e}",
            path.display()
        ))),
    }
}

/// Synthesizes a deterministic dual-channel test signal into an interleaved stereo `Block`.
fn synthesize_signal(spec: &AudioSpectralSpec, frames: usize) -> Result<Block, AudioSpectralError> {
    let sr = f64::from(spec.sample_rate);
    let pre_gain = db_to_lin(spec.pre_gain_db);
    let mut rng = XorShift64::new(spec.noise_seed);
    let mut samples = vec![0.0_f32; frames * 2];

    for (frame_idx, frame) in samples.as_chunks_mut::<2>().0.iter_mut().enumerate() {
        let t = frame_idx as f64 / sr;
        let mut tone_sum = 0.0_f64;
        for tone in &spec.tones {
            tone_sum += tone.amplitude * (TAU * tone.freq_hz * t + tone.phase_rad).sin();
        }
        let noise_l = if spec.noise_amplitude > 0.0 {
            spec.noise_amplitude * f64::from(rng.next_f32_signed())
        } else {
            0.0
        };
        let noise_r = if spec.noise_amplitude > 0.0 {
            spec.noise_amplitude * f64::from(rng.next_f32_signed())
        } else {
            0.0
        };
        let l = (tone_sum + noise_l) * pre_gain;
        let r = (tone_sum + noise_r) * pre_gain;
        if !l.is_finite() || !r.is_finite() {
            return Err(AudioSpectralError::Dsp(format!(
                "synthesized sample at frame {frame_idx} is non-finite"
            )));
        }
        frame[0] = l as f32;
        frame[1] = r as f32;
    }

    Block::from_interleaved(frames, 2, spec.sample_rate, samples)
        .map_err(|e| AudioSpectralError::Dsp(e.to_string()))
}

fn block_to_stereo_f64(block: &Block) -> Result<Vec<[f64; 2]>, AudioSpectralError> {
    let mut out = Vec::with_capacity(block.frames());
    for frame in block.samples().as_chunks::<2>().0 {
        let l = f64::from(frame[0]);
        let r = f64::from(frame[1]);
        if !l.is_finite() || !r.is_finite() {
            return Err(AudioSpectralError::Dsp(
                "non-finite sample encountered in DSP buffer".to_string(),
            ));
        }
        out.push([l, r]);
    }
    Ok(out)
}

fn stereo_f64_to_mono_f32(stereo: &[[f64; 2]]) -> Vec<f32> {
    stereo.iter().map(|s| ((s[0] + s[1]) * 0.5) as f32).collect()
}

fn run_dsp_chain(
    spec: &AudioSpectralSpec,
    pre_block: &Block,
) -> Result<(Vec<[f64; 2]>, f64), AudioSpectralError> {
    let sr = spec.sample_rate;
    let frames = pre_block.frames();
    let comp_delay = spec.compressor.as_ref().map_or(0, |c| c.lookahead_samples);
    let lim_delay = spec.limiter.lookahead_samples;
    let total_delay = comp_delay
        .checked_add(lim_delay)
        .ok_or_else(|| invalid("combined lookahead delay overflows usize"))?;
    let padded_frames = frames
        .checked_add(total_delay)
        .ok_or_else(|| invalid("padded frame count overflows usize"))?;

    let mut padded_samples = vec![0.0_f32; padded_frames * 2];
    padded_samples[..frames * 2].copy_from_slice(pre_block.samples());
    let mut work = Block::from_interleaved(padded_frames, 2, sr, padded_samples)
        .map_err(|e| AudioSpectralError::Dsp(e.to_string()))?;

    // 1. Serial RBJ EQ chain.
    if !spec.eq_bands.is_empty() {
        let mut filters = Vec::with_capacity(spec.eq_bands.len());
        for band in &spec.eq_bands {
            let f = FilterEffect::with_channels(band.kind.to_rbj(), band.freq_hz, band.q, 2)
                .map_err(|e| AudioSpectralError::Dsp(e.to_string()))?;
            filters.push(f);
        }
        let mut eq = EqChain::new(filters).map_err(|e| AudioSpectralError::Dsp(e.to_string()))?;
        eq.prepare(sr, padded_frames)
            .map_err(|e| AudioSpectralError::Dsp(e.to_string()))?;
        eq.process(&mut work)
            .map_err(|e| AudioSpectralError::Dsp(e.to_string()))?;
    }

    // 2. Optional compressor.
    if let Some(comp_spec) = &spec.compressor {
        let params = DynamicsParams {
            threshold_db: comp_spec.threshold_db,
            ratio: comp_spec.ratio,
            knee_db: comp_spec.knee_db,
            attack_ms: comp_spec.attack_ms,
            release_ms: comp_spec.release_ms,
            makeup_db: comp_spec.makeup_db,
            lookahead_samples: comp_spec.lookahead_samples,
        };
        let detector = if comp_spec.use_rms_detector {
            Detector::Rms {
                window_ms: comp_spec.rms_window_ms,
            }
        } else {
            Detector::Peak
        };
        let mut comp = Compressor::with_channels(params, detector, 2)
            .map_err(|e| AudioSpectralError::Dsp(e.to_string()))?;
        comp.prepare(sr, padded_frames)
            .map_err(|e| AudioSpectralError::Dsp(e.to_string()))?;
        comp.process(&mut work)
            .map_err(|e| AudioSpectralError::Dsp(e.to_string()))?;
    }

    // 3. Lookahead brick-wall limiter.
    let mut limiter = Limiter::with_channels(
        spec.limiter.ceiling_dbtp,
        spec.limiter.release_ms,
        spec.limiter.lookahead_samples,
        2,
    )
    .map_err(|e| AudioSpectralError::Dsp(e.to_string()))?;
    limiter
        .prepare(sr, padded_frames)
        .map_err(|e| AudioSpectralError::Dsp(e.to_string()))?;
    limiter
        .process(&mut work)
        .map_err(|e| AudioSpectralError::Dsp(e.to_string()))?;

    // Slice off the combined lookahead latency so output aligns with input frames.
    let start = total_delay * 2;
    let end = start + frames * 2;
    let aligned_samples = work.samples()[start..end].to_vec();
    let aligned = Block::from_interleaved(frames, 2, sr, aligned_samples)
        .map_err(|e| AudioSpectralError::Dsp(e.to_string()))?;
    let mut stereo = block_to_stereo_f64(&aligned)?;

    // 4. Optional exact 4x oversampled true-peak ceiling trim.
    let mut trim_db = 0.0_f64;
    if spec.limiter.enforce_true_peak {
        let measured =
            measure_stereo(&stereo, sr).map_err(|e| AudioSpectralError::Metering(e.to_string()))?;
        if measured.true_peak_dbtp > spec.limiter.ceiling_dbtp {
            // Add tiny headroom (0.005 dB) so PCM16 rounding stays below ceiling.
            trim_db = (spec.limiter.ceiling_dbtp - 0.005) - measured.true_peak_dbtp;
            let trim_lin = db_to_lin(trim_db);
            for frame in &mut stereo {
                frame[0] *= trim_lin;
                frame[1] *= trim_lin;
            }
        }
    }

    Ok((stereo, trim_db))
}

struct StftData {
    frame_count: usize,
    half_bins: usize,
    avg_mag: Vec<f64>,
    avg_power: Vec<f64>,
    spectrogram_cols: Vec<Vec<f32>>,
}

fn compute_stft(
    mono: &[f32],
    fft_size: usize,
    hop_size: usize,
    store_spectrogram: bool,
) -> Result<StftData, AudioSpectralError> {
    if mono.len() < fft_size {
        return Err(AudioSpectralError::Dsp(format!(
            "signal length {} < fft_size {fft_size}",
            mono.len()
        )));
    }
    let min_hop = (fft_size / 8).max(1);
    if hop_size < min_hop || hop_size > fft_size {
        return Err(invalid(format!(
            "hop_size {hop_size} must be in [{min_hop}, fft_size={fft_size}]"
        )));
    }
    let expected_windows = (mono.len() - fft_size) / hop_size + 1;
    if expected_windows > MAX_STFT_WINDOWS {
        return Err(invalid(format!(
            "STFT window count {expected_windows} exceeds maximum {MAX_STFT_WINDOWS}"
        )));
    }
    let mut analyzer =
        SpectralAnalyzer::new(fft_size).map_err(|e| AudioSpectralError::Dsp(e.to_string()))?;
    let window = hann_window(fft_size).map_err(|e| AudioSpectralError::Dsp(e.to_string()))?;
    let win_sum: f64 = window.iter().map(|&w| f64::from(w)).sum();
    if win_sum <= 0.0 || !win_sum.is_finite() {
        return Err(AudioSpectralError::Dsp(
            "Hann window sum is not positive finite".to_string(),
        ));
    }

    let half_bins = fft_size / 2 + 1;
    let mut mag_buf = vec![0.0_f32; fft_size];
    let mut sum_mag = vec![0.0_f64; half_bins];
    let mut sum_power = vec![0.0_f64; half_bins];
    let col_count = expected_windows.min(SPECTROGRAM_PLOT_WIDTH);
    let mut spectrogram_cols = if store_spectrogram {
        vec![vec![0.0_f32; half_bins]; col_count]
    } else {
        Vec::new()
    };
    let mut col_counts = if store_spectrogram {
        vec![0_u32; col_count]
    } else {
        Vec::new()
    };

    let mut frame_count = 0usize;
    let mut offset = 0usize;
    while offset + fft_size <= mono.len() {
        analyzer
            .magnitude_spectrum(&mono[offset..offset + fft_size], &mut mag_buf)
            .map_err(|e| AudioSpectralError::Dsp(e.to_string()))?;
        let col_idx = if store_spectrogram {
            let idx = ((frame_count * col_count) / expected_windows).min(col_count - 1);
            col_counts[idx] += 1;
            Some(idx)
        } else {
            None
        };
        for k in 0..half_bins {
            let raw = f64::from(mag_buf[k]);
            let amp = if k == 0 || k == fft_size / 2 {
                raw / win_sum
            } else {
                (2.0 * raw) / win_sum
            };
            let power = if k == 0 || k == fft_size / 2 {
                amp * amp
            } else {
                0.5 * amp * amp
            };
            sum_mag[k] += amp;
            sum_power[k] += power;
            if let Some(idx) = col_idx {
                spectrogram_cols[idx][k] += lin_to_db(amp) as f32;
            }
        }
        frame_count += 1;
        offset += hop_size;
    }

    if store_spectrogram {
        for (col, &count) in spectrogram_cols.iter_mut().zip(&col_counts) {
            if count > 0 {
                let inv_c = 1.0 / count as f32;
                for v in col.iter_mut() {
                    *v *= inv_c;
                }
            } else {
                col.fill(DB_FLOOR as f32);
            }
        }
    }

    let inv = 1.0 / frame_count as f64;
    let avg_mag: Vec<f64> = sum_mag.into_iter().map(|m| m * inv).collect();
    let avg_power: Vec<f64> = sum_power.into_iter().map(|p| p * inv).collect();

    Ok(StftData {
        frame_count,
        half_bins,
        avg_mag,
        avg_power,
        spectrogram_cols,
    })
}

fn spectral_centroid(avg_power: &[f64], bin_hz: f64) -> f64 {
    let mut num = 0.0_f64;
    let mut den = 0.0_f64;
    for (k, &p) in avg_power.iter().enumerate().skip(1) {
        num += (k as f64 * bin_hz) * p;
        den += p;
    }
    if den > 0.0 { num / den } else { 0.0 }
}

fn spectral_rolloff(avg_power: &[f64], bin_hz: f64, fraction: f64) -> f64 {
    let total: f64 = avg_power.iter().skip(1).sum();
    if total <= 0.0 {
        return 0.0;
    }
    let threshold = total * fraction;
    let mut cum = 0.0_f64;
    for (k, &p) in avg_power.iter().enumerate().skip(1) {
        cum += p;
        if cum >= threshold {
            return k as f64 * bin_hz;
        }
    }
    (avg_power.len().saturating_sub(1)) as f64 * bin_hz
}

fn spectral_flatness(avg_power: &[f64]) -> f64 {
    let floor = 1e-18_f64;
    let mut log_sum = 0.0_f64;
    let mut lin_sum = 0.0_f64;
    let mut count = 0usize;
    for &p in avg_power.iter().skip(1) {
        let clamped = p.max(floor);
        log_sum += clamped.ln();
        lin_sum += clamped;
        count += 1;
    }
    if count == 0 || lin_sum <= 0.0 {
        return 0.0;
    }
    let geom = (log_sum / count as f64).exp();
    let arith = lin_sum / count as f64;
    (geom / arith).clamp(0.0, 1.0)
}

/// Finds local maxima in `avg_mag` and refines each frequency using 3-point
/// log-magnitude parabolic interpolation for sub-bin accuracy.
fn detect_top_peaks(avg_mag: &[f64], bin_hz: f64, top_k: usize) -> Vec<DetectedPeak> {
    if top_k == 0 || avg_mag.len() < 3 {
        return Vec::new();
    }
    let mut candidates = Vec::new();
    for k in 1..avg_mag.len() - 1 {
        let prev = avg_mag[k - 1];
        let curr = avg_mag[k];
        let next = avg_mag[k + 1];
        if curr > 1e-6 && curr >= prev && curr > next {
            let (delta, est_mag) = if prev > 0.0 && next > 0.0 {
                let alpha = prev.ln();
                let beta = curr.ln();
                let gamma = next.ln();
                let denom = alpha - 2.0 * beta + gamma;
                if denom.abs() > 1e-12 {
                    let p = (0.5 * (alpha - gamma) / denom).clamp(-0.5, 0.5);
                    let peak_log = beta - 0.25 * (alpha - gamma) * p;
                    (p, peak_log.exp())
                } else {
                    (0.0, curr)
                }
            } else {
                (0.0, curr)
            };
            let freq_hz = (k as f64 + delta) * bin_hz;
            candidates.push(DetectedPeak {
                bin: k,
                freq_hz,
                mag_linear: est_mag,
                mag_dbfs: lin_to_db(est_mag),
            });
        }
    }
    candidates.sort_by(|a, b| {
        b.mag_linear
            .total_cmp(&a.mag_linear)
            .then_with(|| a.bin.cmp(&b.bin))
    });
    candidates.truncate(top_k);
    candidates
}

fn analyze_bands(
    pre: &StftData,
    post: &StftData,
    sample_rate: u32,
    fft_size: usize,
) -> Vec<SpectralBandReport> {
    let bin_hz = f64::from(sample_rate) / fft_size as f64;
    let nyquist = f64::from(sample_rate) * 0.5;

    let mut total_post_energy = 0.0_f64;
    let mut raw = Vec::with_capacity(SpectralBandId::ALL.len());

    for band in SpectralBandId::ALL {
        let (nom_lo, nom_hi) = band.range_hz();
        let lo = nom_lo.min(nyquist);
        let hi = nom_hi.min(nyquist);
        let mut pre_energy = 0.0_f64;
        let mut post_energy = 0.0_f64;
        let mut bin_count = 0usize;
        let mut peak_bin = 0usize;
        let mut peak_mag = 0.0_f64;

        for k in 1..post.half_bins {
            let f = k as f64 * bin_hz;
            let in_band = if band == SpectralBandId::Air {
                f >= lo && f <= hi
            } else {
                f >= lo && f < hi
            };
            if in_band {
                pre_energy += pre.avg_power[k];
                post_energy += post.avg_power[k];
                bin_count += 1;
                if post.avg_mag[k] > peak_mag {
                    peak_mag = post.avg_mag[k];
                    peak_bin = k;
                }
            }
        }
        total_post_energy += post_energy;
        raw.push((band, lo, hi, bin_count, pre_energy, post_energy, peak_bin, peak_mag));
    }

    raw.into_iter()
        .map(
            |(band, lo, hi, bin_count, pre_energy, post_energy, peak_bin, peak_mag)| {
                let pre_rms_dbfs = power_to_db(pre_energy);
                let post_rms_dbfs = power_to_db(post_energy);
                let delta_db = post_rms_dbfs - pre_rms_dbfs;
                let energy_share = if total_post_energy > 0.0 {
                    (post_energy / total_post_energy).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                SpectralBandReport {
                    band,
                    freq_low_hz: lo,
                    freq_high_hz: hi,
                    bin_count,
                    pre_energy,
                    post_energy,
                    pre_rms_dbfs,
                    post_rms_dbfs,
                    delta_db,
                    energy_share,
                    peak_freq_hz: peak_bin as f64 * bin_hz,
                    peak_dbfs: lin_to_db(peak_mag),
                }
            },
        )
        .collect()
}

fn evaluate_compliance(metrics: &SignalMetrics, policy: &CompliancePolicy) -> ComplianceReport {
    let mut violations = Vec::new();
    if metrics.true_peak_dbtp > policy.max_true_peak_dbtp + WAV_TRUE_PEAK_TOLERANCE_DB {
        violations.push(format!(
            "true_peak_dbtp {:.3} exceeds max {:.3}",
            metrics.true_peak_dbtp, policy.max_true_peak_dbtp
        ));
    }
    if metrics.rms_dbfs < policy.min_rms_dbfs {
        violations.push(format!(
            "rms_dbfs {:.3} below min {:.3}",
            metrics.rms_dbfs, policy.min_rms_dbfs
        ));
    }
    if metrics.rms_dbfs > policy.max_rms_dbfs {
        violations.push(format!(
            "rms_dbfs {:.3} above max {:.3}",
            metrics.rms_dbfs, policy.max_rms_dbfs
        ));
    }
    if metrics.crest_factor_db > policy.max_crest_factor_db {
        violations.push(format!(
            "crest_factor_db {:.3} exceeds max {:.3}",
            metrics.crest_factor_db, policy.max_crest_factor_db
        ));
    }
    let max_dc = metrics.dc_offset[0].abs().max(metrics.dc_offset[1].abs());
    if max_dc > policy.max_dc_offset {
        violations.push(format!(
            "dc_offset {:.6} exceeds max {:.6}",
            max_dc, policy.max_dc_offset
        ));
    }
    if !policy.allow_clipped_samples && metrics.clipped_samples > 0 {
        violations.push(format!(
            "clipped_samples {} > 0",
            metrics.clipped_samples
        ));
    }
    ComplianceReport {
        passed: violations.is_empty(),
        violations,
    }
}

fn heat_color(t: f64) -> [u8; 4] {
    let x = t.clamp(0.0, 1.0);
    // Perceptual dark-indigo -> teal -> amber -> warm-white ramp.
    let stops: [(f64, [f64; 3]); 5] = [
        (0.0, [10.0, 12.0, 28.0]),
        (0.28, [20.0, 56.0, 118.0]),
        (0.55, [28.0, 152.0, 168.0]),
        (0.80, [242.0, 178.0, 52.0]),
        (1.0, [255.0, 248.0, 224.0]),
    ];
    for w in stops.windows(2) {
        let (t0, c0) = w[0];
        let (t1, c1) = w[1];
        if x <= t1 {
            let f = if t1 > t0 { (x - t0) / (t1 - t0) } else { 0.0 };
            return [
                (c0[0] + (c1[0] - c0[0]) * f).round().clamp(0.0, 255.0) as u8,
                (c0[1] + (c1[1] - c0[1]) * f).round().clamp(0.0, 255.0) as u8,
                (c0[2] + (c1[2] - c0[2]) * f).round().clamp(0.0, 255.0) as u8,
                255,
            ];
        }
    }
    [255, 248, 224, 255]
}

fn set_px(rgba: &mut [u8], width: u32, height: u32, x: u32, y: u32, c: [u8; 4]) {
    if x < width && y < height {
        let idx = ((y as usize) * (width as usize) + (x as usize)) * 4;
        rgba[idx..idx + 4].copy_from_slice(&c);
    }
}

fn draw_line(rgba: &mut [u8], w: u32, h: u32, p0: (i32, i32), p1: (i32, i32), c: [u8; 4]) {
    let (mut x, mut y) = p0;
    let (x1, y1) = p1;
    let dx = (x1 - x).abs();
    let dy = -(y1 - y).abs();
    let sx = if x < x1 { 1 } else { -1 };
    let sy = if y < y1 { 1 } else { -1 };
    let mut err = dx + dy;
    loop {
        if x >= 0 && y >= 0 {
            set_px(rgba, w, h, x as u32, y as u32, c);
        }
        if x == x1 && y == y1 {
            break;
        }
        let e2 = 2 * err;
        if e2 >= dy {
            err += dy;
            x += sx;
        }
        if e2 <= dx {
            err += dx;
            y += sy;
        }
    }
}

fn render_spectrogram_png(
    pre: &StftData,
    post: &StftData,
    sample_rate: u32,
    fft_size: usize,
) -> Result<Vec<u8>, AudioSpectralError> {
    let w = PLOT_WIDTH;
    let h = PLOT_HEIGHT;
    let mut rgba = vec![0u8; (w as usize) * (h as usize) * 4];
    for px in rgba.as_chunks_mut::<4>().0 {
        *px = [14, 16, 24, 255];
    }

    let plot_x0 = PLOT_MARGIN_X;
    let plot_x1 = w - PLOT_MARGIN_RIGHT;
    let plot_w = plot_x1 - plot_x0;
    let nyquist = f64::from(sample_rate) * 0.5;
    let f_min = 20.0_f64;
    let log_span = (nyquist / f_min).ln();
    let bin_hz = f64::from(sample_rate) / fft_size as f64;

    let freq_to_bin = |freq: f64| -> usize {
        let b = (freq / bin_hz).round() as isize;
        b.clamp(1, (post.half_bins - 1) as isize) as usize
    };
    let x_to_freq = |dx: u32| -> f64 {
        let norm = dx as f64 / (plot_w.saturating_sub(1)).max(1) as f64;
        f_min * (norm * log_span).exp()
    };
    let freq_to_x = |freq: f64| -> u32 {
        let norm = ((freq.clamp(f_min, nyquist) / f_min).ln() / log_span).clamp(0.0, 1.0);
        plot_x0 + (norm * (plot_w.saturating_sub(1)) as f64).round() as u32
    };

    // 1. Top panel: time-frequency spectrogram heatmap (post-DSP).
    if post.spectrogram_cols.is_empty() {
        return Err(AudioSpectralError::Dsp(
            "spectrogram column buffer is empty".to_string(),
        ));
    }
    let spec_y0 = PLOT_MARGIN_TOP;
    let spec_y1 = spec_y0 + SPECTROGRAM_TOP_HEIGHT;
    let spec_h = spec_y1 - spec_y0;
    let col_count = post.spectrogram_cols.len();

    for dy in 0..spec_h {
        let fy = 1.0 - (dy as f64 / (spec_h.saturating_sub(1)).max(1) as f64);
        let freq = f_min * (fy * log_span).exp();
        let bin = freq_to_bin(freq);
        for dx in 0..plot_w {
            let ci = ((dx as usize) * col_count) / (plot_w as usize).max(1);
            let col_idx = ci.min(col_count - 1);
            let db = f64::from(post.spectrogram_cols[col_idx][bin]);
            let norm = (db - SPECTROGRAM_MIN_DB) / (SPECTROGRAM_MAX_DB - SPECTROGRAM_MIN_DB);
            set_px(&mut rgba, w, h, plot_x0 + dx, spec_y0 + dy, heat_color(norm));
        }
    }

    // Horizontal band-boundary guide lines across the spectrogram.
    let guide = [90, 102, 128, 96];
    for &bf in &BAND_BOUNDARIES_HZ {
        if bf > f_min && bf < nyquist {
            let fy = ((bf / f_min).ln() / log_span).clamp(0.0, 1.0);
            let y = spec_y0 + ((1.0 - fy) * (spec_h.saturating_sub(1)) as f64).round() as u32;
            for x in plot_x0..plot_x1 {
                if x % 4 < 2 {
                    set_px(&mut rgba, w, h, x, y, guide);
                }
            }
        }
    }

    // Colorbar on the left margin of the spectrogram.
    for dy in 0..spec_h {
        let t = 1.0 - (dy as f64 / (spec_h.saturating_sub(1)).max(1) as f64);
        let c = heat_color(t);
        for x in 14..26 {
            set_px(&mut rgba, w, h, x, spec_y0 + dy, c);
        }
    }

    // 2. Bottom panel: averaged pre-DSP (cyan) & post-DSP (amber filled) spectrum.
    let curve_y0 = spec_y1 + PLOT_GAP;
    let curve_y1 = h - PLOT_MARGIN_BOTTOM;
    let curve_h = curve_y1 - curve_y0;

    for y in curve_y0..curve_y1 {
        for x in plot_x0..plot_x1 {
            set_px(&mut rgba, w, h, x, y, [18, 22, 34, 255]);
        }
    }

    // dB horizontal grid lines (-24, -48, -72 dBFS).
    for db_tick in [-24.0_f64, -48.0, -72.0] {
        let t = (db_tick - SPECTROGRAM_MIN_DB) / (SPECTROGRAM_MAX_DB - SPECTROGRAM_MIN_DB);
        let y = curve_y0 + ((1.0 - t) * (curve_h.saturating_sub(1)) as f64).round() as u32;
        for x in plot_x0..plot_x1 {
            set_px(&mut rgba, w, h, x, y, [38, 44, 62, 255]);
        }
    }

    // Vertical band boundaries.
    for &bf in &BAND_BOUNDARIES_HZ {
        if bf > f_min && bf < nyquist {
            let x = freq_to_x(bf);
            for y in curve_y0..curve_y1 {
                if y % 3 == 0 {
                    set_px(&mut rgba, w, h, x, y, [72, 82, 108, 255]);
                }
            }
        }
    }

    let db_to_y = |db: f64| -> u32 {
        let t = ((db - SPECTROGRAM_MIN_DB) / (SPECTROGRAM_MAX_DB - SPECTROGRAM_MIN_DB)).clamp(0.0, 1.0);
        curve_y0 + ((1.0 - t) * (curve_h.saturating_sub(1)) as f64).round() as u32
    };

    let mut prev_pre_y: Option<u32> = None;
    let mut prev_post_y: Option<u32> = None;
    for dx in 0..plot_w {
        let x = plot_x0 + dx;
        let freq = x_to_freq(dx);
        let bin = freq_to_bin(freq);
        let pre_y = db_to_y(lin_to_db(pre.avg_mag[bin]));
        let post_y = db_to_y(lin_to_db(post.avg_mag[bin]));

        // Subtle fill under post-DSP curve.
        for y in post_y..curve_y1 {
            let fill_t = 1.0 - ((y - post_y) as f64 / curve_h.max(1) as f64);
            let r = (36.0 + fill_t * 68.0) as u8;
            let g = (30.0 + fill_t * 48.0) as u8;
            let b = (22.0 + fill_t * 16.0) as u8;
            set_px(&mut rgba, w, h, x, y, [r, g, b, 255]);
        }

        if let Some(py) = prev_pre_y {
            draw_line(
                &mut rgba,
                w,
                h,
                ((x - 1) as i32, py as i32),
                (x as i32, pre_y as i32),
                [64, 196, 224, 255],
            );
        }
        if let Some(py) = prev_post_y {
            draw_line(
                &mut rgba,
                w,
                h,
                ((x - 1) as i32, py as i32),
                (x as i32, post_y as i32),
                [252, 192, 64, 255],
            );
        }
        prev_pre_y = Some(pre_y);
        prev_post_y = Some(post_y);
    }

    // Panel borders.
    let border = [110, 122, 148, 255];
    draw_line(&mut rgba, w, h, (plot_x0 as i32, spec_y0 as i32), ((plot_x1 - 1) as i32, spec_y0 as i32), border);
    draw_line(&mut rgba, w, h, (plot_x0 as i32, (spec_y1 - 1) as i32), ((plot_x1 - 1) as i32, (spec_y1 - 1) as i32), border);
    draw_line(&mut rgba, w, h, (plot_x0 as i32, spec_y0 as i32), (plot_x0 as i32, (spec_y1 - 1) as i32), border);
    draw_line(&mut rgba, w, h, ((plot_x1 - 1) as i32, spec_y0 as i32), ((plot_x1 - 1) as i32, (spec_y1 - 1) as i32), border);

    draw_line(&mut rgba, w, h, (plot_x0 as i32, curve_y0 as i32), ((plot_x1 - 1) as i32, curve_y0 as i32), border);
    draw_line(&mut rgba, w, h, (plot_x0 as i32, (curve_y1 - 1) as i32), ((plot_x1 - 1) as i32, (curve_y1 - 1) as i32), border);
    draw_line(&mut rgba, w, h, (plot_x0 as i32, curve_y0 as i32), (plot_x0 as i32, (curve_y1 - 1) as i32), border);
    draw_line(&mut rgba, w, h, ((plot_x1 - 1) as i32, curve_y0 as i32), ((plot_x1 - 1) as i32, (curve_y1 - 1) as i32), border);

    mediaio::export_rgba_png_bytes(w, h, &rgba).map_err(AudioSpectralError::PngEncode)
}

fn format_bands_csv(bands: &[SpectralBandReport]) -> String {
    let mut out = String::from(
        "band,freq_low_hz,freq_high_hz,bin_count,pre_energy,post_energy,pre_rms_dbfs,post_rms_dbfs,delta_db,energy_share,peak_freq_hz,peak_dbfs\n",
    );
    for b in bands {
        let _ = writeln!(
            out,
            "{},{},{},{},{},{},{},{},{},{},{},{}",
            b.band.id(),
            jnum(b.freq_low_hz, 3),
            jnum(b.freq_high_hz, 3),
            b.bin_count,
            jnum(b.pre_energy, 8),
            jnum(b.post_energy, 8),
            jnum(b.pre_rms_dbfs, 3),
            jnum(b.post_rms_dbfs, 3),
            jnum(b.delta_db, 3),
            jnum(b.energy_share, 6),
            jnum(b.peak_freq_hz, 3),
            jnum(b.peak_dbfs, 3),
        );
    }
    out
}

fn metrics_json(m: &SignalMetrics) -> String {
    format!(
        "{{\"clipped_samples\":{},\"crest_factor_db\":{},\"dc_offset\":[{},{}],\"frames\":{},\"integrated_lufs\":{},\"loudness_range_lu\":{},\"rms_dbfs\":{},\"rms_linear\":{},\"sample_peak\":{},\"sample_peak_dbfs\":{},\"sample_rate\":{},\"true_peak\":{},\"true_peak_dbtp\":{}}}",
        m.clipped_samples,
        jnum(m.crest_factor_db, 4),
        jnum(m.dc_offset[0], 6),
        jnum(m.dc_offset[1], 6),
        m.frames,
        jnum(m.integrated_lufs, 3),
        jnum(m.loudness_range_lu, 3),
        jnum(m.rms_dbfs, 3),
        jnum(m.rms_linear, 6),
        jnum(m.sample_peak, 6),
        jnum(m.sample_peak_dbfs, 3),
        m.sample_rate,
        jnum(m.true_peak, 6),
        jnum(m.true_peak_dbtp, 3),
    )
}

struct DiagnosticsJsonInput<'a> {
    spec: &'a AudioSpectralSpec,
    frames: usize,
    pre: &'a SignalMetrics,
    post: &'a SignalMetrics,
    wav: &'a SignalMetrics,
    limiter_trim_db: f64,
    spectral: &'a SpectralSummary,
    compliance: &'a ComplianceReport,
    wav_sha: &'a str,
    wav_bytes: usize,
    csv_sha: &'a str,
    csv_bytes: usize,
    png_sha: &'a str,
    png_bytes: usize,
}

fn format_diagnostics_json(input: &DiagnosticsJsonInput<'_>) -> String {
    let mut j = String::new();
    let _ = writeln!(j, "{{");
    let _ = writeln!(j, "  \"artifacts\": {{");
    let _ = writeln!(
        j,
        "    \"mastered_wav\": {{\"bytes\":{},\"file\":\"mastered.wav\",\"sha256\":\"{}\"}},",
        input.wav_bytes, input.wav_sha
    );
    let _ = writeln!(
        j,
        "    \"spectral_bands_csv\": {{\"bytes\":{},\"file\":\"spectral_bands.csv\",\"sha256\":\"{}\"}},",
        input.csv_bytes, input.csv_sha
    );
    let _ = writeln!(
        j,
        "    \"spectrogram_png\": {{\"bytes\":{},\"file\":\"spectrogram.png\",\"sha256\":\"{}\"}}",
        input.png_bytes, input.png_sha
    );
    let _ = writeln!(j, "  }},");
    let _ = writeln!(j, "  \"compliance\": {{");
    let _ = writeln!(j, "    \"passed\": {},", input.compliance.passed);
    let _ = write!(j, "    \"violations\": [");
    for (i, v) in input.compliance.violations.iter().enumerate() {
        if i > 0 {
            j.push_str(", ");
        }
        let _ = write!(j, "\"{}\"", json_escape(v));
    }
    let _ = writeln!(j, "]");
    let _ = writeln!(j, "  }},");
    let _ = writeln!(j, "  \"dsp\": {{");
    let _ = writeln!(j, "    \"eq_band_count\": {},", input.spec.eq_bands.len());
    let _ = write!(j, "    \"eq_bands\": [");
    for (i, band) in input.spec.eq_bands.iter().enumerate() {
        if i > 0 {
            j.push_str(", ");
        }
        let gain = band
            .kind
            .gain_db()
            .map_or_else(|| "null".to_string(), |g| jnum(g, 3));
        let _ = write!(
            j,
            "{{\"freq_hz\":{},\"gain_db\":{gain},\"kind\":\"{}\",\"q\":{}}}",
            jnum(band.freq_hz, 3),
            band.kind.id(),
            jnum(band.q, 4),
        );
    }
    let _ = writeln!(j, "],");
    let _ = writeln!(
        j,
        "    \"has_compressor\": {},",
        input.spec.compressor.is_some()
    );
    let _ = writeln!(
        j,
        "    \"limiter\": {{\"ceiling_dbtp\":{},\"enforce_true_peak\":{},\"lookahead_samples\":{},\"release_ms\":{},\"trim_db\":{}}},",
        jnum(input.spec.limiter.ceiling_dbtp, 3),
        input.spec.limiter.enforce_true_peak,
        input.spec.limiter.lookahead_samples,
        jnum(input.spec.limiter.release_ms, 3),
        jnum(input.limiter_trim_db, 4),
    );
    let _ = writeln!(j, "    \"pre_gain_db\": {}", jnum(input.spec.pre_gain_db, 3));
    let _ = writeln!(j, "  }},");
    let _ = writeln!(j, "  \"duration_secs\": {},", jnum(input.spec.duration_secs, 6));
    let _ = writeln!(j, "  \"frames\": {},", input.frames);
    let _ = writeln!(j, "  \"metrics\": {{");
    let _ = writeln!(j, "    \"post\": {},", metrics_json(input.post));
    let _ = writeln!(j, "    \"pre\": {},", metrics_json(input.pre));
    let _ = writeln!(j, "    \"wav\": {}", metrics_json(input.wav));
    let _ = writeln!(j, "  }},");
    let _ = writeln!(j, "  \"name\": \"{}\",", json_escape(&input.spec.name));
    let _ = writeln!(j, "  \"sample_rate\": {},", input.spec.sample_rate);
    let _ = writeln!(j, "  \"schema\": \"{DIAGNOSTICS_SCHEMA}\",");
    let _ = writeln!(j, "  \"spectral\": {{");
    let _ = writeln!(j, "    \"bands\": [");
    for (i, b) in input.spectral.bands.iter().enumerate() {
        let comma = if i + 1 < input.spectral.bands.len() {
            ","
        } else {
            ""
        };
        let _ = writeln!(
            j,
            "      {{\"band\":\"{}\",\"bin_count\":{},\"delta_db\":{},\"energy_share\":{},\"freq_high_hz\":{},\"freq_low_hz\":{},\"peak_dbfs\":{},\"peak_freq_hz\":{},\"post_energy\":{},\"post_rms_dbfs\":{},\"pre_energy\":{},\"pre_rms_dbfs\":{}}}{comma}",
            b.band.id(),
            b.bin_count,
            jnum(b.delta_db, 3),
            jnum(b.energy_share, 6),
            jnum(b.freq_high_hz, 3),
            jnum(b.freq_low_hz, 3),
            jnum(b.peak_dbfs, 3),
            jnum(b.peak_freq_hz, 3),
            jnum(b.post_energy, 8),
            jnum(b.post_rms_dbfs, 3),
            jnum(b.pre_energy, 8),
            jnum(b.pre_rms_dbfs, 3),
        );
    }
    let _ = writeln!(j, "    ],");
    let _ = writeln!(
        j,
        "    \"bin_resolution_hz\": {},",
        jnum(input.spectral.bin_resolution_hz, 4)
    );
    let _ = writeln!(j, "    \"centroid_hz\": {},", jnum(input.spectral.centroid_hz, 3));
    let _ = writeln!(j, "    \"fft_size\": {},", input.spectral.fft_size);
    let _ = writeln!(j, "    \"flatness\": {},", jnum(input.spectral.flatness, 6));
    let _ = writeln!(j, "    \"frame_count\": {},", input.spectral.frame_count);
    let _ = writeln!(j, "    \"hop_size\": {},", input.spectral.hop_size);
    let _ = writeln!(j, "    \"peaks\": [");
    for (i, p) in input.spectral.peaks.iter().enumerate() {
        let comma = if i + 1 < input.spectral.peaks.len() {
            ","
        } else {
            ""
        };
        let _ = writeln!(
            j,
            "      {{\"bin\":{},\"freq_hz\":{},\"mag_dbfs\":{},\"mag_linear\":{}}}{comma}",
            p.bin,
            jnum(p.freq_hz, 3),
            jnum(p.mag_dbfs, 3),
            jnum(p.mag_linear, 6),
        );
    }
    let _ = writeln!(j, "    ],");
    let _ = writeln!(
        j,
        "    \"pre_centroid_hz\": {},",
        jnum(input.spectral.pre_centroid_hz, 3)
    );
    let _ = writeln!(
        j,
        "    \"rolloff_85_hz\": {}",
        jnum(input.spectral.rolloff_85_hz, 3)
    );
    let _ = writeln!(j, "  }}");
    let _ = writeln!(j, "}}");
    j
}

fn check_no_reverse_dependencies(
    db: &AssetDb,
    edges: &[(&str, &str)],
) -> Result<(), AudioSpectralError> {
    for &(from, to) in edges {
        if from == to {
            return Err(AudioSpectralError::AssetDb(format!(
                "self dependency on {from}"
            )));
        }
        let (Some(from_rec), Some(to_rec)) = (db.get_by_uri(from), db.get_by_uri(to)) else {
            continue;
        };
        if db.transitive_dependents(from_rec.id).contains(&to_rec.id) {
            return Err(AudioSpectralError::AssetDb(format!(
                "existing dependency {to} -> {from} would form a cycle with {from} -> {to}"
            )));
        }
    }
    Ok(())
}

struct FileBackup {
    path: PathBuf,
    previous: Option<Vec<u8>>,
}

struct DirRollback {
    created_dirs: Vec<PathBuf>,
    backups: Vec<FileBackup>,
    temp_files: Vec<PathBuf>,
}

impl DirRollback {
    fn new() -> Self {
        Self {
            created_dirs: Vec::new(),
            backups: Vec::new(),
            temp_files: Vec::new(),
        }
    }

    fn rollback(self) {
        for tmp in &self.temp_files {
            let _ = fs::remove_file(tmp);
        }
        for backup in self.backups.iter().rev() {
            match &backup.previous {
                Some(bytes) => {
                    let _ = fs::write(&backup.path, bytes);
                }
                None => {
                    let _ = fs::remove_file(&backup.path);
                }
            }
        }
        for dir in self.created_dirs.iter().rev() {
            let _ = fs::remove_dir(dir);
        }
    }
}

fn ensure_dirs_tracked(
    out_dir: &Path,
    run_dir: &Path,
    rollback: &mut DirRollback,
) -> Result<(), AudioSpectralError> {
    if fs::symlink_metadata(out_dir).is_err() {
        let mut missing = Vec::new();
        let mut cur = out_dir.to_path_buf();
        while !cur.as_os_str().is_empty() && fs::symlink_metadata(&cur).is_err() {
            missing.push(cur.clone());
            match cur.parent() {
                Some(p) if p != cur => cur = p.to_path_buf(),
                _ => break,
            }
        }
        for d in missing.into_iter().rev() {
            fs::create_dir(&d)
                .map_err(|e| AudioSpectralError::Io(format!("create {}: {e}", d.display())))?;
            rollback.created_dirs.push(d);
        }
    }
    check_dir_not_symlink(out_dir)?;
    if fs::symlink_metadata(run_dir).is_err() {
        fs::create_dir(run_dir)
            .map_err(|e| AudioSpectralError::Io(format!("create {}: {e}", run_dir.display())))?;
        rollback.created_dirs.push(run_dir.to_path_buf());
    }
    check_dir_not_symlink(run_dir)?;
    Ok(())
}

fn atomic_write_verified(
    path: &Path,
    bytes: &[u8],
    rollback: &mut DirRollback,
) -> Result<(), AudioSpectralError> {
    check_file_not_symlink(path)?;
    let previous = match fs::symlink_metadata(path) {
        Ok(_) => Some(
            fs::read(path)
                .map_err(|e| AudioSpectralError::Io(format!("backup {}: {e}", path.display())))?,
        ),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            return Err(AudioSpectralError::Io(format!(
                "stat {}: {e}",
                path.display()
            )));
        }
    };

    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| path_unsafe(format!("invalid UTF-8 file name {}", path.display())))?;
    let tmp_path = path.with_file_name(format!(".{file_name}.iw7g.tmp"));
    check_file_not_symlink(&tmp_path)?;

    {
        let mut f = File::create(&tmp_path)
            .map_err(|e| AudioSpectralError::Io(format!("create {}: {e}", tmp_path.display())))?;
        rollback.temp_files.push(tmp_path.clone());
        f.write_all(bytes)
            .map_err(|e| AudioSpectralError::Io(format!("write {}: {e}", tmp_path.display())))?;
        f.sync_all()
            .map_err(|e| AudioSpectralError::Io(format!("sync {}: {e}", tmp_path.display())))?;
    }

    check_file_not_symlink(path)?;
    fs::rename(&tmp_path, path)
        .map_err(|e| AudioSpectralError::Io(format!("rename {}: {e}", path.display())))?;
    rollback.temp_files.retain(|p| p != &tmp_path);
    rollback.backups.push(FileBackup {
        path: path.to_path_buf(),
        previous,
    });

    let back = fs::read(path)
        .map_err(|e| AudioSpectralError::Io(format!("read back {}: {e}", path.display())))?;
    if back != bytes {
        return Err(AudioSpectralError::RoundTrip(format!(
            "{} read-back bytes differ from written bytes",
            path.display()
        )));
    }
    Ok(())
}

fn snapshot_records(db: &AssetDb, uris: &[&str]) -> Vec<(String, Option<AssetRecord>)> {
    uris.iter()
        .map(|&u| (u.to_string(), db.get_by_uri(u).cloned()))
        .collect()
}

fn rollback_db(db: &mut AssetDb, snapshots: Vec<(String, Option<AssetRecord>)>) {
    for (uri, prev) in snapshots {
        let _ = db.remove_by_uri(&uri);
        if let Some(rec) = prev {
            let _ = db.upsert(rec.uri, rec.kind, (*rec.payload).clone(), rec.metadata);
        }
    }
}

/// Executes the deterministic Audio DSP Spectral Mastering & Diagnostics Bridge.
///
/// Validates all parameters and output paths fail-closed, synthesizes the test
/// signal, processes it through `EqChain` -> optional `Compressor` -> `Limiter`,
/// verifies PCM16 WAV round-trip and mastering compliance, writes four artifacts
/// atomically under `<out_dir>/<spec.name>/` (with rollback on error), and
/// registers them in `db` with dependency edges.
pub fn run_audio_spectral_bridge(
    spec: &AudioSpectralSpec,
    out_dir: &Path,
    db: &mut AssetDb,
) -> Result<AudioSpectralReport, AudioSpectralError> {
    let frames = spec.validate()?;
    let norm_out_dir = validate_and_normalize_out_dir(out_dir)?;
    let run_dir = norm_out_dir.join(&spec.name);
    check_dir_not_symlink(&run_dir)?;

    let sr = spec.sample_rate;
    let pre_block = synthesize_signal(spec, frames)?;
    let pre_stereo = block_to_stereo_f64(&pre_block)?;
    let pre_loud =
        measure_stereo(&pre_stereo, sr).map_err(|e| AudioSpectralError::Metering(e.to_string()))?;
    let pre_metrics = SignalMetrics::from_loudness(pre_loud);

    let (post_stereo, limiter_trim_db) = run_dsp_chain(spec, &pre_block)?;
    let post_loud =
        measure_stereo(&post_stereo, sr).map_err(|e| AudioSpectralError::Metering(e.to_string()))?;
    let post_metrics = SignalMetrics::from_loudness(post_loud);

    // Encode PCM16 WAV and verify exact round-trip decode + re-measurement.
    let wav_bytes = encode_pcm16_wav(sr, &post_stereo);
    let (decoded_sr, decoded_pcm) =
        decode_pcm16_wav(&wav_bytes).map_err(|e| AudioSpectralError::Wav(e.to_string()))?;
    if decoded_sr != sr || decoded_pcm.len() != frames {
        return Err(AudioSpectralError::RoundTrip(format!(
            "WAV round-trip mismatch: got {decoded_sr} Hz / {} frames, expected {sr} Hz / {frames}",
            decoded_pcm.len()
        )));
    }
    let wav_loud =
        measure_pcm16(&decoded_pcm, sr).map_err(|e| AudioSpectralError::Metering(e.to_string()))?;
    let wav_metrics = SignalMetrics::from_loudness(wav_loud);

    if spec.limiter.enforce_true_peak
        && wav_metrics.true_peak_dbtp > spec.limiter.ceiling_dbtp + WAV_TRUE_PEAK_TOLERANCE_DB
    {
        return Err(AudioSpectralError::RoundTrip(format!(
            "round-tripped WAV true peak {:.3} dBTP exceeds ceiling {:.3} dBTP",
            wav_metrics.true_peak_dbtp, spec.limiter.ceiling_dbtp
        )));
    }

    // Run overlapping Hann-windowed STFT analysis on pre and post mono mixdowns.
    let pre_mono = stereo_f64_to_mono_f32(&pre_stereo);
    let post_mono = stereo_f64_to_mono_f32(&post_stereo);
    let pre_stft = compute_stft(&pre_mono, spec.fft_size, spec.hop_size, false)?;
    let post_stft = compute_stft(&post_mono, spec.fft_size, spec.hop_size, true)?;

    let bin_hz = f64::from(sr) / spec.fft_size as f64;
    let bands = analyze_bands(&pre_stft, &post_stft, sr, spec.fft_size);
    let peaks = detect_top_peaks(&post_stft.avg_mag, bin_hz, spec.top_peaks);
    let spectral = SpectralSummary {
        fft_size: spec.fft_size,
        hop_size: spec.hop_size,
        frame_count: post_stft.frame_count,
        bin_resolution_hz: bin_hz,
        pre_centroid_hz: spectral_centroid(&pre_stft.avg_power, bin_hz),
        centroid_hz: spectral_centroid(&post_stft.avg_power, bin_hz),
        rolloff_85_hz: spectral_rolloff(&post_stft.avg_power, bin_hz, 0.85),
        flatness: spectral_flatness(&post_stft.avg_power),
        peaks,
        bands,
    };

    let compliance = evaluate_compliance(&wav_metrics, &spec.compliance);

    // Serialize deterministic artifacts.
    let bands_csv_str = format_bands_csv(&spectral.bands);
    let png_bytes = render_spectrogram_png(&pre_stft, &post_stft, sr, spec.fft_size)?;

    let wav_sha = sha256_hex(&wav_bytes);
    let csv_sha = sha256_hex(bands_csv_str.as_bytes());
    let png_sha = sha256_hex(&png_bytes);

    let json = format_diagnostics_json(&DiagnosticsJsonInput {
        spec,
        frames,
        pre: &pre_metrics,
        post: &post_metrics,
        wav: &wav_metrics,
        limiter_trim_db,
        spectral: &spectral,
        compliance: &compliance,
        wav_sha: &wav_sha,
        wav_bytes: wav_bytes.len(),
        csv_sha: &csv_sha,
        csv_bytes: bands_csv_str.len(),
        png_sha: &png_sha,
        png_bytes: png_bytes.len(),
    });
    let json_sha = sha256_hex(json.as_bytes());

    // Prepare URIs and pre-check dependency graph for cycles before writing anything.
    let uri_base = format!("{URI_PREFIX}/{}", spec.name);
    let wav_uri = format!("{uri_base}/mastered.wav");
    let csv_uri = format!("{uri_base}/spectral_bands.csv");
    let png_uri = format!("{uri_base}/spectrogram.png");
    let json_uri = format!("{uri_base}/diagnostics.json");
    let planned_edges = [
        (csv_uri.as_str(), wav_uri.as_str()),
        (png_uri.as_str(), wav_uri.as_str()),
        (json_uri.as_str(), wav_uri.as_str()),
        (json_uri.as_str(), csv_uri.as_str()),
        (json_uri.as_str(), png_uri.as_str()),
    ];
    check_no_reverse_dependencies(db, &planned_edges)?;

    // Check output files before touching the filesystem.
    let wav_path = run_dir.join("mastered.wav");
    let csv_path = run_dir.join("spectral_bands.csv");
    let png_path = run_dir.join("spectrogram.png");
    let json_path = run_dir.join("diagnostics.json");
    for p in [&wav_path, &csv_path, &png_path, &json_path] {
        check_file_not_symlink(p)?;
    }

    // Write artifacts atomically with rollback on failure.
    let mut rollback = DirRollback::new();
    let write_res = (|| -> Result<(), AudioSpectralError> {
        ensure_dirs_tracked(&norm_out_dir, &run_dir, &mut rollback)?;
        atomic_write_verified(&wav_path, &wav_bytes, &mut rollback)?;
        atomic_write_verified(&csv_path, bands_csv_str.as_bytes(), &mut rollback)?;
        atomic_write_verified(&png_path, &png_bytes, &mut rollback)?;
        atomic_write_verified(&json_path, json.as_bytes(), &mut rollback)?;
        Ok(())
    })();
    if let Err(err) = write_res {
        rollback.rollback();
        return Err(err);
    }

    // Register in AssetDb with rollback of both db and files on error.
    let db_snapshots = snapshot_records(
        db,
        &[
            wav_uri.as_str(),
            csv_uri.as_str(),
            png_uri.as_str(),
            json_uri.as_str(),
        ],
    );
    let base_meta = |format: &str, sha: &str| {
        let mut m = BTreeMap::new();
        m.insert("bridge".to_string(), spec.name.clone());
        m.insert("format".to_string(), format.to_string());
        m.insert("sha256".to_string(), sha.to_string());
        m
    };

    let mut wav_meta = base_meta("wav", &wav_sha);
    wav_meta.insert("encoding".to_string(), "pcm16_stereo".to_string());
    wav_meta.insert("sample_rate".to_string(), sr.to_string());
    wav_meta.insert("frames".to_string(), frames.to_string());
    wav_meta.insert(
        "true_peak_dbtp".to_string(),
        jnum(wav_metrics.true_peak_dbtp, 3),
    );
    wav_meta.insert("rms_dbfs".to_string(), jnum(wav_metrics.rms_dbfs, 3));
    let wav_len = wav_bytes.len();
    let wav_id = db.upsert(wav_uri.clone(), AssetKind::Audio, wav_bytes, wav_meta);

    let mut csv_meta = base_meta("csv", &csv_sha);
    csv_meta.insert("band_count".to_string(), spectral.bands.len().to_string());
    csv_meta.insert("fft_size".to_string(), spec.fft_size.to_string());
    let csv_len = bands_csv_str.len();
    let csv_id = db.upsert(
        csv_uri.clone(),
        AssetKind::Generic,
        bands_csv_str.into_bytes(),
        csv_meta,
    );

    let mut png_meta = base_meta("png", &png_sha);
    png_meta.insert("width".to_string(), PLOT_WIDTH.to_string());
    png_meta.insert("height".to_string(), PLOT_HEIGHT.to_string());
    let png_len = png_bytes.len();
    let png_id = db.upsert(png_uri.clone(), AssetKind::Texture, png_bytes, png_meta);

    let mut json_meta = base_meta("json", &json_sha);
    json_meta.insert("schema".to_string(), DIAGNOSTICS_SCHEMA.to_string());
    json_meta.insert(
        "compliance_passed".to_string(),
        compliance.passed.to_string(),
    );
    let json_len = json.len();
    let json_id = db.upsert(
        json_uri.clone(),
        AssetKind::Generic,
        json.clone().into_bytes(),
        json_meta,
    );

    let link_res = (|| -> Result<(), AudioSpectralError> {
        for (from, to) in [
            (csv_id, wav_id),
            (png_id, wav_id),
            (json_id, wav_id),
            (json_id, csv_id),
            (json_id, png_id),
        ] {
            db.add_dependency(from, to)
                .map_err(|e| AudioSpectralError::AssetDb(format!("link {from:?} -> {to:?}: {e}")))?;
        }
        Ok(())
    })();
    if let Err(err) = link_res {
        rollback_db(db, db_snapshots);
        rollback.rollback();
        return Err(err);
    }

    Ok(AudioSpectralReport {
        name: spec.name.clone(),
        sample_rate: sr,
        frames,
        duration_secs: spec.duration_secs,
        pre_metrics,
        post_metrics,
        wav_metrics,
        limiter_trim_db,
        spectral,
        compliance,
        wav: ArtifactInfo {
            uri: wav_uri,
            relative_path: "mastered.wav".to_string(),
            path: wav_path,
            asset_id: wav_id,
            sha256: wav_sha,
            byte_len: wav_len,
        },
        bands_csv: ArtifactInfo {
            uri: csv_uri,
            relative_path: "spectral_bands.csv".to_string(),
            path: csv_path,
            asset_id: csv_id,
            sha256: csv_sha,
            byte_len: csv_len,
        },
        spectrogram_png: ArtifactInfo {
            uri: png_uri,
            relative_path: "spectrogram.png".to_string(),
            path: png_path,
            asset_id: png_id,
            sha256: png_sha,
            byte_len: png_len,
        },
        diagnostics_json: ArtifactInfo {
            uri: json_uri,
            relative_path: "diagnostics.json".to_string(),
            path: json_path,
            asset_id: json_id,
            sha256: json_sha,
            byte_len: json_len,
        },
        json,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_path_name_blocks_traversal_and_reserved_names() {
        for bad in [
            "", "..", "a/b", "a\\b", ".hidden", "trail.", "a..b", "CON", "nul.wav", "lpt9", "café",
            "bad name", "x\0y", "x\ny",
        ] {
            assert!(validate_path_name("name", bad).is_err(), "{bad:?} should fail");
        }
        for good in ["master_v1", "test-run.01", "console", "A0"] {
            assert!(validate_path_name("name", good).is_ok(), "{good:?} should pass");
        }
        assert!(validate_path_name("name", &"a".repeat(MAX_NAME_LEN + 1)).is_err());
    }

    #[test]
    fn validate_spec_rejects_bad_fft_sr_duration_and_nan() {
        let mut s = AudioSpectralSpec::demo("ok");
        assert!(s.validate().is_ok());

        s.fft_size = 1500; // not power of two
        assert!(s.validate().is_err());
        s = AudioSpectralSpec::demo("ok");
        s.sample_rate = 8_000;
        assert!(s.validate().is_err());
        s = AudioSpectralSpec::demo("ok");
        s.duration_secs = f64::NAN;
        assert!(s.validate().is_err());
        s = AudioSpectralSpec::demo("ok");
        s.pre_gain_db = f64::INFINITY;
        assert!(s.validate().is_err());
        s = AudioSpectralSpec::demo("ok");
        s.eq_bands[0].freq_hz = 25_000.0; // above Nyquist
        assert!(s.validate().is_err());
        s = AudioSpectralSpec::demo("ok");
        s.limiter.ceiling_dbtp = 3.0;
        assert!(s.validate().is_err());
        s = AudioSpectralSpec::demo("ok");
        s.tones.clear();
        s.noise_amplitude = 0.0;
        assert!(s.validate().is_err());
    }

    #[test]
    fn json_helpers_handle_negative_zero_and_escaping() {
        assert_eq!(jnum(-0.0001, 3), "0.000");
        assert_eq!(jnum(f64::NAN, 3), "null");
        assert_eq!(jnum(f64::NEG_INFINITY, 3), "null");
        assert_eq!(json_escape("a\"b\\c\n"), "a\\\"b\\\\c\\n");
    }

    #[test]
    fn parabolic_peak_detector_tracks_off_bin_sine() {
        let sr = 48_000_u32;
        let fft = 2048_usize;
        let frames = 8192_usize;
        let freq = 1_234.5_f64;
        let mono: Vec<f32> = (0..frames)
            .map(|i| (0.5 * (TAU * freq * i as f64 / f64::from(sr)).sin()) as f32)
            .collect();
        let stft = compute_stft(&mono, fft, 512, false).unwrap();
        let peaks = detect_top_peaks(&stft.avg_mag, f64::from(sr) / fft as f64, 1);
        assert_eq!(peaks.len(), 1);
        assert!(
            (peaks[0].freq_hz - freq).abs() < 1.0,
            "detected {} Hz vs expected {freq} Hz",
            peaks[0].freq_hz
        );
    }
}
