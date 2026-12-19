//! Dynamics processors: feed-forward compressor, lookahead brick-wall limiter
//! and noise gate.
//!
//! # Conventions
//!
//! * Levels are in dBFS (`20 log10 |x|`), with silence floored at
//!   [`LEVEL_FLOOR_DB`].
//! * All detectors are stereo-linked: one gain is computed per frame from all
//!   channels and applied to every channel, so the stereo image is preserved.
//! * Time constants are one-pole: a step settles to `1 - 1/e` (≈ 63.2 %) of
//!   its final value after `attack_ms` / `release_ms`. A time of `0` means
//!   instantaneous.
//! * [`gain_reduction_db`](Compressor::gain_reduction_db) reports the current
//!   attenuation as a non-negative number of dB (`0` = no reduction; makeup
//!   gain is not included).
//!
//! # Real-time contract
//!
//! Every buffer is allocated in `prepare` for the channel count chosen at
//! construction (default 2); `process` never allocates. A block with another
//! channel count or sample rate is rejected with [`DspError::BlockMismatch`],
//! and calling `process` before `prepare` returns [`DspError::InvalidConfig`].
//!
//! # Non-finite input
//!
//! `process` scans the block first. If any sample is NaN or infinite it
//! returns [`DspError::InvalidConfig`] and leaves the block and all detector,
//! smoothing and delay-line state untouched.

use crate::block::Block;
use crate::filters::reject_non_finite;
use crate::processor::{DspError, Processor};

/// Level reported for digital silence, in dBFS.
pub const LEVEL_FLOOR_DB: f64 = -200.0;

/// Largest supported lookahead delay, in samples.
pub const MAX_LOOKAHEAD_SAMPLES: usize = 1 << 16;

/// Default channel count for dynamics processors.
pub const DEFAULT_DYNAMICS_CHANNELS: usize = 2;

/// Relative headroom the limiter keeps below its ceiling so that the final
/// `f64 -> f32` rounding of the output can never cross it (≈ -8.7e-6 dB).
pub const LIMITER_ROUNDING_HEADROOM: f64 = 1e-6;

const MAX_TIME_MS: f64 = 60_000.0;

fn level_db(peak: f64) -> f64 {
    if peak > 0.0 {
        (20.0 * peak.log10()).max(LEVEL_FLOOR_DB)
    } else {
        LEVEL_FLOOR_DB
    }
}

fn db_to_lin(db: f64) -> f64 {
    10f64.powf(db / 20.0)
}

/// One-pole smoothing coefficient for a time constant of `ms` at `sr` Hz.
fn one_pole(ms: f64, sr: f64) -> f64 {
    if ms <= 0.0 {
        0.0
    } else {
        (-1.0 / (ms * 1e-3 * sr)).exp()
    }
}

fn check_range(name: &str, v: f64, lo: f64, hi: f64) -> Result<(), DspError> {
    if !v.is_finite() || v < lo || v > hi {
        return Err(DspError::InvalidConfig(format!(
            "{name} ({v}) must be finite and in [{lo}, {hi}]"
        )));
    }
    Ok(())
}

fn check_channels(channels: usize) -> Result<(), DspError> {
    if channels == 0 {
        return Err(DspError::InvalidConfig(
            "dynamics channel count must be > 0".into(),
        ));
    }
    Ok(())
}

/// Computes the interleaved lookahead delay length `lookahead * channels`,
/// rejecting `usize` overflow instead of wrapping or panicking.
fn delay_len(lookahead: usize, channels: usize) -> Result<usize, DspError> {
    lookahead.checked_mul(channels).ok_or_else(|| {
        DspError::InvalidConfig(format!(
            "lookahead delay size ({lookahead} * {channels} channels) overflows usize"
        ))
    })
}

/// Ensures `buf` can hold `len` elements without a further allocation, turning
/// capacity overflow / allocation failure into `InvalidConfig` (no abort).
/// Leaves the contents untouched so callers can fail before mutating state.
fn reserve_len<T>(buf: &mut Vec<T>, len: usize) -> Result<(), DspError> {
    buf.try_reserve_exact(len.saturating_sub(buf.len()))
        .map_err(|e| DspError::InvalidConfig(format!("cannot allocate {len} samples: {e}")))
}

fn check_block(
    who: &str,
    prepared: bool,
    sample_rate: f64,
    channels: usize,
    block: &Block,
) -> Result<(), DspError> {
    if !prepared {
        return Err(DspError::InvalidConfig(format!(
            "{who}::process called before prepare"
        )));
    }
    if (block.sample_rate() as f64 - sample_rate).abs() > f64::EPSILON {
        return Err(DspError::BlockMismatch(format!(
            "{who} prepared for {sample_rate} Hz, got {} Hz",
            block.sample_rate()
        )));
    }
    if block.channels() != channels {
        return Err(DspError::BlockMismatch(format!(
            "{who} configured for {channels} channels, got {}",
            block.channels()
        )));
    }
    reject_non_finite(block.samples(), who)
}

/// Compressor parameters.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DynamicsParams {
    /// Threshold in dBFS, in `[-120, 24]`.
    pub threshold_db: f64,
    /// Compression ratio `>= 1` (finite; use [`Limiter`] for ∞:1).
    pub ratio: f64,
    /// Total soft-knee width in dB, in `[0, 48]` (`0` = hard knee).
    pub knee_db: f64,
    /// Attack time constant in ms, in `[0, 60000]`.
    pub attack_ms: f64,
    /// Release time constant in ms, in `[0, 60000]`.
    pub release_ms: f64,
    /// Makeup gain in dB, in `[-48, 48]`.
    pub makeup_db: f64,
    /// Audio delay relative to the detector, in samples (`<= MAX_LOOKAHEAD_SAMPLES`).
    pub lookahead_samples: usize,
}

impl Default for DynamicsParams {
    fn default() -> Self {
        Self {
            threshold_db: -18.0,
            ratio: 4.0,
            knee_db: 6.0,
            attack_ms: 10.0,
            release_ms: 100.0,
            makeup_db: 0.0,
            lookahead_samples: 0,
        }
    }
}

impl DynamicsParams {
    /// Checks every field's range.
    pub fn validate(&self) -> Result<(), DspError> {
        check_range("threshold_db", self.threshold_db, -120.0, 24.0)?;
        if !self.ratio.is_finite() || self.ratio < 1.0 {
            return Err(DspError::InvalidConfig(format!(
                "ratio ({}) must be finite and >= 1",
                self.ratio
            )));
        }
        check_range("knee_db", self.knee_db, 0.0, 48.0)?;
        check_range("attack_ms", self.attack_ms, 0.0, MAX_TIME_MS)?;
        check_range("release_ms", self.release_ms, 0.0, MAX_TIME_MS)?;
        check_range("makeup_db", self.makeup_db, -48.0, 48.0)?;
        if self.lookahead_samples > MAX_LOOKAHEAD_SAMPLES {
            return Err(DspError::InvalidConfig(format!(
                "lookahead_samples ({}) must be <= {MAX_LOOKAHEAD_SAMPLES}",
                self.lookahead_samples
            )));
        }
        Ok(())
    }

    /// Static gain-computer output level (dB, without makeup) for an input level.
    ///
    /// Giannoulis, Massberg & Reiss (JAES 2012) quadratic soft knee of width
    /// `W = knee_db` around threshold `T` with ratio `R`:
    /// `x` below `T - W/2`; `T + (x - T)/R` above `T + W/2`; and
    /// `x + (1/R - 1)(x - T + W/2)^2 / (2W)` inside the knee.
    pub fn static_curve_db(&self, input_db: f64) -> f64 {
        let t = self.threshold_db;
        let r = self.ratio;
        let w = self.knee_db;
        let over = input_db - t;
        if 2.0 * over < -w {
            input_db
        } else if w > 0.0 && 2.0 * over.abs() <= w {
            let k = over + w * 0.5;
            input_db + (1.0 / r - 1.0) * k * k / (2.0 * w)
        } else {
            t + over / r
        }
    }

    /// Target gain reduction (non-negative dB) for an input level.
    pub fn gain_reduction_for_db(&self, input_db: f64) -> f64 {
        (input_db - self.static_curve_db(input_db)).max(0.0)
    }
}

/// Level detector used by the [`Compressor`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Detector {
    /// Instantaneous absolute value (max over channels).
    Peak,
    /// Mean-square averaged by a one-pole filter with time constant
    /// `window_ms` (`> 0`), per channel; the loudest channel drives the gain.
    Rms { window_ms: f64 },
}

impl Detector {
    fn validate(&self) -> Result<(), DspError> {
        if let Self::Rms { window_ms } = *self
            && (!window_ms.is_finite() || window_ms <= 0.0 || window_ms > MAX_TIME_MS)
        {
            return Err(DspError::InvalidConfig(format!(
                "RMS window_ms ({window_ms}) must be finite and in (0, {MAX_TIME_MS}]"
            )));
        }
        Ok(())
    }
}

/// Feed-forward, stereo-linked compressor with soft knee and dB-domain
/// branching attack/release smoothing (Giannoulis et al. "smooth branching").
#[derive(Debug, Clone)]
pub struct Compressor {
    params: DynamicsParams,
    detector: Detector,
    channels: usize,
    sample_rate: f64,
    prepared: bool,
    alpha_attack: f64,
    alpha_release: f64,
    alpha_rms: f64,
    makeup_lin: f64,
    mean_square: Vec<f64>,
    gr_db: f64,
    delay: Vec<f32>,
    delay_pos: usize,
}

impl Compressor {
    /// Creates a stereo compressor.
    pub fn new(params: DynamicsParams, detector: Detector) -> Result<Self, DspError> {
        Self::with_channels(params, detector, DEFAULT_DYNAMICS_CHANNELS)
    }

    /// Creates a compressor for an explicit channel count.
    pub fn with_channels(
        params: DynamicsParams,
        detector: Detector,
        channels: usize,
    ) -> Result<Self, DspError> {
        params.validate()?;
        detector.validate()?;
        check_channels(channels)?;
        Ok(Self {
            params,
            detector,
            channels,
            sample_rate: 0.0,
            prepared: false,
            alpha_attack: 0.0,
            alpha_release: 0.0,
            alpha_rms: 0.0,
            makeup_lin: 1.0,
            mean_square: Vec::new(),
            gr_db: 0.0,
            delay: Vec::new(),
            delay_pos: 0,
        })
    }

    pub fn params(&self) -> &DynamicsParams {
        &self.params
    }

    pub fn detector(&self) -> Detector {
        self.detector
    }

    /// Latency introduced by the lookahead delay, in samples.
    pub fn latency_samples(&self) -> usize {
        self.params.lookahead_samples
    }

    /// Current smoothed gain reduction (non-negative dB, excludes makeup).
    pub fn gain_reduction_db(&self) -> f32 {
        self.gr_db as f32
    }

    /// Updates parameters without clearing detector or smoothing state.
    ///
    /// Changing `lookahead_samples` resizes the delay line, so the compressor
    /// then requires a new `prepare` before `process`.
    pub fn set_params(&mut self, params: DynamicsParams) -> Result<(), DspError> {
        params.validate()?;
        if params.lookahead_samples != self.params.lookahead_samples {
            self.prepared = false;
        }
        self.params = params;
        if self.prepared {
            self.update_coeffs();
        }
        Ok(())
    }

    fn update_coeffs(&mut self) {
        let sr = self.sample_rate;
        self.alpha_attack = one_pole(self.params.attack_ms, sr);
        self.alpha_release = one_pole(self.params.release_ms, sr);
        self.alpha_rms = match self.detector {
            Detector::Peak => 0.0,
            Detector::Rms { window_ms } => one_pole(window_ms, sr),
        };
        self.makeup_lin = db_to_lin(self.params.makeup_db);
    }
}

impl Processor for Compressor {
    fn prepare(&mut self, sample_rate: u32, _max_frames: usize) -> Result<(), DspError> {
        if sample_rate == 0 {
            return Err(DspError::InvalidConfig("sample_rate must be > 0".into()));
        }
        let delay_total = delay_len(self.params.lookahead_samples, self.channels)?;
        reserve_len(&mut self.mean_square, self.channels)?;
        reserve_len(&mut self.delay, delay_total)?;
        self.sample_rate = sample_rate as f64;
        self.update_coeffs();
        self.mean_square.clear();
        self.mean_square.resize(self.channels, 0.0);
        self.delay.clear();
        self.delay.resize(delay_total, 0.0);
        self.delay_pos = 0;
        self.gr_db = 0.0;
        self.prepared = true;
        Ok(())
    }

    fn process(&mut self, block: &mut Block) -> Result<(), DspError> {
        check_block(
            "Compressor",
            self.prepared,
            self.sample_rate,
            self.channels,
            block,
        )?;
        let channels = self.channels;
        let lookahead = self.params.lookahead_samples;
        let params = self.params;
        let (aa, ar, am) = (self.alpha_attack, self.alpha_release, self.alpha_rms);
        for frame in block.samples_mut().chunks_exact_mut(channels) {
            let in_db = match self.detector {
                Detector::Peak => {
                    let peak = frame.iter().fold(0.0f64, |m, &s| m.max((s as f64).abs()));
                    level_db(peak)
                }
                Detector::Rms { .. } => {
                    let mut max_ms = 0.0f64;
                    for (ms, &s) in self.mean_square.iter_mut().zip(frame.iter()) {
                        let x = s as f64;
                        *ms = am * *ms + (1.0 - am) * x * x;
                        max_ms = max_ms.max(*ms);
                    }
                    if max_ms > 0.0 {
                        (10.0 * max_ms.log10()).max(LEVEL_FLOOR_DB)
                    } else {
                        LEVEL_FLOOR_DB
                    }
                }
            };
            let target = params.gain_reduction_for_db(in_db);
            let a = if target > self.gr_db { aa } else { ar };
            self.gr_db = a * self.gr_db + (1.0 - a) * target;
            let gain = self.makeup_lin * db_to_lin(-self.gr_db);

            if lookahead == 0 {
                for s in frame.iter_mut() {
                    *s = (*s as f64 * gain) as f32;
                }
            } else {
                let base = self.delay_pos * channels;
                for (s, d) in frame
                    .iter_mut()
                    .zip(self.delay[base..base + channels].iter_mut())
                {
                    let delayed = *d;
                    *d = *s;
                    *s = (delayed as f64 * gain) as f32;
                }
                self.delay_pos += 1;
                if self.delay_pos == lookahead {
                    self.delay_pos = 0;
                }
            }
        }
        Ok(())
    }
}

/// Brick-wall (∞:1) lookahead peak limiter.
///
/// Per frame the required gain `min(1, ceiling / peak)` is computed from the
/// linked peak. A sliding-window minimum over `lookahead + 1` frames holds it,
/// a one-pole release lets the hold recover (it can only drop instantly, never
/// rise above the hold), and a `lookahead + 1` box average (exact fixed-point
/// running sum) ramps the gain in ahead of the peak. Each averaged term is
/// `<=` the required gain of the delayed sample being output, so once the
/// lookahead line has filled, `|output| <= ceiling` holds for every sample.
#[derive(Debug, Clone)]
pub struct Limiter {
    ceiling_db: f64,
    release_ms: f64,
    lookahead: usize,
    channels: usize,
    sample_rate: f64,
    prepared: bool,
    target_lin: f64,
    alpha_release: f64,
    release_state: f64,
    gain: f64,
    frame_index: u64,
    // Sliding-minimum deque (ring buffer of (frame index, required gain)).
    min_ring: Vec<(u64, f64)>,
    min_head: usize,
    min_len: usize,
    // Box average over fixed-point gains.
    box_ring: Vec<u64>,
    box_pos: usize,
    box_sum: u64,
    delay: Vec<f32>,
    delay_pos: usize,
}

const FIXED_ONE: f64 = 4_294_967_296.0; // 2^32

impl Limiter {
    /// Creates a stereo limiter.
    ///
    /// `ceiling_db` in `[-120, 24]`, `release_ms` in `[0, 60000]`,
    /// `lookahead_samples <= MAX_LOOKAHEAD_SAMPLES`.
    pub fn new(
        ceiling_db: f64,
        release_ms: f64,
        lookahead_samples: usize,
    ) -> Result<Self, DspError> {
        Self::with_channels(
            ceiling_db,
            release_ms,
            lookahead_samples,
            DEFAULT_DYNAMICS_CHANNELS,
        )
    }

    /// Creates a limiter for an explicit channel count.
    pub fn with_channels(
        ceiling_db: f64,
        release_ms: f64,
        lookahead_samples: usize,
        channels: usize,
    ) -> Result<Self, DspError> {
        check_range("ceiling_db", ceiling_db, -120.0, 24.0)?;
        check_range("release_ms", release_ms, 0.0, MAX_TIME_MS)?;
        if lookahead_samples > MAX_LOOKAHEAD_SAMPLES {
            return Err(DspError::InvalidConfig(format!(
                "lookahead_samples ({lookahead_samples}) must be <= {MAX_LOOKAHEAD_SAMPLES}"
            )));
        }
        check_channels(channels)?;
        Ok(Self {
            ceiling_db,
            release_ms,
            lookahead: lookahead_samples,
            channels,
            sample_rate: 0.0,
            prepared: false,
            target_lin: 1.0,
            alpha_release: 0.0,
            release_state: 1.0,
            gain: 1.0,
            frame_index: 0,
            min_ring: Vec::new(),
            min_head: 0,
            min_len: 0,
            box_ring: Vec::new(),
            box_pos: 0,
            box_sum: 0,
            delay: Vec::new(),
            delay_pos: 0,
        })
    }

    pub fn ceiling_db(&self) -> f64 {
        self.ceiling_db
    }

    /// Linear ceiling `10^(ceiling_db / 20)`.
    pub fn ceiling_lin(&self) -> f64 {
        db_to_lin(self.ceiling_db)
    }

    pub fn release_ms(&self) -> f64 {
        self.release_ms
    }

    /// Latency introduced by the lookahead delay, in samples.
    pub fn latency_samples(&self) -> usize {
        self.lookahead
    }

    /// Current gain reduction (non-negative dB). A fully closed gain (the
    /// fixed-point box average can floor to exactly `0`) reports the finite
    /// floor `-LEVEL_FLOOR_DB` rather than `+inf`.
    pub fn gain_reduction_db(&self) -> f32 {
        (-level_db(self.gain)).max(0.0) as f32
    }

    fn push_min(&mut self, index: u64, value: f64) {
        let cap = self.min_ring.len();
        // Expire entries that fall out of the window [index - lookahead, index]
        // first, so the ring (capacity `lookahead + 1`) always has a free slot.
        while self.min_len > 0 && self.min_ring[self.min_head].0 + cap as u64 <= index {
            self.min_head = (self.min_head + 1) % cap;
            self.min_len -= 1;
        }
        // Drop entries that can no longer be the minimum.
        while self.min_len > 0 {
            let back = (self.min_head + self.min_len - 1) % cap;
            if self.min_ring[back].1 >= value {
                self.min_len -= 1;
            } else {
                break;
            }
        }
        let slot = (self.min_head + self.min_len) % cap;
        self.min_ring[slot] = (index, value);
        self.min_len += 1;
    }
}

impl Processor for Limiter {
    fn prepare(&mut self, sample_rate: u32, _max_frames: usize) -> Result<(), DspError> {
        if sample_rate == 0 {
            return Err(DspError::InvalidConfig("sample_rate must be > 0".into()));
        }
        let delay_total = delay_len(self.lookahead, self.channels)?;
        reserve_len(&mut self.delay, delay_total)?;
        self.sample_rate = sample_rate as f64;
        self.target_lin = self.ceiling_lin() * (1.0 - LIMITER_ROUNDING_HEADROOM);
        self.alpha_release = one_pole(self.release_ms, self.sample_rate);
        self.release_state = 1.0;
        self.gain = 1.0;
        self.frame_index = 0;
        let window = self.lookahead + 1;
        self.min_ring.clear();
        self.min_ring.resize(window, (0, 1.0));
        self.min_head = 0;
        self.min_len = 0;
        self.box_ring.clear();
        self.box_ring.resize(window, FIXED_ONE as u64);
        self.box_pos = 0;
        self.box_sum = FIXED_ONE as u64 * window as u64;
        self.delay.clear();
        self.delay.resize(delay_total, 0.0);
        self.delay_pos = 0;
        self.prepared = true;
        Ok(())
    }

    fn process(&mut self, block: &mut Block) -> Result<(), DspError> {
        check_block(
            "Limiter",
            self.prepared,
            self.sample_rate,
            self.channels,
            block,
        )?;
        let channels = self.channels;
        let lookahead = self.lookahead;
        let window = (lookahead + 1) as f64;
        let ar = self.alpha_release;
        for frame in block.samples_mut().chunks_exact_mut(channels) {
            let peak = frame.iter().fold(0.0f64, |m, &s| m.max((s as f64).abs()));
            let required = if peak > self.target_lin {
                self.target_lin / peak
            } else {
                1.0
            };
            let n = self.frame_index;
            self.frame_index += 1;
            self.push_min(n, required);
            let held = self.min_ring[self.min_head].1;

            self.release_state = if held < self.release_state {
                held
            } else {
                // Convex blend of release_state (< held) and held: stays <= held.
                (ar * self.release_state + (1.0 - ar) * held).min(held)
            };

            // Floor quantization keeps every box term <= release_state.
            let q = (self.release_state * FIXED_ONE).floor() as u64;
            self.box_sum = self.box_sum - self.box_ring[self.box_pos] + q;
            self.box_ring[self.box_pos] = q;
            self.box_pos += 1;
            if self.box_pos > lookahead {
                self.box_pos = 0;
            }
            // box_sum <= 2^32 * 65537 < 2^53, so this conversion is exact.
            self.gain = self.box_sum as f64 / (FIXED_ONE * window);

            let gain = self.gain;
            if lookahead == 0 {
                for s in frame.iter_mut() {
                    *s = (*s as f64 * gain) as f32;
                }
            } else {
                let base = self.delay_pos * channels;
                for (s, d) in frame
                    .iter_mut()
                    .zip(self.delay[base..base + channels].iter_mut())
                {
                    let delayed = *d;
                    *d = *s;
                    *s = (delayed as f64 * gain) as f32;
                }
                self.delay_pos += 1;
                if self.delay_pos == lookahead {
                    self.delay_pos = 0;
                }
            }
        }
        Ok(())
    }
}

/// Noise-gate parameters.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NoiseGateParams {
    /// Opening threshold in dBFS, in `[-140, 24]`.
    pub threshold_db: f64,
    /// The gate closes only below `threshold_db - hysteresis_db`; in `[0, 48]`.
    pub hysteresis_db: f64,
    /// Time the level must stay below the closing threshold before closing, in ms.
    pub hold_ms: f64,
    /// Gain applied when fully closed, in dB, in `[-120, 0]`.
    pub range_db: f64,
    /// Opening time constant in ms.
    pub attack_ms: f64,
    /// Closing time constant in ms.
    pub release_ms: f64,
}

impl Default for NoiseGateParams {
    fn default() -> Self {
        Self {
            threshold_db: -50.0,
            hysteresis_db: 6.0,
            hold_ms: 20.0,
            range_db: -80.0,
            attack_ms: 0.5,
            release_ms: 50.0,
        }
    }
}

impl NoiseGateParams {
    /// Checks every field's range.
    pub fn validate(&self) -> Result<(), DspError> {
        check_range("threshold_db", self.threshold_db, -140.0, 24.0)?;
        check_range("hysteresis_db", self.hysteresis_db, 0.0, 48.0)?;
        check_range("hold_ms", self.hold_ms, 0.0, MAX_TIME_MS)?;
        check_range("range_db", self.range_db, -120.0, 0.0)?;
        check_range("attack_ms", self.attack_ms, 0.0, MAX_TIME_MS)?;
        check_range("release_ms", self.release_ms, 0.0, MAX_TIME_MS)?;
        Ok(())
    }
}

/// Stereo-linked noise gate with hysteresis, hold and finite range.
///
/// The gate opens on the first frame whose linked peak reaches
/// `threshold_db`. While open, every frame at or above
/// `threshold_db - hysteresis_db` re-arms the hold timer; once the level has
/// stayed below that closing threshold for `hold_ms`, the gate closes. The
/// applied gain moves in the dB domain between `0` (open) and `range_db`
/// (closed) with one-pole attack (opening) and release (closing). The gate
/// starts closed.
#[derive(Debug, Clone)]
pub struct NoiseGate {
    params: NoiseGateParams,
    channels: usize,
    sample_rate: f64,
    prepared: bool,
    alpha_attack: f64,
    alpha_release: f64,
    hold_samples: u64,
    hold_left: u64,
    open: bool,
    gain_db: f64,
}

impl NoiseGate {
    /// Creates a stereo gate.
    pub fn new(params: NoiseGateParams) -> Result<Self, DspError> {
        Self::with_channels(params, DEFAULT_DYNAMICS_CHANNELS)
    }

    /// Creates a gate for an explicit channel count.
    pub fn with_channels(params: NoiseGateParams, channels: usize) -> Result<Self, DspError> {
        params.validate()?;
        check_channels(channels)?;
        Ok(Self {
            params,
            channels,
            sample_rate: 0.0,
            prepared: false,
            alpha_attack: 0.0,
            alpha_release: 0.0,
            hold_samples: 0,
            hold_left: 0,
            open: false,
            gain_db: params.range_db,
        })
    }

    pub fn params(&self) -> &NoiseGateParams {
        &self.params
    }

    /// Whether the gate state machine is currently open.
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Current attenuation (non-negative dB; `-range_db` when fully closed).
    pub fn gain_reduction_db(&self) -> f32 {
        (-self.gain_db).max(0.0) as f32
    }

    /// Updates parameters, keeping the open/closed state and current gain.
    pub fn set_params(&mut self, params: NoiseGateParams) -> Result<(), DspError> {
        params.validate()?;
        self.params = params;
        if self.prepared {
            self.update_coeffs();
            self.hold_left = self.hold_left.min(self.hold_samples);
        }
        Ok(())
    }

    fn update_coeffs(&mut self) {
        let sr = self.sample_rate;
        self.alpha_attack = one_pole(self.params.attack_ms, sr);
        self.alpha_release = one_pole(self.params.release_ms, sr);
        self.hold_samples = (self.params.hold_ms * 1e-3 * sr).round() as u64;
    }
}

impl Processor for NoiseGate {
    fn prepare(&mut self, sample_rate: u32, _max_frames: usize) -> Result<(), DspError> {
        if sample_rate == 0 {
            return Err(DspError::InvalidConfig("sample_rate must be > 0".into()));
        }
        self.sample_rate = sample_rate as f64;
        self.update_coeffs();
        self.open = false;
        self.hold_left = 0;
        self.gain_db = self.params.range_db;
        self.prepared = true;
        Ok(())
    }

    fn process(&mut self, block: &mut Block) -> Result<(), DspError> {
        check_block(
            "NoiseGate",
            self.prepared,
            self.sample_rate,
            self.channels,
            block,
        )?;
        let open_db = self.params.threshold_db;
        let close_db = open_db - self.params.hysteresis_db;
        let range_db = self.params.range_db;
        let (aa, ar) = (self.alpha_attack, self.alpha_release);
        for frame in block.samples_mut().chunks_exact_mut(self.channels) {
            let peak = frame.iter().fold(0.0f64, |m, &s| m.max((s as f64).abs()));
            let lvl = level_db(peak);
            if !self.open {
                if lvl >= open_db {
                    self.open = true;
                    self.hold_left = self.hold_samples;
                }
            } else if lvl >= close_db {
                self.hold_left = self.hold_samples;
            } else if self.hold_left > 0 {
                self.hold_left -= 1;
            } else {
                self.open = false;
            }
            let target = if self.open { 0.0 } else { range_db };
            let a = if target > self.gain_db { aa } else { ar };
            self.gain_db = a * self.gain_db + (1.0 - a) * target;
            let gain = db_to_lin(self.gain_db);
            for s in frame.iter_mut() {
                *s = (*s as f64 * gain) as f32;
            }
        }
        Ok(())
    }
}
