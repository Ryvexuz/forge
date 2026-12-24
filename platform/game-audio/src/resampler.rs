//! Band-limited Kaiser-windowed sinc resampler with exact 1:1 passthrough and loop-aware tapping.
//!
//! - Uses a precomputed 1D prototype kernel (`HALF_WIDTH = 8`, `SUBDIV = 256`, 2,049 `f32` entries
//!   = ~8 KiB, fitting comfortably in L1 cache), allocated once at mixer initialization.
//! - For playback ratios `<= 1.0` (pitch down / normal speed), evaluates a 16-tap Kaiser-windowed
//!   sinc kernel (`beta = 6.0`, `fc = 0.44`) giving `< 0.1 dB` passband ripple up to `0.32 * Fs`
//!   and `> 60 dB` stopband attenuation.
//! - For playback ratios `> 1.0` (pitch up / downsampling), scales the filter cutoff by `1 / ratio`
//!   and widens the kernel support proportionally (capped at 64 taps) so high-frequency content above
//!   the output Nyquist is strongly attenuated instead of aliasing.
//! - When `ratio == 1.0` and the cursor sits on an integer frame (`frac == 0.0`), takes an exact
//!   zero-overhead passthrough path.
//! - Zero heap allocations during audio rendering.

use std::f64::consts::PI;

/// Half-width of the prototype sinc kernel in source samples (16 taps at ratio <= 1.0).
pub const SINC_HALF_WIDTH: usize = 8;
/// Sub-sample table resolution per unit sample offset.
const TABLE_SUBDIV: usize = 256;
/// Total prototype table entries covering `[0.0, SINC_HALF_WIDTH as f64]`.
const TABLE_LEN: usize = SINC_HALF_WIDTH * TABLE_SUBDIV + 1;
/// Maximum half-width when pitching far upward (caps work at 64 taps per sample).
const MAX_DOWNSAMPLE_HALF_WIDTH: isize = 32;
/// Prototype normalized cutoff frequency (`cycles / sample`).
const PROTOTYPE_CUTOFF: f64 = 0.44;
/// Kaiser window shape parameter (`beta = 6.0` gives ~63 dB sidelobe attenuation).
const KAISER_BETA: f64 = 6.0;

/// Half-open sample loop region `[start_frame, end_frame)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoopRegion {
    /// Inclusive first frame of the loop.
    pub start_frame: u64,
    /// Exclusive end frame of the loop (`end_frame > start_frame`).
    pub end_frame: u64,
}

impl LoopRegion {
    /// Creates a validated loop region with `start_frame < end_frame`.
    #[must_use]
    pub const fn new(start_frame: u64, end_frame: u64) -> Option<Self> {
        if end_frame > start_frame {
            Some(Self {
                start_frame,
                end_frame,
            })
        } else {
            None
        }
    }

    /// Length of the loop in frames.
    #[must_use]
    pub const fn len_frames(self) -> u64 {
        self.end_frame - self.start_frame
    }
}

/// Zeroth-order modified Bessel function of the first kind `I_0(x)` via power series.
fn bessel_i0(x: f64) -> f64 {
    let half_x = x * 0.5;
    let half_x2 = half_x * half_x;
    let mut sum = 1.0_f64;
    let mut term = 1.0_f64;
    for k in 1..=32 {
        let kf = f64::from(k);
        term *= half_x2 / (kf * kf);
        sum += term;
        if term < 1e-16 * sum {
            break;
        }
    }
    sum
}

/// Precomputed 1D Kaiser-windowed sinc prototype table (allocated once on mixer creation).
#[derive(Debug, Clone)]
pub struct SincTable {
    entries: Box<[f32; TABLE_LEN]>,
}

impl Default for SincTable {
    fn default() -> Self {
        Self::new()
    }
}

impl SincTable {
    /// Builds the Kaiser-windowed sinc prototype table.
    #[must_use]
    pub fn new() -> Self {
        let mut entries = Box::new([0.0_f32; TABLE_LEN]);
        let inv_i0 = 1.0 / bessel_i0(KAISER_BETA);
        let h_f64 = SINC_HALF_WIDTH as f64;
        let subdiv_f64 = TABLE_SUBDIV as f64;

        for (i, slot) in entries.iter_mut().enumerate() {
            let x = (i as f64) / subdiv_f64;
            if x >= h_f64 {
                *slot = 0.0;
                continue;
            }
            let arg = 2.0 * PROTOTYPE_CUTOFF * x;
            let sinc = if arg.abs() < 1e-12 {
                1.0
            } else {
                let pi_arg = PI * arg;
                pi_arg.sin() / pi_arg
            };
            let ratio = x / h_f64;
            let win_arg = (1.0 - ratio * ratio).max(0.0).sqrt();
            let window = bessel_i0(KAISER_BETA * win_arg) * inv_i0;
            *slot = (sinc * window) as f32;
        }
        Self { entries }
    }

    /// Evaluates the prototype kernel at non-negative offset `x` via linear interpolation.
    #[inline]
    pub fn lookup(&self, x: f64) -> f32 {
        let pos = x * (TABLE_SUBDIV as f64);
        let idx = pos as usize;
        if idx >= TABLE_LEN - 1 {
            return 0.0;
        }
        let frac = (pos - idx as f64) as f32;
        let a = self.entries[idx];
        let b = self.entries[idx + 1];
        a + (b - a) * frac
    }

    /// Resamples a single frame (up to 8 channels) from interleaved `samples` at fractional frame
    /// position `pos` with instantaneous playback speed `ratio` (`source_sr / mixer_sr * pitch`).
    ///
    /// When `loop_region` is `Some`, tap indices at or beyond `end_frame` (and before `start_frame`
    /// once `has_looped` is true) wrap seamlessly modulo the loop length.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub fn sample_frame(
        &self,
        samples: &[f32],
        channels: usize,
        total_frames: usize,
        pos: f64,
        ratio: f64,
        loop_region: Option<LoopRegion>,
        has_looped: bool,
        out: &mut [f32; 8],
    ) {
        let base_idx = pos.floor() as isize;
        let frac = pos - (base_idx as f64);

        // Exact 1:1 passthrough fast path (zero phase/amplitude error, single memory load).
        if (ratio - 1.0).abs() <= 1e-9 && frac.abs() <= 1e-9 {
            let mapped = map_index(base_idx, total_frames, loop_region, has_looped);
            if let Some(frame_idx) = mapped {
                let off = frame_idx * channels;
                for (dst, &src) in out
                    .iter_mut()
                    .take(channels)
                    .zip(&samples[off..off + channels])
                {
                    *dst = src;
                }
            } else {
                for dst in out.iter_mut().take(channels) {
                    *dst = 0.0;
                }
            }
            return;
        }

        let (scale, half_w) = if ratio > 1.0 {
            let s = 1.0 / ratio;
            let hw = ((SINC_HALF_WIDTH as f64) * ratio)
                .ceil()
                .min(MAX_DOWNSAMPLE_HALF_WIDTH as f64) as isize;
            (s, hw)
        } else {
            (1.0, SINC_HALF_WIDTH as isize)
        };

        let mut acc = [0.0_f32; 8];
        let mut weight_sum = 0.0_f32;

        let start_k = 1 - half_w;
        for k in start_k..=half_w {
            let dist = ((k as f64) - frac).abs() * scale;
            if dist >= SINC_HALF_WIDTH as f64 {
                continue;
            }
            let w = self.lookup(dist);
            weight_sum += w;
            if let Some(frame_idx) = map_index(base_idx + k, total_frames, loop_region, has_looped)
            {
                let off = frame_idx * channels;
                let src = &samples[off..off + channels];
                for c in 0..channels {
                    acc[c] += src[c] * w;
                }
            }
        }

        if weight_sum.abs() > 1e-7 {
            let inv_w = 1.0 / weight_sum;
            for c in 0..channels {
                out[c] = acc[c] * inv_w;
            }
        } else {
            for dst in out.iter_mut().take(channels) {
                *dst = 0.0;
            }
        }
    }

    /// Resamples a single frame from a linear sliding window (used by disk streaming voices),
    /// where `samples[0..window_frames * channels]` holds contiguous frames and `pos` is in
    /// `[0.0, window_frames as f64)`.
    #[inline]
    pub fn sample_window_frame(
        &self,
        samples: &[f32],
        channels: usize,
        window_frames: usize,
        pos: f64,
        ratio: f64,
        out: &mut [f32; 8],
    ) {
        self.sample_frame(
            samples,
            channels,
            window_frames,
            pos,
            ratio,
            None,
            false,
            out,
        );
    }
}

/// Maps a signed tap index onto `[0, total_frames)` with optional seamless loop wrapping.
#[inline]
fn map_index(
    idx: isize,
    total_frames: usize,
    loop_region: Option<LoopRegion>,
    has_looped: bool,
) -> Option<usize> {
    if total_frames == 0 {
        return None;
    }
    if let Some(lr) = loop_region {
        let start = lr.start_frame as isize;
        let end = (lr.end_frame as usize).min(total_frames) as isize;
        if end > start {
            let len = end - start;
            if idx >= end || (has_looped && idx < start) {
                let wrapped = start + (idx - start).rem_euclid(len);
                return Some(wrapped as usize);
            }
        }
    }
    if idx < 0 || idx >= total_frames as isize {
        None
    } else {
        Some(idx as usize)
    }
}
