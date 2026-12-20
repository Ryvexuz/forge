//! ITU-R BS.1770-4 / EBU R128 loudness and true-peak measurement.
//!
//! Implements K-weighting (two cascaded `f64` biquad stages derived via the
//! bilinear transform for arbitrary sample rates in `[8_000, 384_000]` Hz),
//! 400 ms momentary blocks with 75% overlap (100 ms hop), 3 s short-term
//! blocks, two-stage gating for integrated loudness (`-70 LUFS` absolute,
//! `-10 LU` relative) and Loudness Range (`-70 LUFS` absolute, `-20 LU`
//! relative, 10th-95th percentile per EBU Tech 3342), sample peak, and a
//! deterministic 4x polyphase windowed-sinc FIR true-peak approximation.

use std::f64::consts::PI;
use std::fmt;

/// Minimum supported audio sample rate in Hz.
pub const MIN_SAMPLE_RATE: u32 = 8_000;

/// Maximum supported audio sample rate in Hz.
pub const MAX_SAMPLE_RATE: u32 = 384_000;

/// ITU-R BS.1770-4 / EBU R128 absolute gating threshold in LUFS.
pub const ABSOLUTE_GATE_LUFS: f64 = -70.0;

/// ITU-R BS.1770-4 integrated loudness relative gating offset in LU.
pub const INTEGRATED_RELATIVE_GATE_LU: f64 = -10.0;

/// EBU Tech 3342 Loudness Range (LRA) relative gating offset in LU.
pub const LRA_RELATIVE_GATE_LU: f64 = -20.0;

/// Number of 100 ms sub-blocks per 400 ms momentary block (75% overlap).
const SUBBLOCKS_PER_MOMENTARY: usize = 4;

/// Number of 100 ms sub-blocks per 3 s short-term block.
const SUBBLOCKS_PER_SHORT_TERM: usize = 30;

/// Number of FIR taps per polyphase branch in the 4x true-peak interpolator (48 taps total).
const TRUE_PEAK_TAPS: usize = 12;

/// ITU-R BS.1770-4 Stage 1 (pre-filter high-shelf) analog prototype parameters.
const STAGE1_F0_HZ: f64 = 1_681.974_450_955_533;
const STAGE1_GAIN_DB: f64 = 3.999_843_853_973_347;
const STAGE1_Q: f64 = 0.707_175_236_955_419_6;
const STAGE1_VB_EXPONENT: f64 = 0.499_666_774_154_541_6;

/// ITU-R BS.1770-4 Stage 2 (RLB high-pass) analog prototype parameters.
const STAGE2_F0_HZ: f64 = 38.135_470_876_024_44;
const STAGE2_Q: f64 = 0.500_327_037_323_877_3;

/// BS.1770-4 loudness offset constant (`-0.691` dB cancels K-weighting gain at ~997 Hz).
const BS1770_OFFSET_DB: f64 = -0.691;

/// Fixed 4x polyphase Blackman-windowed sinc FIR coefficients for the three
/// fractional phases (`+1/4`, `+2/4`, `+3/4` sample offsets).
///
/// Phase 0 (`+0/4`) is an exact unit impulse at the center tap, so the raw
/// input sample peak is always a lower bound on the 4x true-peak estimate.
/// Each phase is normalized to exact unity DC gain, and phases 1/3 are exact
/// mirror images while phase 2 is strictly symmetric for bit-identical
/// cross-platform determinism.
const TRUE_PEAK_PHASE_1: [f64; TRUE_PEAK_TAPS] = [
    -6.270_763_119_983_648e-4,
    5.025_878_191_616_284e-3,
    -1.921_291_071_994_506_5e-2,
    5.548_871_098_145_974e-2,
    -1.507_597_506_895_704_8e-1,
    8.938_803_894_347_741e-1,
    2.816_103_162_584_527e-1,
    -9.049_110_527_107_501e-2,
    3.338_777_621_861_941_5e-2,
    -1.032_750_504_749_201_6e-2,
    2.086_005_593_157_235_7e-3,
    -6.072_863_799_862_767_5e-5,
];

const TRUE_PEAK_PHASE_2: [f64; TRUE_PEAK_TAPS] = [
    -3.656_163_281_706_063_4e-4,
    4.698_854_947_031_844e-3,
    -2.012_156_102_086_080_6e-2,
    6.111_506_689_696_101_5e-2,
    -1.641_083_815_398_345_4e-1,
    6.187_816_370_448_73e-1,
    6.187_816_370_448_73e-1,
    -1.641_083_815_398_345_4e-1,
    6.111_506_689_696_101_5e-2,
    -2.012_156_102_086_080_6e-2,
    4.698_854_947_031_844e-3,
    -3.656_163_281_706_063_4e-4,
];

const TRUE_PEAK_PHASE_3: [f64; TRUE_PEAK_TAPS] = [
    -6.072_863_799_862_767_5e-5,
    2.086_005_593_157_235_7e-3,
    -1.032_750_504_749_201_6e-2,
    3.338_777_621_861_941_5e-2,
    -9.049_110_527_107_501e-2,
    2.816_103_162_584_527e-1,
    8.938_803_894_347_741e-1,
    -1.507_597_506_895_704_8e-1,
    5.548_871_098_145_974e-2,
    -1.921_291_071_994_506_5e-2,
    5.025_878_191_616_284e-3,
    -6.270_763_119_983_648e-4,
];

const TRUE_PEAK_PHASES: [[f64; TRUE_PEAK_TAPS]; 3] =
    [TRUE_PEAK_PHASE_1, TRUE_PEAK_PHASE_2, TRUE_PEAK_PHASE_3];

/// Channel assignment governing ITU-R BS.1770-4 loudness weighting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ChannelRole {
    /// Front left channel (weight `1.0`).
    Left,
    /// Front right channel (weight `1.0`).
    Right,
    /// Front center channel (weight `1.0`).
    Center,
    /// Left surround channel (weight `1.41`, approx +1.5 dB).
    LeftSurround,
    /// Right surround channel (weight `1.41`, approx +1.5 dB).
    RightSurround,
    /// Low-frequency effects channel (weight `0.0`, excluded from loudness).
    Lfe,
}

impl ChannelRole {
    /// ITU-R BS.1770-4 channel power weighting factor `G_i`.
    #[must_use]
    pub const fn weight(self) -> f64 {
        match self {
            Self::Left | Self::Right | Self::Center => 1.0,
            Self::LeftSurround | Self::RightSurround => 1.41,
            Self::Lfe => 0.0,
        }
    }
}

/// Validation and input errors produced by [`LoudnessMeter`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoudnessError {
    /// Sample rate is outside `[MIN_SAMPLE_RATE, MAX_SAMPLE_RATE]`.
    UnsupportedSampleRate(u32),
    /// Channel layout slice was empty.
    EmptyChannels,
    /// Interleaved sample slice length is not an exact multiple of the channel count.
    InvalidInterleavedLength { len: usize, channels: usize },
    /// Input buffer contained a `NaN` or infinite sample at `index`.
    NonFiniteSample { index: usize },
}

impl fmt::Display for LoudnessError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedSampleRate(sr) => write!(
                f,
                "unsupported sample rate {sr} Hz (expected [{MIN_SAMPLE_RATE}, {MAX_SAMPLE_RATE}])"
            ),
            Self::EmptyChannels => write!(f, "loudness meter requires at least one channel"),
            Self::InvalidInterleavedLength { len, channels } => write!(
                f,
                "interleaved sample count {len} is not a multiple of channel count {channels}"
            ),
            Self::NonFiniteSample { index } => {
                write!(f, "non-finite audio sample at index {index}")
            }
        }
    }
}

impl std::error::Error for LoudnessError {}

/// Normalized direct-form biquad filter coefficients (`a0 = 1.0`).
///
/// Represents the transfer function
/// `H(z) = (b0 + b1 * z^-1 + b2 * z^-2) / (1 + a1 * z^-1 + a2 * z^-2)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BiquadCoeffs {
    pub b0: f64,
    pub b1: f64,
    pub b2: f64,
    pub a1: f64,
    pub a2: f64,
}

/// Computes the two ITU-R BS.1770-4 K-weighting biquad stages `(stage1_shelf, stage2_rlb_hp)`
/// for `sample_rate` via the bilinear transform.
///
/// At 48 kHz the resulting coefficients match the ITU-R BS.1770-4 tables to
/// better than `1e-12`.
pub fn k_weighting_coeffs(sample_rate: u32) -> Result<(BiquadCoeffs, BiquadCoeffs), LoudnessError> {
    if !(MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&sample_rate) {
        return Err(LoudnessError::UnsupportedSampleRate(sample_rate));
    }

    let fs = f64::from(sample_rate);

    // Stage 1: Acoustic head-model high-shelf pre-filter.
    let k1 = (PI * STAGE1_F0_HZ / fs).tan();
    let k1_sq = k1 * k1;
    let vh = 10.0_f64.powf(STAGE1_GAIN_DB / 20.0);
    let vb = vh.powf(STAGE1_VB_EXPONENT);
    let a0_1 = 1.0 + k1 / STAGE1_Q + k1_sq;
    let stage1 = BiquadCoeffs {
        b0: (vh + vb * k1 / STAGE1_Q + k1_sq) / a0_1,
        b1: 2.0 * (k1_sq - vh) / a0_1,
        b2: (vh - vb * k1 / STAGE1_Q + k1_sq) / a0_1,
        a1: 2.0 * (k1_sq - 1.0) / a0_1,
        a2: (1.0 - k1 / STAGE1_Q + k1_sq) / a0_1,
    };

    // Stage 2: Revised Low-frequency B-weighting (RLB) high-pass filter.
    let k2 = (PI * STAGE2_F0_HZ / fs).tan();
    let k2_sq = k2 * k2;
    let a0_2 = 1.0 + k2 / STAGE2_Q + k2_sq;
    let stage2 = BiquadCoeffs {
        b0: 1.0,
        b1: -2.0,
        b2: 1.0,
        a1: 2.0 * (k2_sq - 1.0) / a0_2,
        a2: (1.0 - k2 / STAGE2_Q + k2_sq) / a0_2,
    };

    Ok((stage1, stage2))
}

/// Summary report produced by [`LoudnessMeter::report`].
///
/// Silence (`-inf`) and metrics without sufficient gated or completed blocks
/// are reported as `None` and are never `NaN` or infinite.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LoudnessReport {
    /// Gated integrated loudness in LUFS (BS.1770-4: `-70 LUFS` absolute, `-10 LU` relative).
    pub integrated_lufs: Option<f64>,
    /// Maximum ungated 400 ms momentary loudness in LUFS.
    pub momentary_max_lufs: Option<f64>,
    /// Maximum ungated 3 s short-term loudness in LUFS.
    pub short_term_max_lufs: Option<f64>,
    /// Loudness Range (LRA) in LU (EBU Tech 3342: `-70 LUFS` absolute, `-20 LU` relative, 10th-95th percentile).
    pub loudness_range_lu: Option<f64>,
    /// Approximate true peak in dBTP via 4x polyphase windowed-sinc FIR interpolation.
    pub true_peak_dbtp_approx: Option<f64>,
    /// Maximum sample peak in dBFS across all pushed samples.
    pub sample_peak_dbfs: Option<f64>,
}

/// Transposed Direct Form II `f64` biquad filter state.
#[derive(Debug, Clone, Copy, Default)]
struct BiquadState {
    z1: f64,
    z2: f64,
}

impl BiquadState {
    #[inline]
    fn process(&mut self, x: f64, c: &BiquadCoeffs) -> f64 {
        let y = c.b0 * x + self.z1;
        self.z1 = c.b1 * x - c.a1 * y + self.z2;
        self.z2 = c.b2 * x - c.a2 * y;
        y
    }

    fn reset(&mut self) {
        self.z1 = 0.0;
        self.z2 = 0.0;
    }
}

/// Per-channel two-stage K-weighting filter state.
#[derive(Debug, Clone, Copy, Default)]
struct KWeightingChannel {
    stage1: BiquadState,
    stage2: BiquadState,
}

impl KWeightingChannel {
    #[inline]
    fn process(&mut self, x: f64, s1: &BiquadCoeffs, s2: &BiquadCoeffs) -> f64 {
        let mid = self.stage1.process(x, s1);
        self.stage2.process(mid, s2)
    }

    fn reset(&mut self) {
        self.stage1.reset();
        self.stage2.reset();
    }
}

/// Per-channel 4x polyphase windowed-sinc FIR history buffer.
#[derive(Debug, Clone)]
struct TruePeakChannel {
    /// Circular delay line holding the last `TRUE_PEAK_TAPS` input samples.
    buf: [f64; TRUE_PEAK_TAPS],
    /// Index of the oldest sample (next slot to be overwritten).
    cursor: usize,
}

impl Default for TruePeakChannel {
    fn default() -> Self {
        Self {
            buf: [0.0; TRUE_PEAK_TAPS],
            cursor: 0,
        }
    }
}

impl TruePeakChannel {
    /// Pushes one sample and returns the maximum magnitude across the three
    /// fractional polyphase outputs for the current delay-line window.
    #[inline]
    fn push_and_eval(&mut self, x: f64) -> f64 {
        self.buf[self.cursor] = x;
        self.cursor = (self.cursor + 1) % TRUE_PEAK_TAPS;
        self.eval_phases()
    }

    /// Evaluates the three fractional phases on the current delay line in
    /// chronological order (oldest to newest).
    #[inline]
    fn eval_phases(&self) -> f64 {
        let mut max_abs = 0.0_f64;
        for coeffs in &TRUE_PEAK_PHASES {
            let mut acc = 0.0_f64;
            for (k, &coeff) in coeffs.iter().enumerate() {
                let idx = (self.cursor + k) % TRUE_PEAK_TAPS;
                acc += self.buf[idx] * coeff;
            }
            let mag = acc.abs();
            if mag > max_abs {
                max_abs = mag;
            }
        }
        max_abs
    }

    /// Computes the maximum fractional-phase magnitude over the zero-padded
    /// end-of-stream tail without mutating `self`.
    fn tail_peak(&self) -> f64 {
        let mut temp = self.clone();
        let mut max_abs = 0.0_f64;
        for _ in 0..(TRUE_PEAK_TAPS - 1) {
            let mag = temp.push_and_eval(0.0);
            if mag > max_abs {
                max_abs = mag;
            }
        }
        max_abs
    }

    fn reset(&mut self) {
        self.buf = [0.0; TRUE_PEAK_TAPS];
        self.cursor = 0;
    }
}

/// Streaming ITU-R BS.1770-4 / EBU R128 loudness and true-peak meter.
///
/// Processing is strictly sequential per audio frame, guaranteeing bit-identical
/// results regardless of how interleaved input is chunked across calls to
/// [`Self::push_interleaved`].
#[derive(Debug, Clone)]
pub struct LoudnessMeter {
    sample_rate: u32,
    channels: Vec<ChannelRole>,
    channel_weights: Vec<f64>,
    stage1: BiquadCoeffs,
    stage2: BiquadCoeffs,
    k_filters: Vec<KWeightingChannel>,
    tp_channels: Vec<TruePeakChannel>,

    /// Number of frames per 100 ms sub-block (25% of a 400 ms momentary block).
    hop_frames: usize,
    /// Accumulated channel-weighted K-weighted squared energy in the active sub-block.
    subblock_energy_sum: f64,
    /// Number of frames accumulated in the active sub-block.
    subblock_frames: usize,

    /// Ring buffer of the 30 most recent completed 100 ms sub-block mean energies.
    recent_subblocks: [f64; SUBBLOCKS_PER_SHORT_TERM],
    subblock_cursor: usize,
    completed_subblocks: u64,

    /// Completed 400 ms momentary block energies passing the `-70 LUFS` absolute gate.
    gated_momentary_energies: Vec<f64>,
    /// Completed 3 s short-term block energies passing the `-70 LUFS` absolute gate.
    gated_short_term_energies: Vec<f64>,

    /// Maximum ungated 400 ms momentary block energy observed.
    momentary_max_energy: f64,
    /// Maximum ungated 3 s short-term block energy observed.
    short_term_max_energy: f64,

    /// Maximum linear sample peak magnitude observed.
    sample_peak: f64,
    /// Maximum linear true-peak magnitude observed during streaming.
    true_peak: f64,
    /// Total frames processed since construction or last [`Self::reset`].
    frames_processed: u64,
}

impl LoudnessMeter {
    /// Creates a new loudness meter for the given sample rate and channel roles.
    ///
    /// Fails closed if `sample_rate` is outside `[8_000, 384_000]` Hz or
    /// `channels` is empty.
    pub fn new(sample_rate: u32, channels: &[ChannelRole]) -> Result<Self, LoudnessError> {
        if channels.is_empty() {
            return Err(LoudnessError::EmptyChannels);
        }
        let (stage1, stage2) = k_weighting_coeffs(sample_rate)?;
        let channel_weights: Vec<f64> = channels.iter().map(|c| c.weight()).collect();
        let num_channels = channels.len();

        // Nearest integer frame count for a 100 ms hop (exact for 8k, 44.1k, 48k, 96k, 192k, 384k).
        let hop_frames = ((sample_rate as usize) + 5) / 10;

        Ok(Self {
            sample_rate,
            channels: channels.to_vec(),
            channel_weights,
            stage1,
            stage2,
            k_filters: vec![KWeightingChannel::default(); num_channels],
            tp_channels: vec![TruePeakChannel::default(); num_channels],
            hop_frames,
            subblock_energy_sum: 0.0,
            subblock_frames: 0,
            recent_subblocks: [0.0; SUBBLOCKS_PER_SHORT_TERM],
            subblock_cursor: 0,
            completed_subblocks: 0,
            gated_momentary_energies: Vec::new(),
            gated_short_term_energies: Vec::new(),
            momentary_max_energy: 0.0,
            short_term_max_energy: 0.0,
            sample_peak: 0.0,
            true_peak: 0.0,
            frames_processed: 0,
        })
    }

    /// Configured sample rate in Hz.
    #[must_use]
    pub const fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Configured channel role layout.
    #[must_use]
    pub fn channels(&self) -> &[ChannelRole] {
        &self.channels
    }

    /// Total number of audio frames processed so far.
    #[must_use]
    pub const fn frames_processed(&self) -> u64 {
        self.frames_processed
    }

    /// Returns the derived `(stage1_shelf, stage2_rlb_hp)` K-weighting biquad coefficients.
    #[must_use]
    pub const fn k_weighting_coeffs(&self) -> (BiquadCoeffs, BiquadCoeffs) {
        (self.stage1, self.stage2)
    }

    /// Resets all filter states, block histories, and peak measurements while
    /// retaining sample rate and channel configuration.
    pub fn reset(&mut self) {
        for filt in &mut self.k_filters {
            filt.reset();
        }
        for tp in &mut self.tp_channels {
            tp.reset();
        }
        self.subblock_energy_sum = 0.0;
        self.subblock_frames = 0;
        self.recent_subblocks = [0.0; SUBBLOCKS_PER_SHORT_TERM];
        self.subblock_cursor = 0;
        self.completed_subblocks = 0;
        self.gated_momentary_energies.clear();
        self.gated_short_term_energies.clear();
        self.momentary_max_energy = 0.0;
        self.short_term_max_energy = 0.0;
        self.sample_peak = 0.0;
        self.true_peak = 0.0;
        self.frames_processed = 0;
    }

    /// Feeds interleaved `f32` audio samples into the meter.
    ///
    /// Validation is atomic and fail-closed: if `samples.len()` is not a
    /// multiple of the channel count or any sample is non-finite (`NaN` or
    /// `±inf`), an error is returned without mutating meter state.
    pub fn push_interleaved(&mut self, samples: &[f32]) -> Result<(), LoudnessError> {
        let num_channels = self.channels.len();
        if !samples.len().is_multiple_of(num_channels) {
            return Err(LoudnessError::InvalidInterleavedLength {
                len: samples.len(),
                channels: num_channels,
            });
        }
        for (index, &s) in samples.iter().enumerate() {
            if !s.is_finite() {
                return Err(LoudnessError::NonFiniteSample { index });
            }
        }
        if samples.is_empty() {
            return Ok(());
        }

        for frame in samples.chunks_exact(num_channels) {
            let mut frame_energy = 0.0_f64;

            for ch in 0..num_channels {
                let x = f64::from(frame[ch]);
                let abs_x = x.abs();

                if abs_x > self.sample_peak {
                    self.sample_peak = abs_x;
                }
                if abs_x > self.true_peak {
                    self.true_peak = abs_x;
                }

                let interp_peak = self.tp_channels[ch].push_and_eval(x);
                if interp_peak > self.true_peak {
                    self.true_peak = interp_peak;
                }

                let weight = self.channel_weights[ch];
                if weight > 0.0 {
                    let y = self.k_filters[ch].process(x, &self.stage1, &self.stage2);
                    frame_energy += weight * y * y;
                }
            }

            self.subblock_energy_sum += frame_energy;
            self.subblock_frames += 1;
            self.frames_processed += 1;

            if self.subblock_frames == self.hop_frames {
                self.finish_subblock();
            }
        }

        Ok(())
    }

    /// Computes the current [`LoudnessReport`] without mutating streaming state.
    #[must_use]
    pub fn report(&self) -> LoudnessReport {
        let integrated_lufs = compute_integrated_lufs(&self.gated_momentary_energies);
        let momentary_max_lufs = energy_to_lufs(self.momentary_max_energy);
        let short_term_max_lufs = energy_to_lufs(self.short_term_max_energy);
        let loudness_range_lu = compute_loudness_range_lu(&self.gated_short_term_energies);

        let mut true_peak_linear = self.true_peak.max(self.sample_peak);
        if self.sample_peak > 0.0 {
            for tp_ch in &self.tp_channels {
                let tail = tp_ch.tail_peak();
                if tail > true_peak_linear {
                    true_peak_linear = tail;
                }
            }
        }

        LoudnessReport {
            integrated_lufs,
            momentary_max_lufs,
            short_term_max_lufs,
            loudness_range_lu,
            true_peak_dbtp_approx: peak_to_db(true_peak_linear),
            sample_peak_dbfs: peak_to_db(self.sample_peak),
        }
    }

    fn finish_subblock(&mut self) {
        let subblock_mean = self.subblock_energy_sum / (self.hop_frames as f64);
        self.subblock_energy_sum = 0.0;
        self.subblock_frames = 0;

        self.recent_subblocks[self.subblock_cursor] = subblock_mean;
        self.subblock_cursor = (self.subblock_cursor + 1) % SUBBLOCKS_PER_SHORT_TERM;
        self.completed_subblocks += 1;

        if self.completed_subblocks >= SUBBLOCKS_PER_MOMENTARY as u64 {
            let momentary_energy = self.recent_subblock_mean(SUBBLOCKS_PER_MOMENTARY);
            if momentary_energy > self.momentary_max_energy {
                self.momentary_max_energy = momentary_energy;
            }
            if energy_to_lufs(momentary_energy).is_some_and(|lufs| lufs > ABSOLUTE_GATE_LUFS) {
                self.gated_momentary_energies.push(momentary_energy);
            }
        }

        if self.completed_subblocks >= SUBBLOCKS_PER_SHORT_TERM as u64 {
            let short_term_energy = self.recent_subblock_mean(SUBBLOCKS_PER_SHORT_TERM);
            if short_term_energy > self.short_term_max_energy {
                self.short_term_max_energy = short_term_energy;
            }
            if energy_to_lufs(short_term_energy).is_some_and(|lufs| lufs > ABSOLUTE_GATE_LUFS) {
                self.gated_short_term_energies.push(short_term_energy);
            }
        }
    }

    fn recent_subblock_mean(&self, count: usize) -> f64 {
        let start =
            (self.subblock_cursor + SUBBLOCKS_PER_SHORT_TERM - count) % SUBBLOCKS_PER_SHORT_TERM;
        let mut sum = 0.0_f64;
        for offset in 0..count {
            sum += self.recent_subblocks[(start + offset) % SUBBLOCKS_PER_SHORT_TERM];
        }
        sum / (count as f64)
    }
}

/// Converts weighted mean-square K-weighted energy to LUFS.
/// Returns `None` for silence (`<= 0.0`) or non-finite values.
#[inline]
fn energy_to_lufs(energy: f64) -> Option<f64> {
    if energy > 0.0 && energy.is_finite() {
        let lufs = BS1770_OFFSET_DB + 10.0 * energy.log10();
        if lufs.is_finite() {
            return Some(lufs);
        }
    }
    None
}

/// Converts a linear peak amplitude to dBFS/dBTP.
/// Returns `None` for silence (`<= 0.0`) or non-finite values.
#[inline]
fn peak_to_db(peak: f64) -> Option<f64> {
    if peak > 0.0 && peak.is_finite() {
        let db = 20.0 * peak.log10();
        if db.is_finite() {
            return Some(db);
        }
    }
    None
}

/// Computes BS.1770-4 relative-gated integrated loudness from blocks that have
/// already passed the `-70 LUFS` absolute gate.
fn compute_integrated_lufs(abs_gated_energies: &[f64]) -> Option<f64> {
    if abs_gated_energies.is_empty() {
        return None;
    }

    let abs_mean =
        abs_gated_energies.iter().copied().sum::<f64>() / (abs_gated_energies.len() as f64);
    let ungated_lufs = energy_to_lufs(abs_mean)?;
    let rel_threshold = ungated_lufs + INTEGRATED_RELATIVE_GATE_LU;

    let mut rel_sum = 0.0_f64;
    let mut rel_count = 0usize;
    for &energy in abs_gated_energies {
        if energy_to_lufs(energy).is_some_and(|lufs| lufs > rel_threshold) {
            rel_sum += energy;
            rel_count += 1;
        }
    }

    if rel_count == 0 {
        return None;
    }

    energy_to_lufs(rel_sum / (rel_count as f64))
}

/// Computes EBU Tech 3342 Loudness Range (LRA) in LU from 3 s short-term blocks
/// that have already passed the `-70 LUFS` absolute gate.
fn compute_loudness_range_lu(abs_gated_short_term_energies: &[f64]) -> Option<f64> {
    if abs_gated_short_term_energies.is_empty() {
        return None;
    }

    let abs_mean = abs_gated_short_term_energies.iter().copied().sum::<f64>()
        / (abs_gated_short_term_energies.len() as f64);
    let avg_lufs = energy_to_lufs(abs_mean)?;
    let rel_threshold = avg_lufs + LRA_RELATIVE_GATE_LU;

    let mut rel_gated_lufs: Vec<f64> = abs_gated_short_term_energies
        .iter()
        .filter_map(|&energy| {
            let lufs = energy_to_lufs(energy)?;
            (lufs > rel_threshold).then_some(lufs)
        })
        .collect();

    if rel_gated_lufs.is_empty() {
        return None;
    }

    rel_gated_lufs.sort_by(f64::total_cmp);

    let last = rel_gated_lufs.len() - 1;
    let low_idx = ((last as f64) * 0.10).round() as usize;
    let high_idx = ((last as f64) * 0.95).round() as usize;
    let lra = rel_gated_lufs[high_idx.min(last)] - rel_gated_lufs[low_idx.min(last)];

    if lra.is_finite() {
        Some(lra.max(0.0))
    } else {
        None
    }
}
