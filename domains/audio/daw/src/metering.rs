//! ITU-R BS.1770-4 / EBU R128 loudness, true-peak metering and loudness normalization.
//!
//! Every measurement is offline over a whole stereo buffer:
//!
//! * K-weighting is the BS.1770-4 two-stage biquad (high-shelf, then RLB high-pass). At
//!   48 kHz the published reference coefficients are used verbatim; other rates in
//!   `8_000..=384_000` Hz derive the same analogue prototypes through the bilinear transform.
//! * Momentary loudness uses 400 ms blocks and short-term loudness 3 s blocks, both on a
//!   100 ms hop. Stereo channels are weighted 1.0 and loudness is `-0.691 + 10 log10(z)`.
//! * Integrated loudness applies the exact BS.1770-4 dual gate: an absolute gate at
//!   `-70 LKFS`, then a relative gate `10 LU` below the mean of the absolutely gated blocks.
//! * Loudness range follows EBU Tech 3342: short-term blocks gated at `-70 LKFS` and `20 LU`
//!   below their mean, then `P95 - P10` with linear interpolation between ranks.
//! * True peak uses the BS.1770-4 Annex 2 4x polyphase interpolator (48 taps, four phases of
//!   twelve) and never reports less than the sample peak. The signal is treated as zero
//!   outside the buffer, so the interpolator is flushed after the last sample.
//!
//! A buffer shorter than one 400 ms block measures momentary and integrated loudness from a
//! single block spanning the whole buffer (integrated is `-inf` if that block is below the
//! absolute gate). A buffer shorter than 3 s likewise measures short-term loudness from the
//! whole buffer. Loudness range is `0.0` when fewer than two short-term blocks survive gating.

use std::fmt;

/// Lowest sample rate accepted by the meter, in Hz.
pub const MIN_METER_SAMPLE_RATE: u32 = 8_000;
/// Highest sample rate accepted by the meter, in Hz.
pub const MAX_METER_SAMPLE_RATE: u32 = 384_000;
/// BS.1770-4 absolute gate, in LKFS.
pub const ABSOLUTE_GATE_LKFS: f64 = -70.0;
/// BS.1770-4 relative gate for integrated loudness, in LU below the absolutely gated mean.
pub const INTEGRATED_RELATIVE_GATE_LU: f64 = -10.0;
/// EBU Tech 3342 relative gate for loudness range, in LU below the absolutely gated mean.
pub const LRA_RELATIVE_GATE_LU: f64 = -20.0;

const LOUDNESS_OFFSET: f64 = -0.691;
const PCM16_SCALE: f64 = 1.0 / 32768.0;

/// Errors returned by the loudness meter and normalizers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MeterError {
    /// The sample rate is outside `8_000..=384_000` Hz.
    InvalidSampleRate,
    /// The buffer holds no frames.
    EmptyBuffer,
    /// A sample is NaN or infinite.
    NonFiniteSample,
    /// A normalization target is not usable; the payload names the parameter.
    InvalidTarget(&'static str),
    /// The signal has no measurable level for the requested normalization.
    SilentSignal,
}

impl fmt::Display for MeterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSampleRate => write!(
                f,
                "sample rate must be within {MIN_METER_SAMPLE_RATE}..={MAX_METER_SAMPLE_RATE} Hz"
            ),
            Self::EmptyBuffer => write!(f, "buffer holds no frames"),
            Self::NonFiniteSample => write!(f, "buffer contains a non-finite sample"),
            Self::InvalidTarget(what) => write!(f, "invalid normalization target: {what}"),
            Self::SilentSignal => write!(f, "signal is silent or below the absolute gate"),
        }
    }
}

impl std::error::Error for MeterError {}

/// Whole-buffer loudness and level analysis of a stereo signal.
///
/// Level values are linear full-scale amplitudes; `*_dbfs`, `*_dbtp` and `*_lufs` fields are
/// `-inf` for silence.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LoudnessReport {
    pub sample_rate: u32,
    pub frames: usize,
    /// Largest absolute sample value across both channels.
    pub sample_peak: f64,
    pub sample_peak_dbfs: f64,
    /// Largest absolute value of the 4x interpolated signal, never below `sample_peak`.
    pub true_peak: f64,
    pub true_peak_dbtp: f64,
    /// RMS over both channels together.
    pub rms_dbfs: f64,
    /// `sample_peak_dbfs - rms_dbfs`, or `0.0` for silence.
    pub crest_factor_db: f64,
    /// Mean value of the left and right channels.
    pub dc_offset: [f64; 2],
    /// Samples (counted per channel) whose magnitude is at or beyond full scale (`>= 1.0`).
    pub clipped_samples: u64,
    pub momentary_max_lufs: f64,
    pub short_term_max_lufs: f64,
    pub integrated_lufs: f64,
    pub loudness_range_lu: f64,
}

/// Coefficients of one direct-form biquad normalized so that `a0 == 1`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BiquadCoefficients {
    pub b0: f64,
    pub b1: f64,
    pub b2: f64,
    pub a1: f64,
    pub a2: f64,
}

/// BS.1770-4 stage 1 (high-shelf) reference coefficients at 48 kHz.
pub const K_WEIGHT_SHELF_48K: BiquadCoefficients = BiquadCoefficients {
    b0: 1.535_124_859_586_97,
    b1: -2.691_696_189_406_38,
    b2: 1.198_392_810_852_85,
    a1: -1.690_659_293_182_41,
    a2: 0.732_480_774_215_85,
};

/// BS.1770-4 stage 2 (RLB high-pass) reference coefficients at 48 kHz.
pub const K_WEIGHT_HIGHPASS_48K: BiquadCoefficients = BiquadCoefficients {
    b0: 1.0,
    b1: -2.0,
    b2: 1.0,
    a1: -1.990_047_454_833_98,
    a2: 0.990_072_250_366_21,
};

// Analogue prototype of the BS.1770 pre-filter (high shelf) and RLB high-pass. These are the
// parameters that reproduce the 48 kHz reference coefficients under the bilinear transform.
const SHELF_F0: f64 = 1_681.974_450_955_533;
const SHELF_GAIN_DB: f64 = 3.999_843_853_973_347;
const SHELF_Q: f64 = 0.707_175_236_955_419_6;
const SHELF_BAND_EXPONENT: f64 = 0.499_666_774_154_541_6;
const HIGHPASS_F0: f64 = 38.135_470_876_024_44;
const HIGHPASS_Q: f64 = 0.500_327_037_323_877_3;

fn check_sample_rate(sample_rate: u32) -> Result<(), MeterError> {
    if (MIN_METER_SAMPLE_RATE..=MAX_METER_SAMPLE_RATE).contains(&sample_rate) {
        Ok(())
    } else {
        Err(MeterError::InvalidSampleRate)
    }
}

impl BiquadCoefficients {
    /// Bilinear-transform derivation of the BS.1770-4 high-shelf stage for `sample_rate`.
    pub fn k_weight_shelf(sample_rate: u32) -> Result<Self, MeterError> {
        check_sample_rate(sample_rate)?;
        let k = (std::f64::consts::PI * SHELF_F0 / f64::from(sample_rate)).tan();
        let vh = 10f64.powf(SHELF_GAIN_DB / 20.0);
        let vb = vh.powf(SHELF_BAND_EXPONENT);
        let a0 = 1.0 + k / SHELF_Q + k * k;
        Ok(Self {
            b0: (vh + vb * k / SHELF_Q + k * k) / a0,
            b1: 2.0 * (k * k - vh) / a0,
            b2: (vh - vb * k / SHELF_Q + k * k) / a0,
            a1: 2.0 * (k * k - 1.0) / a0,
            a2: (1.0 - k / SHELF_Q + k * k) / a0,
        })
    }

    /// Bilinear-transform derivation of the BS.1770-4 RLB high-pass stage for `sample_rate`.
    ///
    /// Like the reference, the numerator is the unnormalized `[1, -2, 1]`.
    pub fn k_weight_highpass(sample_rate: u32) -> Result<Self, MeterError> {
        check_sample_rate(sample_rate)?;
        let k = (std::f64::consts::PI * HIGHPASS_F0 / f64::from(sample_rate)).tan();
        let a0 = 1.0 + k / HIGHPASS_Q + k * k;
        Ok(Self {
            b0: 1.0,
            b1: -2.0,
            b2: 1.0,
            a1: 2.0 * (k * k - 1.0) / a0,
            a2: (1.0 - k / HIGHPASS_Q + k * k) / a0,
        })
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct BiquadState {
    z1: f64,
    z2: f64,
}

impl BiquadState {
    // Transposed direct form II.
    fn process(&mut self, c: &BiquadCoefficients, x: f64) -> f64 {
        let y = c.b0 * x + self.z1;
        self.z1 = c.b1 * x - c.a1 * y + self.z2;
        self.z2 = c.b2 * x - c.a2 * y;
        y
    }
}

/// Single-channel BS.1770-4 K-weighting filter (high-shelf followed by RLB high-pass).
#[derive(Debug, Clone, PartialEq)]
pub struct KWeightFilter {
    sample_rate: u32,
    shelf: BiquadCoefficients,
    highpass: BiquadCoefficients,
    shelf_state: BiquadState,
    highpass_state: BiquadState,
}

impl KWeightFilter {
    /// Creates a filter for `sample_rate`; 48 kHz uses the exact reference coefficients.
    pub fn new(sample_rate: u32) -> Result<Self, MeterError> {
        check_sample_rate(sample_rate)?;
        let (shelf, highpass) = if sample_rate == 48_000 {
            (K_WEIGHT_SHELF_48K, K_WEIGHT_HIGHPASS_48K)
        } else {
            (
                BiquadCoefficients::k_weight_shelf(sample_rate)?,
                BiquadCoefficients::k_weight_highpass(sample_rate)?,
            )
        };
        Ok(Self {
            sample_rate,
            shelf,
            highpass,
            shelf_state: BiquadState::default(),
            highpass_state: BiquadState::default(),
        })
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// The `(shelf, highpass)` stage coefficients in processing order.
    pub fn coefficients(&self) -> (BiquadCoefficients, BiquadCoefficients) {
        (self.shelf, self.highpass)
    }

    /// Filters one sample.
    pub fn process(&mut self, x: f64) -> f64 {
        let y = self.shelf_state.process(&self.shelf, x);
        self.highpass_state.process(&self.highpass, y)
    }

    /// Clears the filter history.
    pub fn reset(&mut self) {
        self.shelf_state = BiquadState::default();
        self.highpass_state = BiquadState::default();
    }
}

/// Number of interpolation phases of the true-peak oversampler.
pub const TRUE_PEAK_PHASES: usize = 4;
/// Taps per phase of the true-peak oversampler.
pub const TRUE_PEAK_TAPS_PER_PHASE: usize = 12;

/// BS.1770-4 Annex 2 48-tap interpolation filter, split into its four polyphase branches.
pub const TRUE_PEAK_COEFFICIENTS: [[f64; TRUE_PEAK_TAPS_PER_PHASE]; TRUE_PEAK_PHASES] = [
    [
        0.001_708_984_375_0,
        0.010_986_328_125_0,
        -0.019_653_320_312_5,
        0.033_203_125_000_0,
        -0.059_448_242_187_5,
        0.137_329_101_562_5,
        0.972_167_968_750_0,
        -0.102_294_921_875_0,
        0.047_607_421_875_0,
        -0.026_611_328_125_0,
        0.014_892_578_125_0,
        -0.008_300_781_250_0,
    ],
    [
        -0.029_174_804_687_5,
        0.029_296_875_000_0,
        -0.051_757_812_500_0,
        0.089_111_328_125_0,
        -0.166_503_906_250_0,
        0.465_087_890_625_0,
        0.779_785_156_250_0,
        -0.200_317_382_812_5,
        0.101_562_500_000_0,
        -0.058_227_539_062_5,
        0.033_081_054_687_5,
        -0.018_920_898_437_5,
    ],
    [
        -0.018_920_898_437_5,
        0.033_081_054_687_5,
        -0.058_227_539_062_5,
        0.101_562_500_000_0,
        -0.200_317_382_812_5,
        0.779_785_156_250_0,
        0.465_087_890_625_0,
        -0.166_503_906_250_0,
        0.089_111_328_125_0,
        -0.051_757_812_500_0,
        0.029_296_875_000_0,
        -0.029_174_804_687_5,
    ],
    [
        -0.008_300_781_250_0,
        0.014_892_578_125_0,
        -0.026_611_328_125_0,
        0.047_607_421_875_0,
        -0.102_294_921_875_0,
        0.972_167_968_750_0,
        0.137_329_101_562_5,
        -0.059_448_242_187_5,
        0.033_203_125_000_0,
        -0.019_653_320_312_5,
        0.010_986_328_125_0,
        0.001_708_984_375_0,
    ],
];

/// Single-channel 4x oversampling true-peak detector (BS.1770-4 Annex 2).
///
/// The running peak covers both the original samples and every interpolated phase.
#[derive(Debug, Clone, PartialEq)]
pub struct TruePeakDetector {
    history: [f64; TRUE_PEAK_TAPS_PER_PHASE],
    head: usize,
    peak: f64,
}

impl Default for TruePeakDetector {
    fn default() -> Self {
        Self::new()
    }
}

impl TruePeakDetector {
    pub fn new() -> Self {
        Self {
            history: [0.0; TRUE_PEAK_TAPS_PER_PHASE],
            head: 0,
            peak: 0.0,
        }
    }

    /// Pushes one input sample and returns the largest magnitude among it and the four
    /// interpolated outputs it completes.
    pub fn process(&mut self, x: f64) -> f64 {
        self.head = (self.head + TRUE_PEAK_TAPS_PER_PHASE - 1) % TRUE_PEAK_TAPS_PER_PHASE;
        self.history[self.head] = x;
        let mut local = x.abs();
        for phase in &TRUE_PEAK_COEFFICIENTS {
            let mut acc = 0.0;
            for (k, h) in phase.iter().enumerate() {
                acc += h * self.history[(self.head + k) % TRUE_PEAK_TAPS_PER_PHASE];
            }
            local = local.max(acc.abs());
        }
        self.peak = self.peak.max(local);
        local
    }

    /// Feeds zeros through the interpolator so the samples at the end of the signal are
    /// fully reconstructed, and returns the running peak.
    pub fn flush(&mut self) -> f64 {
        for _ in 0..TRUE_PEAK_TAPS_PER_PHASE {
            self.process(0.0);
        }
        self.peak
    }

    /// Largest magnitude seen since creation or the last reset.
    pub fn peak(&self) -> f64 {
        self.peak
    }

    pub fn reset(&mut self) {
        *self = Self::new();
    }
}

fn gain_to_db(linear: f64) -> f64 {
    if linear > 0.0 {
        20.0 * linear.log10()
    } else {
        f64::NEG_INFINITY
    }
}

fn energy_to_lufs(energy: f64) -> f64 {
    if energy > 0.0 {
        LOUDNESS_OFFSET + 10.0 * energy.log10()
    } else {
        f64::NEG_INFINITY
    }
}

fn lufs_to_energy(lufs: f64) -> f64 {
    10f64.powf((lufs - LOUDNESS_OFFSET) / 10.0)
}

fn samples_for(sample_rate: u32, seconds: f64) -> usize {
    (f64::from(sample_rate) * seconds).round() as usize
}

/// Mean-square energy of every complete `window`-frame block on a `hop` grid, or a single
/// full-buffer block when the buffer is shorter than one window.
fn block_energies(prefix: &[f64], window: usize, hop: usize) -> Vec<f64> {
    let frames = prefix.len() - 1;
    if frames < window {
        return vec![prefix[frames] / frames as f64];
    }
    (0..=(frames - window) / hop)
        .map(|j| {
            let start = j * hop;
            ((prefix[start + window] - prefix[start]) / window as f64).max(0.0)
        })
        .collect()
}

fn gated_mean(energies: &[f64], threshold_lufs: f64) -> Option<f64> {
    let threshold = lufs_to_energy(threshold_lufs);
    let (sum, count) = energies
        .iter()
        .filter(|&&e| e > threshold)
        .fold((0.0, 0usize), |(s, n), &e| (s + e, n + 1));
    (count > 0).then(|| sum / count as f64)
}

/// BS.1770-4 dual-gated integrated loudness of 400 ms gating blocks.
fn integrated_loudness(block_energy: &[f64]) -> f64 {
    let Some(abs_mean) = gated_mean(block_energy, ABSOLUTE_GATE_LKFS) else {
        return f64::NEG_INFINITY;
    };
    let relative = energy_to_lufs(abs_mean) + INTEGRATED_RELATIVE_GATE_LU;
    let threshold = relative.max(ABSOLUTE_GATE_LKFS);
    gated_mean(block_energy, threshold).map_or(f64::NEG_INFINITY, energy_to_lufs)
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    let rank = p * (sorted.len() - 1) as f64;
    let lo = rank.floor() as usize;
    let hi = rank.ceil() as usize;
    sorted[lo] + (sorted[hi] - sorted[lo]) * (rank - lo as f64)
}

/// EBU Tech 3342 loudness range of short-term blocks.
fn loudness_range(short_term_energy: &[f64]) -> f64 {
    let Some(abs_mean) = gated_mean(short_term_energy, ABSOLUTE_GATE_LKFS) else {
        return 0.0;
    };
    let threshold = (energy_to_lufs(abs_mean) + LRA_RELATIVE_GATE_LU).max(ABSOLUTE_GATE_LKFS);
    let threshold_energy = lufs_to_energy(threshold);
    let mut gated: Vec<f64> = short_term_energy
        .iter()
        .filter(|&&e| e > threshold_energy)
        .map(|&e| energy_to_lufs(e))
        .collect();
    if gated.len() < 2 {
        return 0.0;
    }
    gated.sort_by(f64::total_cmp);
    percentile(&gated, 0.95) - percentile(&gated, 0.10)
}

/// Measures a stereo buffer of full-scale `f64` samples.
pub fn measure_stereo(
    samples: &[[f64; 2]],
    sample_rate: u32,
) -> Result<LoudnessReport, MeterError> {
    check_sample_rate(sample_rate)?;
    if samples.is_empty() {
        return Err(MeterError::EmptyBuffer);
    }
    if samples.iter().flatten().any(|s| !s.is_finite()) {
        return Err(MeterError::NonFiniteSample);
    }

    let frames = samples.len();
    let mut k_filters = [
        KWeightFilter::new(sample_rate)?,
        KWeightFilter::new(sample_rate)?,
    ];
    let mut tp = [TruePeakDetector::new(), TruePeakDetector::new()];
    let mut prefix = Vec::with_capacity(frames + 1);
    prefix.push(0.0);
    let mut running = 0.0;
    let mut sample_peak = 0.0_f64;
    let mut sq_sum = 0.0;
    let mut sums = [0.0; 2];
    let mut clipped_samples = 0u64;

    for frame in samples {
        let mut weighted = 0.0;
        for ch in 0..2 {
            let x = frame[ch];
            let k = k_filters[ch].process(x);
            weighted += k * k;
            tp[ch].process(x);
            sample_peak = sample_peak.max(x.abs());
            sq_sum += x * x;
            sums[ch] += x;
            if x.abs() >= 1.0 {
                clipped_samples += 1;
            }
        }
        running += weighted;
        prefix.push(running);
    }
    let true_peak = tp[0].flush().max(tp[1].flush()).max(sample_peak);

    let momentary = block_energies(
        &prefix,
        samples_for(sample_rate, 0.4),
        samples_for(sample_rate, 0.1),
    );
    let short_term = block_energies(
        &prefix,
        samples_for(sample_rate, 3.0),
        samples_for(sample_rate, 0.1),
    );
    let max_lufs = |e: &[f64]| energy_to_lufs(e.iter().copied().fold(0.0, f64::max));
    let integrated_lufs = integrated_loudness(&momentary);
    let has_two_blocks = frames >= samples_for(sample_rate, 3.0) && short_term.len() >= 2;
    let loudness_range_lu = if has_two_blocks {
        loudness_range(&short_term)
    } else {
        0.0
    };

    let rms = (sq_sum / (2.0 * frames as f64)).sqrt();
    let sample_peak_dbfs = gain_to_db(sample_peak);
    let rms_dbfs = gain_to_db(rms);
    let crest_factor_db = if sample_peak > 0.0 && rms > 0.0 {
        sample_peak_dbfs - rms_dbfs
    } else {
        0.0
    };

    Ok(LoudnessReport {
        sample_rate,
        frames,
        sample_peak,
        sample_peak_dbfs,
        true_peak,
        true_peak_dbtp: gain_to_db(true_peak),
        rms_dbfs,
        crest_factor_db,
        dc_offset: [sums[0] / frames as f64, sums[1] / frames as f64],
        clipped_samples,
        momentary_max_lufs: max_lufs(&momentary),
        short_term_max_lufs: max_lufs(&short_term),
        integrated_lufs,
        loudness_range_lu,
    })
}

/// Measures signed 16-bit stereo PCM, scaling each code by `1 / 32768` (the project PCM scale).
pub fn measure_pcm16(pcm: &[[i16; 2]], sample_rate: u32) -> Result<LoudnessReport, MeterError> {
    let samples: Vec<[f64; 2]> = pcm
        .iter()
        .map(|f| [f64::from(f[0]) * PCM16_SCALE, f64::from(f[1]) * PCM16_SCALE])
        .collect();
    measure_stereo(&samples, sample_rate)
}

fn apply_gain(samples: &[[f64; 2]], gain: f64) -> Vec<[f64; 2]> {
    samples.iter().map(|f| [f[0] * gain, f[1] * gain]).collect()
}

/// Scales `samples` so their integrated loudness reaches `target_lufs`.
///
/// With `max_true_peak_dbtp`, the gain is reduced if needed so the output true peak does not
/// exceed `10^(max_true_peak_dbtp / 20)`. Returns the output and the applied gain in dB.
/// A signal whose integrated loudness is gated out entirely yields `SilentSignal`.
pub fn normalize_to_lufs(
    samples: &[[f64; 2]],
    sample_rate: u32,
    target_lufs: f64,
    max_true_peak_dbtp: Option<f64>,
) -> Result<(Vec<[f64; 2]>, f64), MeterError> {
    if !target_lufs.is_finite() {
        return Err(MeterError::InvalidTarget("target_lufs must be finite"));
    }
    if max_true_peak_dbtp.is_some_and(|c| !c.is_finite()) {
        return Err(MeterError::InvalidTarget(
            "max_true_peak_dbtp must be finite",
        ));
    }
    let report = measure_stereo(samples, sample_rate)?;
    if !report.integrated_lufs.is_finite() {
        return Err(MeterError::SilentSignal);
    }
    let mut gain = 10f64.powf((target_lufs - report.integrated_lufs) / 20.0);
    if let Some(ceiling_db) = max_true_peak_dbtp {
        let ceiling = 10f64.powf(ceiling_db / 20.0);
        gain = gain.min(ceiling / report.true_peak);
    }
    Ok((apply_gain(samples, gain), gain_to_db(gain)))
}

/// Scales `samples` so their true peak equals `target_dbtp`. Returns the output and the
/// applied gain in dB. An all-zero signal yields `SilentSignal`.
pub fn normalize_to_true_peak(
    samples: &[[f64; 2]],
    sample_rate: u32,
    target_dbtp: f64,
) -> Result<(Vec<[f64; 2]>, f64), MeterError> {
    if !target_dbtp.is_finite() {
        return Err(MeterError::InvalidTarget("target_dbtp must be finite"));
    }
    let report = measure_stereo(samples, sample_rate)?;
    if report.true_peak <= 0.0 {
        return Err(MeterError::SilentSignal);
    }
    let gain = 10f64.powf(target_dbtp / 20.0) / report.true_peak;
    Ok((apply_gain(samples, gain), gain_to_db(gain)))
}
