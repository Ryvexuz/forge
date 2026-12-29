//! Mixing buses, parameter smoothing, side-chain ducking, zero-alloc 8-line Hadamard FDN reverb,
//! and a zero-alloc multichannel-linked lookahead brick-wall master limiter.
//!
//! All DSP state is pre-allocated at construction time. Processing methods never allocate, lock,
//! or block, and flush denormals to zero.

use audio_device::biquad::{FilterKind, design};

use crate::spatial::MAX_OUTPUT_CHANNELS;
pub use crate::submix::BusId;

/// Default smoothing ramp duration in milliseconds for click-free gain, mute, and send changes.
pub const DEFAULT_SMOOTH_MS: f32 = 5.0;

/// Relative rounding headroom below limiter ceiling (`f64 -> f32` safety margin).
const LIMITER_HEADROOM: f32 = 1.0 - 1e-6;

/// Denormal flush threshold for reverb delay filters.
const REVERB_DENORMAL_FLUSH: f32 = 1e-25;

/// Linear per-sample parameter smoother that reaches its target in an exact number of samples.
#[derive(Debug, Clone, Copy)]
pub struct Smoother {
    current: f32,
    target: f32,
    step: f32,
    remaining: u32,
}

impl Smoother {
    /// Initializes the smoother directly at `value` with no active ramp.
    #[must_use]
    pub const fn new(value: f32) -> Self {
        Self {
            current: value,
            target: value,
            step: 0.0,
            remaining: 0,
        }
    }

    /// Snaps immediately to `value` without ramping.
    #[inline]
    pub fn reset(&mut self, value: f32) {
        let v = if value.is_finite() { value } else { 0.0 };
        self.current = v;
        self.target = v;
        self.step = 0.0;
        self.remaining = 0;
    }

    /// Starts a linear ramp from the current value to `target` over `ramp_frames` samples.
    #[inline]
    pub fn set_target(&mut self, target: f32, ramp_frames: u32) {
        let t = if target.is_finite() { target } else { 0.0 };
        self.target = t;
        if ramp_frames == 0 || (t - self.current).abs() <= 1e-9 {
            self.current = t;
            self.step = 0.0;
            self.remaining = 0;
        } else {
            self.step = (t - self.current) / (ramp_frames as f32);
            self.remaining = ramp_frames;
        }
    }

    /// Advances by one sample and returns the smoothed value.
    #[inline]
    pub fn next_value(&mut self) -> f32 {
        if self.remaining > 0 {
            self.remaining -= 1;
            if self.remaining == 0 {
                self.current = self.target;
                self.step = 0.0;
            } else {
                self.current += self.step;
            }
        }
        self.current
    }

    #[inline]
    #[must_use]
    pub const fn step(&self) -> f32 {
        self.step
    }

    #[inline]
    #[must_use]
    pub const fn remaining(&self) -> u32 {
        self.remaining
    }

    /// Commits `steps` pre-snap linear advances (`steps < self.remaining` when ramping).
    #[inline]
    pub(crate) fn commit_linear(&mut self, current: f32, steps: u32) {
        if self.remaining > 0 {
            debug_assert!(steps < self.remaining);
            self.current = current;
            self.remaining -= steps;
        }
    }

    /// Advances by `count` samples without inspecting intermediate values.
    #[inline]
    pub fn skip(&mut self, count: u32) {
        if self.remaining == 0 || count == 0 {
            return;
        }
        if count >= self.remaining {
            self.current = self.target;
            self.step = 0.0;
            self.remaining = 0;
        } else {
            self.remaining -= count;
            self.current += self.step * (count as f32);
        }
    }

    #[inline]
    #[must_use]
    pub const fn current(&self) -> f32 {
        self.current
    }

    #[inline]
    #[must_use]
    pub const fn target(&self) -> f32 {
        self.target
    }

    #[inline]
    #[must_use]
    pub const fn is_ramping(&self) -> bool {
        self.remaining > 0
    }
}

/// Converts decibels to linear amplitude (`10^(db / 20)`).
#[inline]
#[must_use]
pub fn db_to_linear(db: f32) -> f32 {
    if !db.is_finite() || db <= -160.0 {
        0.0
    } else {
        10.0_f32.powf(db / 20.0)
    }
}

/// Converts linear amplitude to decibels (`20 * log10(lin)`), floored at `-160.0` dB.
#[inline]
#[must_use]
pub fn linear_to_db(lin: f32) -> f32 {
    if !lin.is_finite() || lin <= 1e-8 {
        -160.0
    } else {
        20.0 * lin.log10()
    }
}

/// Internal zero-alloc transposed direct-form II biquad that allows smooth coefficient updates
/// without resetting filter state (preventing clicks during live cutoff sweeps).
#[derive(Debug, Clone, Copy)]
pub struct SmoothBiquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    z1: f64,
    z2: f64,
}

impl SmoothBiquad {
    /// Creates an identity (passthrough) biquad.
    #[must_use]
    pub const fn passthrough() -> Self {
        Self {
            b0: 1.0,
            b1: 0.0,
            b2: 0.0,
            a1: 0.0,
            a2: 0.0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    /// Updates coefficients using `audio_device::biquad::design` while preserving delay state.
    pub fn set_low_pass(&mut self, sample_rate: f64, cutoff_hz: f64) {
        self.set_filter(
            FilterKind::LowPass,
            sample_rate,
            cutoff_hz,
            std::f64::consts::FRAC_1_SQRT_2,
        );
    }

    /// Updates coefficients for any RBJ [`FilterKind`] while preserving delay state.
    pub fn set_filter(&mut self, kind: FilterKind, sample_rate: f64, freq_hz: f64, q: f64) {
        let clamped_hz = freq_hz.clamp(20.0, (sample_rate * 0.45).max(20.0));
        let clamped_q = q.clamp(0.05, 32.0);
        if let Ok(c) = design(kind, sample_rate, clamped_hz, clamped_q) {
            self.b0 = c.b0;
            self.b1 = c.b1;
            self.b2 = c.b2;
            self.a1 = c.a1;
            self.a2 = c.a2;
        }
    }

    /// Clears delay elements.
    pub fn reset(&mut self) {
        self.z1 = 0.0;
        self.z2 = 0.0;
    }

    /// Processes one sample in `f64` with coupled denormal flush.
    #[inline]
    pub fn process(&mut self, x: f32) -> f32 {
        let x = if x.is_finite() { f64::from(x) } else { 0.0 };
        let y = self.b0 * x + self.z1;
        let z1 = self.b1 * x - self.a1 * y + self.z2;
        let z2 = self.b2 * x - self.a2 * y;
        if z1.abs() < audio_device::biquad::DENORMAL_FLUSH
            && z2.abs() < audio_device::biquad::DENORMAL_FLUSH
        {
            self.z1 = 0.0;
            self.z2 = 0.0;
        } else {
            self.z1 = z1;
            self.z2 = z2;
        }
        y as f32
    }
}

/// Complete per-bus DSP state using state-preserving [`SmoothBiquad`] filters.
#[derive(Debug, Clone)]
pub struct BusStrip {
    volume: Smoother,
    mute_gain: Smoother,
    reverb_send: Smoother,
    lpf_mix: Smoother,
    lpf_hz: Smoother,
    filters: [SmoothBiquad; MAX_OUTPUT_CHANNELS],
    sample_rate: f64,
    smooth_frames: u32,
    muted: bool,
    lpf_enabled: bool,
}

impl BusStrip {
    #[must_use]
    pub fn new(sample_rate: u32) -> Self {
        let sr = f64::from(sample_rate.max(1));
        let default_hz = (sr * 0.45).min(20_000.0) as f32;
        let smooth_frames = ((f64::from(DEFAULT_SMOOTH_MS) * 1e-3 * sr).round() as u32).max(64);
        let mut filter = SmoothBiquad::passthrough();
        filter.set_low_pass(sr, f64::from(default_hz));
        Self {
            volume: Smoother::new(1.0),
            mute_gain: Smoother::new(1.0),
            reverb_send: Smoother::new(0.0),
            lpf_mix: Smoother::new(0.0),
            lpf_hz: Smoother::new(default_hz),
            filters: [filter; MAX_OUTPUT_CHANNELS],
            sample_rate: sr,
            smooth_frames,
            muted: false,
            lpf_enabled: false,
        }
    }

    pub fn set_volume(&mut self, volume: f32, ramp_frames: Option<u32>) {
        let v = if volume.is_finite() {
            volume.clamp(0.0, 4.0)
        } else {
            0.0
        };
        self.volume
            .set_target(v, ramp_frames.unwrap_or(self.smooth_frames));
    }

    pub fn set_mute(&mut self, muted: bool, ramp_frames: Option<u32>) {
        self.muted = muted;
        self.mute_gain.set_target(
            if muted { 0.0 } else { 1.0 },
            ramp_frames.unwrap_or(self.smooth_frames),
        );
    }

    pub fn set_low_pass(&mut self, cutoff_hz: Option<f32>) {
        match cutoff_hz {
            Some(hz) if hz.is_finite() => {
                let nyq = (self.sample_rate * 0.45) as f32;
                let clamped = hz.clamp(40.0, nyq.max(40.0));
                if !self.lpf_enabled {
                    self.lpf_hz.reset(clamped);
                    for f in &mut self.filters {
                        f.reset();
                        f.set_low_pass(self.sample_rate, f64::from(clamped));
                    }
                } else {
                    self.lpf_hz.set_target(clamped, self.smooth_frames);
                }
                self.lpf_enabled = true;
                self.lpf_mix.set_target(1.0, self.smooth_frames);
            }
            _ => {
                self.lpf_enabled = false;
                self.lpf_mix.set_target(0.0, self.smooth_frames);
            }
        }
    }

    pub fn set_reverb_send(&mut self, send: f32, ramp_frames: Option<u32>) {
        let s = if send.is_finite() {
            send.clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.reverb_send
            .set_target(s, ramp_frames.unwrap_or(self.smooth_frames));
    }

    #[must_use]
    pub const fn is_muted(&self) -> bool {
        self.muted
    }

    /// Processes `buf` (`frames * channels` interleaved samples) in place, applying LPF, volume,
    /// and mute smoothly, and optionally accumulating `reverb_send` into `reverb_bus` (`frames * 2`
    /// stereo mono-sum/L-R send buffer).
    pub fn process_in_place(
        &mut self,
        buf: &mut [f32],
        channels: usize,
        frames: usize,
        mut reverb_bus: Option<&mut [f32]>,
    ) {
        let lpf_active =
            self.lpf_enabled || self.lpf_mix.current() > 1e-6 || self.lpf_mix.is_ramping();

        if !lpf_active
            && !self.volume.is_ramping()
            && !self.mute_gain.is_ramping()
            && !self.reverb_send.is_ramping()
        {
            let gain = self.volume.current() * self.mute_gain.current();
            let send = self.reverb_send.current();
            let total = frames * channels;
            if (gain - 1.0).abs() > 1e-7 {
                for s in &mut buf[..total] {
                    *s *= gain;
                }
            }
            if let Some(rev) = reverb_bus.as_deref_mut()
                && send > 1e-6
            {
                if channels == 2 {
                    for frame in 0..frames {
                        rev[frame * 2] += buf[frame * 2] * send;
                        rev[frame * 2 + 1] += buf[frame * 2 + 1] * send;
                    }
                } else {
                    for frame in 0..frames {
                        let base = frame * channels;
                        let (l, r) = stereo_tap(&buf[base..base + channels]);
                        rev[frame * 2] += l * send;
                        rev[frame * 2 + 1] += r * send;
                    }
                }
            }
            return;
        }

        for frame in 0..frames {
            let vol = self.volume.next_value();
            let mute = self.mute_gain.next_value();
            let gain = vol * mute;
            let send = self.reverb_send.next_value();
            let mix = self.lpf_mix.next_value();

            if lpf_active && self.lpf_hz.is_ramping() {
                let hz = self.lpf_hz.next_value();
                // Recompute RBJ coefficients every 16 frames during a sweep to stay lightweight.
                if (frame & 15) == 0 || !self.lpf_hz.is_ramping() {
                    for f in self.filters.iter_mut().take(channels) {
                        f.set_low_pass(self.sample_rate, f64::from(hz));
                    }
                }
            }

            let base = frame * channels;
            for c in 0..channels {
                let dry = buf[base + c];
                let shaped = if lpf_active {
                    let wet = self.filters[c].process(dry);
                    dry + (wet - dry) * mix
                } else {
                    dry
                };
                buf[base + c] = shaped * gain;
            }

            if let Some(rev) = reverb_bus.as_deref_mut()
                && send > 1e-6
            {
                let (l, r) = stereo_tap(&buf[base..base + channels]);
                rev[frame * 2] += l * send;
                rev[frame * 2 + 1] += r * send;
            }
        }
    }
}

/// Folds an interleaved frame (2, 6, or 8 channels) down to a stereo pair for reverb send input.
#[inline]
pub fn stereo_tap(frame: &[f32]) -> (f32, f32) {
    match frame.len() {
        0 => (0.0, 0.0),
        1 => (frame[0], frame[0]),
        2 => (frame[0], frame[1]),
        6 => {
            // FL, FR, FC, LFE, BL, BR
            let c = frame[2] * 0.707_106_77;
            (
                frame[0] + c + frame[4] * 0.707_106_77,
                frame[1] + c + frame[5] * 0.707_106_77,
            )
        }
        _ => {
            // 7.1: FL, FR, FC, LFE, BL, BR, SL, SR
            let c = frame[2] * 0.707_106_77;
            let l = frame[0] + c + (frame[4] + frame[6]) * 0.5;
            let r = frame[1] + c + (frame[5] + frame[7]) * 0.5;
            (l, r)
        }
    }
}

/// Configuration for side-chain ducking of the `Music` bus under the `Voice` bus.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DuckingConfig {
    pub enabled: bool,
    /// Side-chain trigger threshold in dBFS (default `-30.0` dBFS).
    pub threshold_db: f32,
    /// Maximum attenuation applied to Music in dB (negative, e.g. `-12.0` dB).
    pub duck_db: f32,
    /// Attack time constant in milliseconds (how fast music ducks when voice enters).
    pub attack_ms: f32,
    /// Release time constant in milliseconds (how fast music recovers after voice stops).
    pub release_ms: f32,
}

impl Default for DuckingConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            threshold_db: -30.0,
            duck_db: -12.0,
            attack_ms: 20.0,
            release_ms: 250.0,
        }
    }
}

/// Side-chain envelope follower that smoothly ducks one bus when another bus carries signal.
#[derive(Debug, Clone)]
pub struct SidechainDucker {
    config: DuckingConfig,
    sample_rate: f32,
    env: f32,
    gain: f32,
    det_attack_coeff: f32,
    det_release_coeff: f32,
    attack_coeff: f32,
    release_coeff: f32,
    threshold_lin: f32,
    duck_gain_lin: f32,
}

impl SidechainDucker {
    #[must_use]
    pub fn new(sample_rate: u32, config: DuckingConfig) -> Self {
        let sr = sample_rate.max(1) as f32;
        let mut s = Self {
            config,
            sample_rate: sr,
            env: 0.0,
            gain: 1.0,
            det_attack_coeff: one_pole_coeff(2.0, sr),
            det_release_coeff: one_pole_coeff(30.0, sr),
            attack_coeff: 0.0,
            release_coeff: 0.0,
            threshold_lin: 0.0,
            duck_gain_lin: 1.0,
        };
        s.set_config(config);
        s
    }

    pub fn set_config(&mut self, config: DuckingConfig) {
        self.config = config;
        self.attack_coeff = one_pole_coeff(config.attack_ms.max(0.5), self.sample_rate);
        self.release_coeff = one_pole_coeff(config.release_ms.max(1.0), self.sample_rate);
        self.threshold_lin = db_to_linear(config.threshold_db.clamp(-96.0, 0.0));
        self.duck_gain_lin = db_to_linear(config.duck_db.clamp(-60.0, 0.0));
    }

    #[must_use]
    pub const fn current_gain(&self) -> f32 {
        self.gain
    }

    /// Reads `sidechain` (`Voice` bus) and smoothly applies ducking gain to `target` (`Music` bus).
    pub fn process(
        &mut self,
        sidechain: &[f32],
        target: &mut [f32],
        channels: usize,
        frames: usize,
    ) {
        if !self.config.enabled && (self.gain - 1.0).abs() <= 1e-7 && self.env == 0.0 {
            return;
        }
        let det_att = self.det_attack_coeff;
        let det_rel = self.det_release_coeff;
        let att = self.attack_coeff;
        let rel = self.release_coeff;
        let thresh = self.threshold_lin;
        let duck_g = self.duck_gain_lin;
        let enabled = self.config.enabled;
        let mut env = self.env;
        let mut gain = self.gain;

        if channels == 2 {
            for frame in 0..frames {
                let base = frame * 2;
                let peak = sidechain[base].abs().max(sidechain[base + 1].abs());
                let det_coeff = if peak > env { det_att } else { det_rel };
                env = peak + det_coeff * (env - peak);
                if env < REVERB_DENORMAL_FLUSH {
                    env = 0.0;
                }
                let desired_gain = if enabled && env > thresh { duck_g } else { 1.0 };
                let coeff = if desired_gain < gain { att } else { rel };
                gain = desired_gain + coeff * (gain - desired_gain);
                target[base] *= gain;
                target[base + 1] *= gain;
            }
        } else {
            for frame in 0..frames {
                let base = frame * channels;
                let mut peak = 0.0_f32;
                for &s in &sidechain[base..base + channels] {
                    peak = peak.max(s.abs());
                }
                let det_coeff = if peak > env { det_att } else { det_rel };
                env = peak + det_coeff * (env - peak);
                if env < REVERB_DENORMAL_FLUSH {
                    env = 0.0;
                }
                let desired_gain = if enabled && env > thresh { duck_g } else { 1.0 };
                let coeff = if desired_gain < gain { att } else { rel };
                gain = desired_gain + coeff * (gain - desired_gain);
                for dst in &mut target[base..base + channels] {
                    *dst *= gain;
                }
            }
        }
        self.env = env;
        self.gain = gain;
    }
}

#[inline]
fn one_pole_coeff(ms: f32, sample_rate: f32) -> f32 {
    if ms <= 0.0 {
        0.0
    } else {
        (-1.0 / (ms * 1e-3 * sample_rate)).exp()
    }
}

/// Parameters controlling the 8-line Hadamard FDN algorithmic reverb.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ReverbParams {
    /// RT60 decay time in seconds (`0.1..=12.0`).
    pub decay_secs: f32,
    /// High-frequency damping in `[0.0, 0.95]` (`0.0` = bright, `0.8` = dark).
    pub damping: f32,
    /// Pre-delay before early reflections in milliseconds (`0.0..=80.0`).
    pub pre_delay_ms: f32,
    /// Master wet return level (`0.0..=2.0`).
    pub wet_level: f32,
    /// Room size multiplier scaling delay lengths (`0.5..=1.2`).
    pub room_size: f32,
}

impl Default for ReverbParams {
    fn default() -> Self {
        Self {
            decay_secs: 1.4,
            damping: 0.35,
            pre_delay_ms: 12.0,
            wet_level: 0.5,
            room_size: 1.0,
        }
    }
}

const FDN_LINES: usize = 8;
/// Mutually prime base delay lengths at 48 kHz (~24–57 ms).
const FDN_BASE_DELAYS_48K: [usize; FDN_LINES] = [1151, 1361, 1579, 1789, 2017, 2243, 2477, 2731];
const FDN_MAX_DELAY_SAMPLES: usize = 16_384;
const MAX_PRE_DELAY_SAMPLES: usize = 16_384;

/// Zero-alloc 8-channel orthogonal Hadamard Feedback Delay Network (FDN) reverb.
#[derive(Debug, Clone)]
pub struct FdnReverb {
    sample_rate: u32,
    params: ReverbParams,
    wet_smoother: Smoother,
    pre_delay_l: Box<[f32]>,
    pre_delay_r: Box<[f32]>,
    pre_write: usize,
    pre_len: usize,
    lines: [Box<[f32]>; FDN_LINES],
    line_len: [usize; FDN_LINES],
    line_pos: [usize; FDN_LINES],
    line_gain: [f32; FDN_LINES],
    damp_state: [f32; FDN_LINES],
    damping: f32,
    smooth_frames: u32,
}

impl FdnReverb {
    /// Pre-allocates all delay lines once for `sample_rate`.
    #[must_use]
    pub fn new(sample_rate: u32, params: ReverbParams) -> Self {
        let sr = sample_rate.max(1);
        let smooth_frames =
            ((f64::from(DEFAULT_SMOOTH_MS) * 1e-3 * f64::from(sr)).round() as u32).max(64);
        let lines =
            std::array::from_fn(|_| vec![0.0_f32; FDN_MAX_DELAY_SAMPLES].into_boxed_slice());
        let mut rev = Self {
            sample_rate: sr,
            params,
            wet_smoother: Smoother::new(params.wet_level.clamp(0.0, 2.0)),
            pre_delay_l: vec![0.0_f32; MAX_PRE_DELAY_SAMPLES].into_boxed_slice(),
            pre_delay_r: vec![0.0_f32; MAX_PRE_DELAY_SAMPLES].into_boxed_slice(),
            pre_write: 0,
            pre_len: 1,
            lines,
            line_len: [1024; FDN_LINES],
            line_pos: [0; FDN_LINES],
            line_gain: [0.5; FDN_LINES],
            damp_state: [0.0; FDN_LINES],
            damping: 0.35,
            smooth_frames,
        };
        rev.set_params(params);
        rev.wet_smoother.reset(params.wet_level.clamp(0.0, 2.0));
        rev
    }

    /// Updates reverb parameters smoothly with zero allocations.
    pub fn set_params(&mut self, params: ReverbParams) {
        let decay = params.decay_secs.clamp(0.08, 15.0);
        let damping = params.damping.clamp(0.0, 0.95);
        let pre_ms = params.pre_delay_ms.clamp(0.0, 80.0);
        let wet = params.wet_level.clamp(0.0, 2.0);
        let size = params.room_size.clamp(0.4, 1.3);

        self.params = ReverbParams {
            decay_secs: decay,
            damping,
            pre_delay_ms: pre_ms,
            wet_level: wet,
            room_size: size,
        };
        self.damping = damping;
        self.wet_smoother.set_target(wet, self.smooth_frames);

        let sr_f = self.sample_rate as f32;
        self.pre_len =
            ((pre_ms * 1e-3 * sr_f).round() as usize).clamp(1, MAX_PRE_DELAY_SAMPLES - 1);

        let rate_scale = sr_f / 48_000.0;
        for i in 0..FDN_LINES {
            let len = ((FDN_BASE_DELAYS_48K[i] as f32 * rate_scale * size).round() as usize)
                .clamp(64, FDN_MAX_DELAY_SAMPLES - 1);
            self.line_len[i] = len;
            if self.line_pos[i] >= len {
                self.line_pos[i] %= len;
            }
            // Exact RT60 decay per delay pass: g = 10^(-3 * delay_sec / decay_secs).
            let delay_sec = len as f32 / sr_f;
            self.line_gain[i] = 10.0_f32.powf(-3.0 * delay_sec / decay).clamp(0.0, 0.995);
        }
    }

    /// Processes stereo interleaved `reverb_in` (`frames * 2`) and adds wet reverb return directly
    /// into `master_out` (`frames * channels`).
    pub fn process_add(
        &mut self,
        reverb_in: &[f32],
        master_out: &mut [f32],
        channels: usize,
        frames: usize,
    ) {
        // Orthogonal 8x8 Walsh-Hadamard normalization: 1 / sqrt(8).
        const INV_SQRT_8: f32 = 0.353_553_38;

        let damp = self.damping;
        let one_minus_damp = 1.0 - damp;

        for frame in 0..frames {
            let in_l = reverb_in[frame * 2];
            let in_r = reverb_in[frame * 2 + 1];

            // Pre-delay circular buffer.
            let pre_read =
                (self.pre_write + MAX_PRE_DELAY_SAMPLES - self.pre_len) % MAX_PRE_DELAY_SAMPLES;
            let pd_l = self.pre_delay_l[pre_read];
            let pd_r = self.pre_delay_r[pre_read];
            self.pre_delay_l[self.pre_write] = in_l;
            self.pre_delay_r[self.pre_write] = in_r;
            self.pre_write = (self.pre_write + 1) % MAX_PRE_DELAY_SAMPLES;

            // Read 8 delay lines and apply per-line 1-pole damping + RT60 gain.
            let mut d = [0.0_f32; FDN_LINES];
            for i in 0..FDN_LINES {
                let raw = self.lines[i][self.line_pos[i]];
                let lp = one_minus_damp * raw + damp * self.damp_state[i];
                let clean = if lp.abs() < REVERB_DENORMAL_FLUSH {
                    0.0
                } else {
                    lp
                };
                self.damp_state[i] = clean;
                d[i] = clean * self.line_gain[i];
            }

            // In-place 8-point Fast Walsh-Hadamard Transform (orthogonal energy-preserving mix).
            let mut h = d;
            // Stage 1 (stride 1)
            for i in (0..8).step_by(2) {
                let a = h[i];
                let b = h[i + 1];
                h[i] = a + b;
                h[i + 1] = a - b;
            }
            // Stage 2 (stride 2)
            for base in [0, 4] {
                for j in 0..2 {
                    let a = h[base + j];
                    let b = h[base + j + 2];
                    h[base + j] = a + b;
                    h[base + j + 2] = a - b;
                }
            }
            // Stage 3 (stride 4)
            for j in 0..4 {
                let a = h[j];
                let b = h[j + 4];
                h[j] = (a + b) * INV_SQRT_8;
                h[j + 4] = (a - b) * INV_SQRT_8;
            }

            // Inject stereo input evenly across even/odd lines and write back.
            let inj_l = pd_l * 0.5;
            let inj_r = pd_r * 0.5;
            for i in 0..FDN_LINES {
                let inj = if (i & 1) == 0 { inj_l } else { inj_r };
                let pos = self.line_pos[i];
                self.lines[i][pos] = h[i] + inj;
                let next = pos + 1;
                self.line_pos[i] = if next >= self.line_len[i] { 0 } else { next };
            }

            let wet = self.wet_smoother.next_value();
            if wet <= 1e-6 {
                continue;
            }

            let out_base = frame * channels;
            let tap_fl = (d[0] + d[2] - d[4] + d[6]) * 0.35 * wet;
            let tap_fr = (d[1] - d[3] + d[5] + d[7]) * 0.35 * wet;
            match channels {
                2 => {
                    master_out[out_base] += tap_fl;
                    master_out[out_base + 1] += tap_fr;
                }
                6 => {
                    let tap_bl = (d[0] - d[2] + d[4] - d[6]) * 0.35 * wet;
                    let tap_br = (-d[1] + d[3] + d[5] - d[7]) * 0.35 * wet;
                    let tap_fc = (d[0] + d[1]) * 0.25 * wet;
                    master_out[out_base] += tap_fl;
                    master_out[out_base + 1] += tap_fr;
                    master_out[out_base + 2] += tap_fc;
                    // LFE (index 3) receives no reverb.
                    master_out[out_base + 4] += tap_bl;
                    master_out[out_base + 5] += tap_br;
                }
                8 => {
                    let tap_bl = (d[0] - d[2] + d[4] - d[6]) * 0.30 * wet;
                    let tap_br = (-d[1] + d[3] + d[5] - d[7]) * 0.30 * wet;
                    let tap_sl = (d[2] + d[6] - d[0]) * 0.30 * wet;
                    let tap_sr = (d[3] + d[7] - d[1]) * 0.30 * wet;
                    let tap_fc = (d[0] + d[1]) * 0.22 * wet;
                    master_out[out_base] += tap_fl;
                    master_out[out_base + 1] += tap_fr;
                    master_out[out_base + 2] += tap_fc;
                    master_out[out_base + 4] += tap_bl;
                    master_out[out_base + 5] += tap_br;
                    master_out[out_base + 6] += tap_sl;
                    master_out[out_base + 7] += tap_sr;
                }
                _ => {
                    for c in 0..channels {
                        master_out[out_base + c] += if (c & 1) == 0 { tap_fl } else { tap_fr };
                    }
                }
            }
        }
    }
}

/// Configuration for the master lookahead brick-wall limiter.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LimiterConfig {
    pub enabled: bool,
    /// Brick-wall ceiling in dBFS (default `-0.3` dBFS, clamped to `[-24.0, 0.0]`).
    pub ceiling_db: f32,
    /// Lookahead latency in milliseconds (`0.0..=10.0`, default `2.0` ms).
    pub lookahead_ms: f32,
    /// Gain release time constant in milliseconds (`5.0..=500.0`, default `60.0` ms).
    pub release_ms: f32,
}

impl Default for LimiterConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            ceiling_db: -0.3,
            lookahead_ms: 2.0,
            release_ms: 60.0,
        }
    }
}

/// Zero-alloc multichannel-linked lookahead brick-wall limiter.
///
/// Guarantees that every finite output sample stays strictly within `[-ceiling_lin, ceiling_lin]`.
#[derive(Debug, Clone)]
pub struct LookaheadLimiter {
    config: LimiterConfig,
    sample_rate: u32,
    channels: usize,
    ceiling_lin: f32,
    delay_frames: usize,
    max_delay_frames: usize,
    delay_buf: Box<[f32]>,
    write_pos: usize,
    // Fixed-capacity monotonic deque of `(sample_index, peak)` for O(1) sliding-window max.
    deque_idx: Box<[u64]>,
    deque_val: Box<[f32]>,
    deque_head: usize,
    deque_tail: usize,
    deque_cap: usize,
    sample_clock: u64,
    gain: f32,
    attack_coeff: f32,
    release_coeff: f32,
}

impl LookaheadLimiter {
    /// Pre-allocates delay and peak-window storage once for `sample_rate` and `channels`.
    #[must_use]
    pub fn new(sample_rate: u32, channels: usize, config: LimiterConfig) -> Self {
        let sr = sample_rate.max(1);
        let ch = channels.clamp(1, MAX_OUTPUT_CHANNELS);
        let max_delay_frames = ((0.012 * f64::from(sr)).ceil() as usize).max(16);
        let deque_cap = (max_delay_frames + 4).next_power_of_two();
        let mut lim = Self {
            config,
            sample_rate: sr,
            channels: ch,
            ceiling_lin: 1.0,
            delay_frames: 0,
            max_delay_frames,
            delay_buf: vec![0.0_f32; (max_delay_frames + 1) * ch].into_boxed_slice(),
            write_pos: 0,
            deque_idx: vec![0_u64; deque_cap].into_boxed_slice(),
            deque_val: vec![0.0_f32; deque_cap].into_boxed_slice(),
            deque_head: 0,
            deque_tail: 0,
            deque_cap,
            sample_clock: 0,
            gain: 1.0,
            attack_coeff: 0.0,
            release_coeff: 0.0,
        };
        lim.set_config(config);
        lim
    }

    /// Updates limiter settings without allocating.
    pub fn set_config(&mut self, config: LimiterConfig) {
        let ceiling_db = config.ceiling_db.clamp(-24.0, 0.0);
        let lookahead_ms = config.lookahead_ms.clamp(0.0, 10.0);
        let release_ms = config.release_ms.clamp(5.0, 500.0);
        self.config = LimiterConfig {
            enabled: config.enabled,
            ceiling_db,
            lookahead_ms,
            release_ms,
        };
        self.ceiling_lin = db_to_linear(ceiling_db);
        let target_delay = ((lookahead_ms * 1e-3 * self.sample_rate as f32).round() as usize)
            .min(self.max_delay_frames);
        if target_delay != self.delay_frames {
            self.delay_frames = target_delay;
            self.delay_buf.fill(0.0);
            self.write_pos = 0;
            self.deque_head = 0;
            self.deque_tail = 0;
            self.gain = 1.0;
        }
        let attack_ms = (lookahead_ms * 0.35).max(0.1);
        self.attack_coeff = one_pole_coeff(attack_ms, self.sample_rate as f32);
        self.release_coeff = one_pole_coeff(release_ms, self.sample_rate as f32);
    }

    /// Current lookahead latency in frames.
    #[must_use]
    pub const fn latency_frames(&self) -> usize {
        if self.config.enabled {
            self.delay_frames
        } else {
            0
        }
    }

    /// Linear ceiling amplitude corresponding to `ceiling_db`.
    #[must_use]
    pub const fn ceiling_linear(&self) -> f32 {
        self.ceiling_lin
    }

    /// Processes `buf` (`frames * self.channels` interleaved samples) in place.
    pub fn process_in_place(&mut self, buf: &mut [f32], frames: usize) {
        if !self.config.enabled {
            return;
        }
        let ch = self.channels;
        let ceil = self.ceiling_lin;
        let safe_ceil = ceil * LIMITER_HEADROOM;
        let delay = self.delay_frames;
        let ring_len = self.max_delay_frames + 1;
        let dq_mask = self.deque_cap - 1;
        let att = self.attack_coeff;
        let rel = self.release_coeff;

        let mut write_pos = self.write_pos;
        let mut read_pos = if write_pos >= delay {
            write_pos - delay
        } else {
            write_pos + ring_len - delay
        };
        let mut dq_head = self.deque_head;
        let mut dq_tail = self.deque_tail;
        let mut sample_clock = self.sample_clock;
        let mut gain = self.gain;

        if ch == 2 {
            for frame in 0..frames {
                let base = frame * 2;
                let s0 = buf[base];
                let s1 = buf[base + 1];
                let c0 = if s0.is_finite() { s0 } else { 0.0 };
                let c1 = if s1.is_finite() { s1 } else { 0.0 };
                let in_peak = c0.abs().max(c1.abs());

                let now = sample_clock;
                sample_clock = now.wrapping_add(1);
                let window_start = now.saturating_sub(delay as u64);

                while dq_head != dq_tail && self.deque_idx[dq_head & dq_mask] < window_start {
                    dq_head = dq_head.wrapping_add(1);
                }
                while dq_head != dq_tail
                    && self.deque_val[dq_tail.wrapping_sub(1) & dq_mask] <= in_peak
                {
                    dq_tail = dq_tail.wrapping_sub(1);
                }
                self.deque_idx[dq_tail & dq_mask] = now;
                self.deque_val[dq_tail & dq_mask] = in_peak;
                dq_tail = dq_tail.wrapping_add(1);

                let window_peak = self.deque_val[dq_head & dq_mask];

                let (d0, d1) = if delay == 0 {
                    (c0, c1)
                } else {
                    let w_off = write_pos * 2;
                    self.delay_buf[w_off] = c0;
                    self.delay_buf[w_off + 1] = c1;
                    let r_off = read_pos * 2;
                    let out_pair = (self.delay_buf[r_off], self.delay_buf[r_off + 1]);
                    write_pos += 1;
                    if write_pos == ring_len {
                        write_pos = 0;
                    }
                    read_pos += 1;
                    if read_pos == ring_len {
                        read_pos = 0;
                    }
                    out_pair
                };
                let delayed_peak = d0.abs().max(d1.abs());

                let target_gain = if window_peak > safe_ceil {
                    safe_ceil / window_peak
                } else {
                    1.0
                };
                let coeff = if target_gain < gain { att } else { rel };
                gain = target_gain + coeff * (gain - target_gain);

                if delayed_peak > safe_ceil {
                    let strict_max_gain = safe_ceil / delayed_peak;
                    if gain > strict_max_gain {
                        gain = strict_max_gain;
                    }
                }

                buf[base] = (d0 * gain).clamp(-ceil, ceil);
                buf[base + 1] = (d1 * gain).clamp(-ceil, ceil);
            }
        } else {
            for frame in 0..frames {
                let base = frame * ch;
                let mut in_peak = 0.0_f32;
                for c in 0..ch {
                    let s = buf[base + c];
                    let clean = if s.is_finite() { s } else { 0.0 };
                    buf[base + c] = clean;
                    in_peak = in_peak.max(clean.abs());
                }

                let now = sample_clock;
                sample_clock = now.wrapping_add(1);
                let window_start = now.saturating_sub(delay as u64);

                while dq_head != dq_tail && self.deque_idx[dq_head & dq_mask] < window_start {
                    dq_head = dq_head.wrapping_add(1);
                }
                while dq_head != dq_tail
                    && self.deque_val[dq_tail.wrapping_sub(1) & dq_mask] <= in_peak
                {
                    dq_tail = dq_tail.wrapping_sub(1);
                }
                self.deque_idx[dq_tail & dq_mask] = now;
                self.deque_val[dq_tail & dq_mask] = in_peak;
                dq_tail = dq_tail.wrapping_add(1);

                let window_peak = self.deque_val[dq_head & dq_mask];

                let mut delayed = [0.0_f32; MAX_OUTPUT_CHANNELS];
                let mut delayed_peak = 0.0_f32;
                if delay == 0 {
                    for c in 0..ch {
                        delayed[c] = buf[base + c];
                        delayed_peak = delayed_peak.max(delayed[c].abs());
                    }
                } else {
                    let w_off = write_pos * ch;
                    for c in 0..ch {
                        self.delay_buf[w_off + c] = buf[base + c];
                    }
                    let r_off = read_pos * ch;
                    for c in 0..ch {
                        delayed[c] = self.delay_buf[r_off + c];
                        delayed_peak = delayed_peak.max(delayed[c].abs());
                    }
                    write_pos += 1;
                    if write_pos == ring_len {
                        write_pos = 0;
                    }
                    read_pos += 1;
                    if read_pos == ring_len {
                        read_pos = 0;
                    }
                }

                let target_gain = if window_peak > safe_ceil {
                    safe_ceil / window_peak
                } else {
                    1.0
                };

                let coeff = if target_gain < gain { att } else { rel };
                gain = target_gain + coeff * (gain - target_gain);

                if delayed_peak > safe_ceil {
                    let strict_max_gain = safe_ceil / delayed_peak;
                    if gain > strict_max_gain {
                        gain = strict_max_gain;
                    }
                }

                for c in 0..ch {
                    buf[base + c] = (delayed[c] * gain).clamp(-ceil, ceil);
                }
            }
        }

        self.write_pos = write_pos;
        self.deque_head = dq_head;
        self.deque_tail = dq_tail;
        self.sample_clock = sample_clock;
        self.gain = gain;
    }
}

/// Waveform shape for a per-voice low-frequency oscillator ([`VoiceLfo`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LfoWaveform {
    #[default]
    Sine,
    Triangle,
    Square,
    Saw,
}

/// Voice parameter driven by a per-voice LFO or ADSR envelope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VoiceModTarget {
    /// Linear amplitude modulation (`depth` in `[0.0, 1.0]` for LFO tremolo / envelope scaling).
    #[default]
    Gain,
    /// Pitch modulation in semitones (`depth` = peak semitone offset).
    PitchSemitones,
    /// Additive low-pass cutoff modulation in Hz (`depth` = peak Hz offset around base cutoff).
    LowPassHz,
}

/// Per-voice bipolar LFO (`[-1.0, +1.0] * depth`) running directly on the audio thread.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VoiceLfo {
    pub waveform: LfoWaveform,
    /// Oscillation rate in Hz (`0.05..=40.0`).
    pub rate_hz: f32,
    /// Modulation depth (units depend on [`VoiceModTarget`]).
    pub depth: f32,
    pub target: VoiceModTarget,
}

/// Per-voice unipolar ADSR envelope (`[0.0, 1.0]`) running directly on the audio thread.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VoiceEnvelope {
    pub attack_ms: f32,
    pub decay_ms: f32,
    /// Sustain level in `[0.0, 1.0]`.
    pub sustain: f32,
    pub release_ms: f32,
    /// Modulation depth (for `Gain`, `1.0` scales gain directly by envelope; for `PitchSemitones`
    /// or `LowPassHz`, sets the peak offset at envelope = `1.0`).
    pub depth: f32,
    pub target: VoiceModTarget,
}

/// Zero-allocation (`Copy`) per-voice modulation configuration.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct VoiceModConfig {
    pub lfo: Option<VoiceLfo>,
    pub envelope: Option<VoiceEnvelope>,
}

impl VoiceModConfig {
    #[inline]
    #[must_use]
    pub const fn is_active(&self) -> bool {
        self.lfo.is_some() || self.envelope.is_some()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EnvStage {
    Attack,
    Decay,
    Sustain,
    Release,
    Done,
}

/// Evaluated per-sample modulation outputs applied inside [`crate::voice::VoiceSlot`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct VoiceModSample {
    pub gain_mult: f32,
    pub pitch_st: f32,
    pub lpf_hz_offset: f32,
    pub drives_lpf: bool,
}

/// Pre-allocated (`Copy`) runtime state for per-voice LFO and ADSR modulation.
#[derive(Debug, Clone, Copy)]
pub(crate) struct VoiceModState {
    config: VoiceModConfig,
    sample_rate: f64,
    lfo_phase: f64,
    env_stage: EnvStage,
    env_level: f32,
}

impl VoiceModState {
    #[must_use]
    pub const fn new(sample_rate: u32) -> Self {
        Self {
            config: VoiceModConfig {
                lfo: None,
                envelope: None,
            },
            sample_rate: sample_rate as f64,
            lfo_phase: 0.0,
            env_stage: EnvStage::Done,
            env_level: 0.0,
        }
    }

    pub fn reset(&mut self, config: VoiceModConfig) {
        self.config = config;
        self.lfo_phase = 0.0;
        if let Some(env) = config.envelope {
            if env.attack_ms <= 0.0 {
                self.env_level = 1.0;
                self.env_stage = if env.decay_ms <= 0.0 {
                    self.env_level = env.sustain.clamp(0.0, 1.0);
                    EnvStage::Sustain
                } else {
                    EnvStage::Decay
                };
            } else {
                self.env_level = 0.0;
                self.env_stage = EnvStage::Attack;
            }
        } else {
            self.env_level = 0.0;
            self.env_stage = EnvStage::Done;
        }
    }

    pub fn set_config(&mut self, config: VoiceModConfig) {
        let env_changed = self.config.envelope != config.envelope;
        self.config = config;
        if env_changed {
            self.reset(config);
        }
    }

    pub fn trigger_release(&mut self) {
        if self.config.envelope.is_some() && self.env_stage != EnvStage::Done {
            self.env_stage = EnvStage::Release;
        }
    }

    #[inline]
    #[must_use]
    pub const fn is_active(&self) -> bool {
        self.config.is_active()
    }

    #[inline]
    pub fn next_sample(&mut self) -> VoiceModSample {
        let mut gain_mult = 1.0_f32;
        let mut pitch_st = 0.0_f32;
        let mut lpf_hz_offset = 0.0_f32;
        let mut drives_lpf = false;

        if let Some(lfo) = self.config.lfo {
            let p = self.lfo_phase as f32;
            let raw = match lfo.waveform {
                LfoWaveform::Sine => (std::f32::consts::TAU * p).sin(),
                LfoWaveform::Triangle => 1.0 - 4.0 * ((p + 0.25).fract() - 0.5).abs(),
                LfoWaveform::Square => {
                    if p < 0.5 {
                        1.0
                    } else {
                        -1.0
                    }
                }
                LfoWaveform::Saw => 2.0 * p - 1.0,
            };
            let rate = f64::from(lfo.rate_hz.clamp(0.01, 60.0));
            self.lfo_phase = (self.lfo_phase + rate / self.sample_rate.max(1.0)).fract();

            let val = raw * lfo.depth;
            match lfo.target {
                VoiceModTarget::Gain => gain_mult *= (1.0 + val).clamp(0.0, 4.0),
                VoiceModTarget::PitchSemitones => pitch_st += val,
                VoiceModTarget::LowPassHz => {
                    lpf_hz_offset += val;
                    drives_lpf = true;
                }
            }
        }

        if let Some(env) = self.config.envelope {
            let sr = self.sample_rate.max(1.0) as f32;
            let sustain = env.sustain.clamp(0.0, 1.0);
            match self.env_stage {
                EnvStage::Attack => {
                    let frames = (env.attack_ms.max(0.0) * 1e-3 * sr).max(1.0);
                    self.env_level += 1.0 / frames;
                    if self.env_level >= 1.0 {
                        self.env_level = 1.0;
                        self.env_stage = if env.decay_ms <= 0.0 {
                            self.env_level = sustain;
                            EnvStage::Sustain
                        } else {
                            EnvStage::Decay
                        };
                    }
                }
                EnvStage::Decay => {
                    let frames = (env.decay_ms.max(0.0) * 1e-3 * sr).max(1.0);
                    self.env_level -= (1.0 - sustain) / frames;
                    if self.env_level <= sustain {
                        self.env_level = sustain;
                        self.env_stage = EnvStage::Sustain;
                    }
                }
                EnvStage::Sustain => {
                    self.env_level = sustain;
                }
                EnvStage::Release => {
                    let frames = (env.release_ms.max(0.0) * 1e-3 * sr).max(1.0);
                    self.env_level -= 1.0 / frames;
                    if self.env_level <= 0.0 {
                        self.env_level = 0.0;
                        self.env_stage = EnvStage::Done;
                    }
                }
                EnvStage::Done => {
                    self.env_level = 0.0;
                }
            }

            let e = self.env_level;
            match env.target {
                VoiceModTarget::Gain => {
                    let d = env.depth.clamp(0.0, 1.0);
                    gain_mult *= (1.0 + (e - 1.0) * d).clamp(0.0, 4.0);
                }
                VoiceModTarget::PitchSemitones => pitch_st += e * env.depth,
                VoiceModTarget::LowPassHz => {
                    lpf_hz_offset += e * env.depth;
                    drives_lpf = true;
                }
            }
        }

        VoiceModSample {
            gain_mult,
            pitch_st,
            lpf_hz_offset,
            drives_lpf,
        }
    }
}

/// Configuration for the High Dynamic Range (HDR) loudness window.
///
/// When enabled, the window top smoothly tracks the loudest active voice above `threshold_db`,
/// pushing quieter sounds down by up to `window_db` so explosions/gunfire preserve punch without
/// clipping the master mix, and smoothly releasing back when loud sounds end.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HdrConfig {
    pub enabled: bool,
    /// Dynamic window width in dB (`1.0..=48.0`, default `12.0` dB).
    pub window_db: f32,
    /// Minimum loudness floor in dB where the window begins lifting (default `0.0` dB).
    pub threshold_db: f32,
    /// Attack time constant in ms for lifting the window when a loud sound enters.
    pub attack_ms: f32,
    /// Release time constant in ms for lowering the window back after loud sounds end.
    pub release_ms: f32,
}

impl Default for HdrConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            window_db: 12.0,
            threshold_db: 0.0,
            attack_ms: 10.0,
            release_ms: 250.0,
        }
    }
}

/// Zero-allocation runtime tracker for the mixer's HDR loudness window.
#[derive(Debug, Clone, Copy)]
pub struct HdrWindow {
    config: HdrConfig,
    sample_rate: f32,
    window_top_db: f32,
}

impl HdrWindow {
    #[must_use]
    pub fn new(sample_rate: u32, config: HdrConfig) -> Self {
        Self {
            config,
            sample_rate: sample_rate.max(1) as f32,
            window_top_db: config.threshold_db,
        }
    }

    pub fn set_config(&mut self, config: HdrConfig) {
        self.config = HdrConfig {
            enabled: config.enabled,
            window_db: config.window_db.clamp(1.0, 48.0),
            threshold_db: config.threshold_db.clamp(-96.0, 96.0),
            attack_ms: config.attack_ms.clamp(0.5, 500.0),
            release_ms: config.release_ms.clamp(5.0, 5_000.0),
        };
        if self.window_top_db < self.config.threshold_db {
            self.window_top_db = self.config.threshold_db;
        }
    }

    #[inline]
    #[must_use]
    pub const fn is_enabled(&self) -> bool {
        self.config.enabled
    }

    #[inline]
    #[must_use]
    pub const fn window_top_db(&self) -> f32 {
        self.window_top_db
    }

    /// Advances the smoothed HDR window top across a block of `frames` samples toward
    /// `max(threshold_db, peak_voice_db)`.
    pub fn update_block(&mut self, peak_voice_db: f32, frames: usize) {
        if !self.config.enabled {
            self.window_top_db = self.config.threshold_db;
            return;
        }
        let target = if peak_voice_db.is_finite() {
            peak_voice_db.max(self.config.threshold_db)
        } else {
            self.config.threshold_db
        };
        let dt_ms = (frames as f32 / self.sample_rate) * 1_000.0;
        let tau_ms = if target > self.window_top_db {
            self.config.attack_ms
        } else {
            self.config.release_ms
        };
        let coeff = if tau_ms <= 0.0 {
            0.0
        } else {
            (-dt_ms / tau_ms).exp()
        };
        self.window_top_db = target + coeff * (self.window_top_db - target);
    }

    /// Returns the linear gain multiplier (`<= 1.0`) applied to a voice whose effective HDR
    /// loudness is `voice_db`. Loudest sounds at `window_top_db` receive `1.0` (`0 dB`); quieter
    /// sounds are pushed down by up to `min(window_rise_db, window_db)` dB.
    #[inline]
    #[must_use]
    pub fn voice_gain_linear(&self, voice_db: f32) -> f32 {
        if !self.config.enabled {
            return 1.0;
        }
        let rise_db = (self.window_top_db - self.config.threshold_db).max(0.0);
        if rise_db <= 1e-4 {
            return 1.0;
        }
        let max_push = rise_db.min(self.config.window_db);
        let drop_below_top = (self.window_top_db - voice_db).clamp(0.0, max_push);
        db_to_linear(-drop_below_top)
    }
}
