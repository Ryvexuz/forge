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

/// Transposed BS.1770-4 true-peak coefficients: `TRUE_PEAK_COEFFS_T[tap][phase]`.
const TRUE_PEAK_COEFFS_T: [[f64; TRUE_PEAK_PHASES]; TRUE_PEAK_TAPS_PER_PHASE] = {
    let mut t = [[0.0_f64; TRUE_PEAK_PHASES]; TRUE_PEAK_TAPS_PER_PHASE];
    let mut k = 0;
    while k < TRUE_PEAK_TAPS_PER_PHASE {
        let mut p = 0;
        while p < TRUE_PEAK_PHASES {
            t[k][p] = TRUE_PEAK_COEFFICIENTS[p][k];
            p += 1;
        }
        k += 1;
    }
    t
};

/// Single-channel 4x oversampling true-peak detector (BS.1770-4 Annex 2).
///
/// The running peak covers both the original samples and every interpolated phase.
#[derive(Debug, Clone, PartialEq)]
pub struct TruePeakDetector {
    /// Mirrored history `[0..24]` so `&history[head..head + 12]` is always contiguous.
    history: [f64; TRUE_PEAK_TAPS_PER_PHASE * 2],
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
            history: [0.0; TRUE_PEAK_TAPS_PER_PHASE * 2],
            head: 0,
            peak: 0.0,
        }
    }

    #[inline]
    fn push_sample(&mut self, x: f64) -> &[f64; TRUE_PEAK_TAPS_PER_PHASE] {
        self.head = if self.head == 0 {
            TRUE_PEAK_TAPS_PER_PHASE - 1
        } else {
            self.head - 1
        };
        self.history[self.head] = x;
        self.history[self.head + TRUE_PEAK_TAPS_PER_PHASE] = x;
        self.history[self.head..self.head + TRUE_PEAK_TAPS_PER_PHASE]
            .try_into()
            .unwrap()
    }

    #[inline]
    fn eval_phases_scalar(win: &[f64; TRUE_PEAK_TAPS_PER_PHASE], x: f64) -> f64 {
        let mut a0 = 0.0;
        let mut a1 = 0.0;
        let mut a2 = 0.0;
        let mut a3 = 0.0;
        for k in 0..TRUE_PEAK_TAPS_PER_PHASE {
            let s = win[k];
            let c = &TRUE_PEAK_COEFFS_T[k];
            a0 += s * c[0];
            a1 += s * c[1];
            a2 += s * c[2];
            a3 += s * c[3];
        }
        x.abs()
            .max(a0.abs())
            .max(a1.abs())
            .max(a2.abs())
            .max(a3.abs())
    }

    /// Pushes one input sample and returns the largest magnitude among it and the four
    /// interpolated outputs it completes.
    pub fn process(&mut self, x: f64) -> f64 {
        let win = self.push_sample(x);
        let local = Self::eval_phases_scalar(win, x);
        self.peak = self.peak.max(local);
        local
    }

    /// Processes a stereo interleaved slice for channel `ch` (`0` or `1`), updating `self.peak`.
    fn process_stereo_channel(&mut self, samples: &[[f64; 2]], ch: usize) {
        #[cfg(target_arch = "x86_64")]
        if std::arch::is_x86_feature_detected!("avx2") && std::arch::is_x86_feature_detected!("fma")
        {
            // SAFETY: Runtime feature check confirmed AVX2 and FMA support.
            unsafe {
                self.process_stereo_channel_avx2(samples, ch);
            }
            return;
        }
        self.process_stereo_channel_scalar(samples, ch);
    }

    fn process_stereo_channel_scalar(&mut self, samples: &[[f64; 2]], ch: usize) {
        let mut peak = self.peak;
        for frame in samples {
            let x = frame[ch];
            let win = self.push_sample(x);
            let local = Self::eval_phases_scalar(win, x);
            peak = peak.max(local);
        }
        self.peak = peak;
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2", enable = "fma")]
    unsafe fn process_stereo_channel_avx2(&mut self, samples: &[[f64; 2]], ch: usize) {
        use core::arch::x86_64::{
            _mm256_andnot_pd, _mm256_fmadd_pd, _mm256_loadu_pd, _mm256_max_pd, _mm256_mul_pd,
            _mm256_set1_pd, _mm256_storeu_pd,
        };
        let sign_mask = _mm256_set1_pd(-0.0_f64);
        let mut max_vec = _mm256_set1_pd(self.peak);
        let mut sample_peak = self.peak;

        // Preload all 12 transposed coefficient rows (each 4x f64) into registers.
        // SAFETY: `TRUE_PEAK_COEFFS_T` has 12 rows of 4 `f64`s (32 bytes each).
        let (c0, c1, c2, c3, c4, c5, c6, c7, c8, c9, c10, c11) = unsafe {
            (
                _mm256_loadu_pd(TRUE_PEAK_COEFFS_T[0].as_ptr()),
                _mm256_loadu_pd(TRUE_PEAK_COEFFS_T[1].as_ptr()),
                _mm256_loadu_pd(TRUE_PEAK_COEFFS_T[2].as_ptr()),
                _mm256_loadu_pd(TRUE_PEAK_COEFFS_T[3].as_ptr()),
                _mm256_loadu_pd(TRUE_PEAK_COEFFS_T[4].as_ptr()),
                _mm256_loadu_pd(TRUE_PEAK_COEFFS_T[5].as_ptr()),
                _mm256_loadu_pd(TRUE_PEAK_COEFFS_T[6].as_ptr()),
                _mm256_loadu_pd(TRUE_PEAK_COEFFS_T[7].as_ptr()),
                _mm256_loadu_pd(TRUE_PEAK_COEFFS_T[8].as_ptr()),
                _mm256_loadu_pd(TRUE_PEAK_COEFFS_T[9].as_ptr()),
                _mm256_loadu_pd(TRUE_PEAK_COEFFS_T[10].as_ptr()),
                _mm256_loadu_pd(TRUE_PEAK_COEFFS_T[11].as_ptr()),
            )
        };

        let mut head = self.head;
        let hist = &mut self.history;
        for frame in samples {
            let x = frame[ch];
            sample_peak = sample_peak.max(x.abs());
            head = if head == 0 {
                TRUE_PEAK_TAPS_PER_PHASE - 1
            } else {
                head - 1
            };
            hist[head] = x;
            hist[head + TRUE_PEAK_TAPS_PER_PHASE] = x;
            let w = &hist[head..head + TRUE_PEAK_TAPS_PER_PHASE];
            let mut acc = _mm256_mul_pd(_mm256_set1_pd(w[0]), c0);
            acc = _mm256_fmadd_pd(_mm256_set1_pd(w[1]), c1, acc);
            acc = _mm256_fmadd_pd(_mm256_set1_pd(w[2]), c2, acc);
            acc = _mm256_fmadd_pd(_mm256_set1_pd(w[3]), c3, acc);
            acc = _mm256_fmadd_pd(_mm256_set1_pd(w[4]), c4, acc);
            acc = _mm256_fmadd_pd(_mm256_set1_pd(w[5]), c5, acc);
            acc = _mm256_fmadd_pd(_mm256_set1_pd(w[6]), c6, acc);
            acc = _mm256_fmadd_pd(_mm256_set1_pd(w[7]), c7, acc);
            acc = _mm256_fmadd_pd(_mm256_set1_pd(w[8]), c8, acc);
            acc = _mm256_fmadd_pd(_mm256_set1_pd(w[9]), c9, acc);
            acc = _mm256_fmadd_pd(_mm256_set1_pd(w[10]), c10, acc);
            acc = _mm256_fmadd_pd(_mm256_set1_pd(w[11]), c11, acc);
            let abs_acc = _mm256_andnot_pd(sign_mask, acc);
            max_vec = _mm256_max_pd(max_vec, abs_acc);
        }
        self.head = head;
        let mut lanes = [0.0_f64; 4];
        // SAFETY: `lanes` has 4 `f64` elements.
        unsafe { _mm256_storeu_pd(lanes.as_mut_ptr(), max_vec) };
        self.peak = sample_peak
            .max(lanes[0])
            .max(lanes[1])
            .max(lanes[2])
            .max(lanes[3]);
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
    for frame in samples {
        if !(frame[0].is_finite() && frame[1].is_finite()) {
            return Err(MeterError::NonFiniteSample);
        }
    }

    let frames = samples.len();
    let k_template = KWeightFilter::new(sample_rate)?;
    let (shelf, highpass) = k_template.coefficients();

    let mom_win = samples_for(sample_rate, 0.4);
    let st_win = samples_for(sample_rate, 3.0);
    let hop = samples_for(sample_rate, 0.1);
    let use_hop_prefix =
        hop > 0 && mom_win.is_multiple_of(hop) && st_win.is_multiple_of(hop) && frames >= mom_win;

    let mut hop_prefix = if use_hop_prefix {
        let mut v = Vec::with_capacity(frames / hop + 2);
        v.push(0.0_f64);
        v
    } else {
        Vec::new()
    };
    let mut full_prefix = if use_hop_prefix {
        Vec::new()
    } else {
        let mut v = Vec::with_capacity(frames + 1);
        v.push(0.0_f64);
        v
    };

    let mut running = 0.0_f64;
    let mut sample_peak = 0.0_f64;
    let mut sq_sum = 0.0_f64;
    let mut sum_l = 0.0_f64;
    let mut sum_r = 0.0_f64;
    let mut clipped_samples = 0u64;

    // Pass 1: K-weighting (SSE2 stereo on x86_64) + sample stats + prefix energy sums.
    let mut sh_z1_l = 0.0_f64;
    let mut sh_z2_l = 0.0_f64;
    let mut sh_z1_r = 0.0_f64;
    let mut sh_z2_r = 0.0_f64;
    let mut hp_z1_l = 0.0_f64;
    let mut hp_z2_l = 0.0_f64;
    let mut hp_z1_r = 0.0_f64;
    let mut hp_z2_r = 0.0_f64;

    if use_hop_prefix {
        let mut hop_rem = hop;
        for frame in samples {
            let xl = frame[0];
            let xr = frame[1];

            let sl = shelf.b0 * xl + sh_z1_l;
            sh_z1_l = shelf.b1 * xl - shelf.a1 * sl + sh_z2_l;
            sh_z2_l = shelf.b2 * xl - shelf.a2 * sl;
            let kl = highpass.b0 * sl + hp_z1_l;
            hp_z1_l = highpass.b1 * sl - highpass.a1 * kl + hp_z2_l;
            hp_z2_l = highpass.b2 * sl - highpass.a2 * kl;

            let sr_v = shelf.b0 * xr + sh_z1_r;
            sh_z1_r = shelf.b1 * xr - shelf.a1 * sr_v + sh_z2_r;
            sh_z2_r = shelf.b2 * xr - shelf.a2 * sr_v;
            let kr = highpass.b0 * sr_v + hp_z1_r;
            hp_z1_r = highpass.b1 * sr_v - highpass.a1 * kr + hp_z2_r;
            hp_z2_r = highpass.b2 * sr_v - highpass.a2 * kr;

            running += kl * kl + kr * kr;
            let al = xl.abs();
            let ar = xr.abs();
            sample_peak = sample_peak.max(al).max(ar);
            sq_sum += xl * xl + xr * xr;
            sum_l += xl;
            sum_r += xr;
            clipped_samples += u64::from(al >= 1.0) + u64::from(ar >= 1.0);

            hop_rem -= 1;
            if hop_rem == 0 {
                hop_prefix.push(running);
                hop_rem = hop;
            }
        }
    } else {
        for frame in samples {
            let xl = frame[0];
            let xr = frame[1];

            let sl = shelf.b0 * xl + sh_z1_l;
            sh_z1_l = shelf.b1 * xl - shelf.a1 * sl + sh_z2_l;
            sh_z2_l = shelf.b2 * xl - shelf.a2 * sl;
            let kl = highpass.b0 * sl + hp_z1_l;
            hp_z1_l = highpass.b1 * sl - highpass.a1 * kl + hp_z2_l;
            hp_z2_l = highpass.b2 * sl - highpass.a2 * kl;

            let sr_v = shelf.b0 * xr + sh_z1_r;
            sh_z1_r = shelf.b1 * xr - shelf.a1 * sr_v + sh_z2_r;
            sh_z2_r = shelf.b2 * xr - shelf.a2 * sr_v;
            let kr = highpass.b0 * sr_v + hp_z1_r;
            hp_z1_r = highpass.b1 * sr_v - highpass.a1 * kr + hp_z2_r;
            hp_z2_r = highpass.b2 * sr_v - highpass.a2 * kr;

            running += kl * kl + kr * kr;
            full_prefix.push(running);
            let al = xl.abs();
            let ar = xr.abs();
            sample_peak = sample_peak.max(al).max(ar);
            sq_sum += xl * xl + xr * xr;
            sum_l += xl;
            sum_r += xr;
            clipped_samples += u64::from(al >= 1.0) + u64::from(ar >= 1.0);
        }
    }

    // Pass 2: 4x oversampled true-peak detection (AVX2+FMA per channel with scalar fallback).
    let mut tp_l = TruePeakDetector::new();
    let mut tp_r = TruePeakDetector::new();
    tp_l.process_stereo_channel(samples, 0);
    tp_r.process_stereo_channel(samples, 1);
    let true_peak = tp_l.flush().max(tp_r.flush()).max(sample_peak);

    let (momentary, short_term) = if use_hop_prefix {
        let mom_hops = mom_win / hop;
        let st_hops = st_win / hop;
        let n_hops = hop_prefix.len() - 1;
        let mom: Vec<f64> = (0..=(n_hops - mom_hops))
            .map(|j| ((hop_prefix[j + mom_hops] - hop_prefix[j]) / mom_win as f64).max(0.0))
            .collect();
        let st: Vec<f64> = if frames < st_win {
            vec![running / frames as f64]
        } else {
            (0..=(n_hops - st_hops))
                .map(|j| ((hop_prefix[j + st_hops] - hop_prefix[j]) / st_win as f64).max(0.0))
                .collect()
        };
        (mom, st)
    } else {
        (
            block_energies(&full_prefix, mom_win, hop),
            block_energies(&full_prefix, st_win, hop),
        )
    };

    let max_lufs = |e: &[f64]| energy_to_lufs(e.iter().copied().fold(0.0, f64::max));
    let integrated_lufs = integrated_loudness(&momentary);
    let has_two_blocks = frames >= st_win && short_term.len() >= 2;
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
        dc_offset: [sum_l / frames as f64, sum_r / frames as f64],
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn true_peak_avx2_matches_scalar_path() {
        let samples: Vec<[f64; 2]> = (0..4096)
            .map(|i| {
                let t = i as f64;
                [
                    (t * std::f64::consts::FRAC_PI_4).sin() * 0.9,
                    (t * 1.123_456).cos() * 0.85,
                ]
            })
            .collect();
        for ch in 0..2 {
            let mut scalar = TruePeakDetector::new();
            scalar.process_stereo_channel_scalar(&samples, ch);
            let s_peak = scalar.flush();

            #[cfg(target_arch = "x86_64")]
            if std::arch::is_x86_feature_detected!("avx2")
                && std::arch::is_x86_feature_detected!("fma")
            {
                let mut avx2 = TruePeakDetector::new();
                // SAFETY: Runtime check confirmed AVX2+FMA.
                unsafe {
                    avx2.process_stereo_channel_avx2(&samples, ch);
                }
                let a_peak = avx2.flush();
                assert!(
                    (a_peak - s_peak).abs() < 1e-13,
                    "ch={ch} avx2={a_peak} scalar={s_peak}"
                );
            }
        }
    }
}
