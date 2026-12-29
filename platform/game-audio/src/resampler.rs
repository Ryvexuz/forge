//! Band-limited polyphase Kaiser-windowed sinc resampler with exact 1:1 passthrough,
//! straight-slice interior fast path, pre-normalized `(coeff, delta)` tables, and
//! runtime-detected AVX2+FMA vectorization with a portable 8-lane fallback.
//!
//! # Architecture
//! - Four pre-normalized polyphase filter banks (128 phases each, contiguous per tap, 32-byte
//!   aligned, storing `coeffs` and `deltas` per phase so `sum(c + sub * d) == 1.0` with zero
//!   per-sample weight accumulation or division):
//!   - Band 0 (`ratio <= 1.02`): 16 taps (`fc = 0.44`, `beta = 6.0`, 16 KiB)
//!   - Band 1 (`1.02 < ratio <= 1.28`): 24 taps (`fc = 0.44 / 1.28`, `beta = 6.0`, 24 KiB)
//!   - Band 2 (`1.28 < ratio <= 1.60`): 24 taps (`fc = 0.44 / 1.60`, `beta = 6.0`, 24 KiB)
//!   - Band 3 (`1.60 < ratio <= 2.10`): 32 taps (`fc = 0.44 / 2.10`, `beta = 6.0`, 32 KiB)
//! - Extreme pitch-up (`ratio > 2.10`) falls back to a scaled 1D Kaiser-sinc prototype up to 64 taps.
//! - Interior samples whose tap window does not touch a file or loop boundary read straight slices
//!   directly from the source buffer with zero per-tap index mapping.
//! - Zero heap allocations during audio rendering.

use std::f64::consts::PI;

/// Half-width of the prototype sinc kernel in source samples (16 taps at ratio <= 1.0).
pub const SINC_HALF_WIDTH: usize = 8;
/// Number of sub-sample polyphase phases per bank.
const POLYPHASE_PHASES: usize = 128;
/// Sub-sample table resolution for the extreme-ratio fallback prototype.
const PROTO_SUBDIV: usize = 256;
/// Total fallback prototype table entries covering `[0.0, SINC_HALF_WIDTH as f64]`.
const PROTO_LEN: usize = SINC_HALF_WIDTH * PROTO_SUBDIV + 1;
/// Maximum half-width when pitching far upward (`ratio > 2.10`, caps work at 64 taps).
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

    /// Where a loop is that has gone on up to `frame`.
    #[must_use]
    pub const fn wrap(self, frame: u64) -> u64 {
        match frame.checked_sub(self.end_frame) {
            Some(over) => self.start_frame + over % self.len_frames(),
            None => frame,
        }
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

/// Evaluates the continuous Kaiser-windowed sinc weight at signed distance `x` with half-width `h`
/// and cutoff `fc`.
#[inline]
fn kaiser_sinc_f64(x: f64, h: f64, fc: f64, inv_i0: f64) -> f64 {
    let ax = x.abs();
    if ax >= h {
        return 0.0;
    }
    let arg = 2.0 * fc * ax;
    let sinc = if arg < 1e-12 {
        1.0
    } else {
        let pi_arg = PI * arg;
        pi_arg.sin() / pi_arg
    };
    let ratio = ax / h;
    let win_arg = (1.0 - ratio * ratio).max(0.0).sqrt();
    sinc * bessel_i0(KAISER_BETA * win_arg) * inv_i0
}

/// Contiguous, 64-byte-aligned coefficient and delta vectors for one polyphase phase.
#[repr(C, align(64))]
#[derive(Debug, Clone, Copy)]
struct PhaseEntry<const TAPS: usize> {
    coeffs: [f32; TAPS],
    deltas: [f32; TAPS],
}

/// Pre-normalized polyphase filter bank storing `coeffs` and `deltas` for `POLYPHASE_PHASES`
/// fractional offsets in `[0, 1)`.
#[derive(Debug, Clone)]
struct PolyphaseBank<const TAPS: usize> {
    phases: Box<[PhaseEntry<TAPS>; POLYPHASE_PHASES]>,
}

impl<const TAPS: usize> PolyphaseBank<TAPS> {
    fn new(cutoff: f64) -> Self {
        let half_w = (TAPS / 2) as isize;
        let h_f64 = half_w as f64;
        let inv_i0 = 1.0 / bessel_i0(KAISER_BETA);
        let phases_f64 = POLYPHASE_PHASES as f64;

        let compute_normalized = |frac: f64| -> [f64; TAPS] {
            let mut raw = [0.0_f64; TAPS];
            let mut sum = 0.0_f64;
            for (t, slot) in raw.iter_mut().enumerate() {
                let k = (1 - half_w) + t as isize;
                let x = (k as f64) - frac;
                let w = kaiser_sinc_f64(x, h_f64, cutoff, inv_i0);
                *slot = w;
                sum += w;
            }
            if sum.abs() > 1e-12 {
                let inv = 1.0 / sum;
                for slot in &mut raw {
                    *slot *= inv;
                }
            }
            raw
        };

        let mut table = Vec::with_capacity(POLYPHASE_PHASES + 1);
        for p in 0..=POLYPHASE_PHASES {
            table.push(compute_normalized((p as f64) / phases_f64));
        }

        let mut phases = Box::new(
            [PhaseEntry {
                coeffs: [0.0_f32; TAPS],
                deltas: [0.0_f32; TAPS],
            }; POLYPHASE_PHASES],
        );
        for p in 0..POLYPHASE_PHASES {
            let c0 = &table[p];
            let c1 = &table[p + 1];
            for t in 0..TAPS {
                phases[p].coeffs[t] = c0[t] as f32;
                phases[p].deltas[t] = (c1[t] - c0[t]) as f32;
            }
        }
        Self { phases }
    }
}

/// Precomputed multi-band polyphase Kaiser-windowed sinc tables (allocated once on mixer creation).
#[derive(Debug, Clone)]
pub struct SincTable {
    band0: PolyphaseBank<16>,
    band1: PolyphaseBank<24>,
    band2: PolyphaseBank<24>,
    band3: PolyphaseBank<32>,
    fallback_proto: Box<[f32; PROTO_LEN]>,
    use_avx2: bool,
}

impl Default for SincTable {
    fn default() -> Self {
        Self::new()
    }
}

impl SincTable {
    /// Builds all normalized polyphase banks and the extreme-ratio fallback prototype table,
    /// enabling runtime-detected SIMD (`AVX2+FMA` on x86/x86_64) when available.
    #[must_use]
    pub fn new() -> Self {
        Self::new_with_simd(true)
    }

    /// Builds all normalized polyphase banks with explicit control over SIMD dispatch.
    ///
    /// Passing `use_simd = false` forces the portable 8-lane scalar path regardless of host CPU
    /// features (useful for benchmarking older CPUs and verifying SIMD-vs-scalar parity).
    #[must_use]
    pub fn new_with_simd(use_simd: bool) -> Self {
        let mut fallback_proto = Box::new([0.0_f32; PROTO_LEN]);
        let inv_i0 = 1.0 / bessel_i0(KAISER_BETA);
        let h_f64 = SINC_HALF_WIDTH as f64;
        let subdiv_f64 = PROTO_SUBDIV as f64;
        for (i, slot) in fallback_proto.iter_mut().enumerate() {
            let x = (i as f64) / subdiv_f64;
            *slot = kaiser_sinc_f64(x, h_f64, PROTOTYPE_CUTOFF, inv_i0) as f32;
        }

        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        let use_avx2 = use_simd
            && std::arch::is_x86_feature_detected!("avx2")
            && std::arch::is_x86_feature_detected!("fma");
        #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
        let use_avx2 = {
            let _ = use_simd;
            false
        };

        Self {
            band0: PolyphaseBank::<16>::new(PROTOTYPE_CUTOFF),
            band1: PolyphaseBank::<24>::new(PROTOTYPE_CUTOFF / 1.28),
            band2: PolyphaseBank::<24>::new(PROTOTYPE_CUTOFF / 1.60),
            band3: PolyphaseBank::<32>::new(PROTOTYPE_CUTOFF / 2.10),
            fallback_proto,
            use_avx2,
        }
    }

    /// Returns `true` if this resampler instance is dispatching to the AVX2+FMA SIMD path.
    #[must_use]
    pub const fn is_using_avx2(&self) -> bool {
        self.use_avx2
    }

    /// Evaluates the fallback prototype kernel at non-negative offset `x` via linear interpolation.
    #[inline]
    pub fn lookup(&self, x: f64) -> f32 {
        let pos = x * (PROTO_SUBDIV as f64);
        let idx = pos as usize;
        if idx >= PROTO_LEN - 1 {
            return 0.0;
        }
        let frac = (pos - idx as f64) as f32;
        let a = self.fallback_proto[idx];
        let b = self.fallback_proto[idx + 1];
        a + (b - a) * frac
    }

    /// Evaluates the direct unoptimized reference Kaiser-sinc kernel (used in verification tests
    /// to measure polyphase table accuracy in dB).
    #[must_use]
    pub fn reference_mono_sample(
        &self,
        samples: &[f32],
        total_frames: usize,
        pos: f64,
        ratio: f64,
        loop_region: Option<LoopRegion>,
        has_looped: bool,
    ) -> f32 {
        let base_idx = pos.floor() as isize;
        let frac = pos - (base_idx as f64);
        if (ratio - 1.0).abs() <= 1e-9 && frac.abs() <= 1e-9 {
            return map_index(base_idx, total_frames, loop_region, has_looped)
                .map_or(0.0, |idx| samples[idx]);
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
        let mut acc = 0.0_f32;
        let mut weight_sum = 0.0_f32;
        for k in (1 - half_w)..=half_w {
            let dist = ((k as f64) - frac).abs() * scale;
            if dist >= SINC_HALF_WIDTH as f64 {
                continue;
            }
            let w = self.lookup(dist);
            weight_sum += w;
            if let Some(idx) = map_index(base_idx + k, total_frames, loop_region, has_looped) {
                acc += samples[idx] * w;
            }
        }
        if weight_sum.abs() > 1e-7 {
            acc / weight_sum
        } else {
            0.0
        }
    }

    /// Resamples a contiguous block of mono samples into `dst`, advancing `cursor` and
    /// `has_looped`. Returns the number of samples produced (may be `< dst.len()` if a
    /// non-looping clip reaches its end).
    ///
    /// Dispatches once per block into the appropriate polyphase bank and SIMD/portable kernel,
    /// using straight-slice reads on interior frames that do not touch a file or loop edge.
    #[allow(clippy::too_many_arguments)]
    pub fn resample_mono_block(
        &self,
        samples: &[f32],
        total_frames: usize,
        cursor: &mut f64,
        has_looped: &mut bool,
        ratio: f64,
        loop_region: Option<LoopRegion>,
        dst: &mut [f32],
    ) -> usize {
        if dst.is_empty() || total_frames == 0 {
            return 0;
        }

        // Exact 1:1 passthrough fast path when ratio == 1.0 and cursor sits on an integer frame.
        if (ratio - 1.0).abs() <= 1e-9 && (cursor.fract()).abs() <= 1e-9 {
            return resample_mono_passthrough(
                samples,
                total_frames,
                cursor,
                has_looped,
                loop_region,
                dst,
            );
        }

        if ratio <= 1.02 {
            self.resample_mono_bank(
                &self.band0,
                samples,
                total_frames,
                cursor,
                has_looped,
                ratio,
                loop_region,
                dst,
            )
        } else if ratio <= 1.28 {
            self.resample_mono_bank(
                &self.band1,
                samples,
                total_frames,
                cursor,
                has_looped,
                ratio,
                loop_region,
                dst,
            )
        } else if ratio <= 1.60 {
            self.resample_mono_bank(
                &self.band2,
                samples,
                total_frames,
                cursor,
                has_looped,
                ratio,
                loop_region,
                dst,
            )
        } else if ratio <= 2.10 {
            self.resample_mono_bank(
                &self.band3,
                samples,
                total_frames,
                cursor,
                has_looped,
                ratio,
                loop_region,
                dst,
            )
        } else {
            self.resample_mono_fallback(
                samples,
                total_frames,
                cursor,
                has_looped,
                ratio,
                loop_region,
                dst,
            )
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn resample_mono_bank<const TAPS: usize>(
        &self,
        bank: &PolyphaseBank<TAPS>,
        samples: &[f32],
        total_frames: usize,
        cursor: &mut f64,
        has_looped: &mut bool,
        ratio: f64,
        loop_region: Option<LoopRegion>,
        dst: &mut [f32],
    ) -> usize {
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        if self.use_avx2 {
            // SAFETY: `self.use_avx2` was verified via `is_x86_feature_detected!("avx2")` and `"fma"`.
            return unsafe {
                resample_mono_bank_avx2(
                    bank,
                    samples,
                    total_frames,
                    cursor,
                    has_looped,
                    ratio,
                    loop_region,
                    dst,
                )
            };
        }
        resample_mono_bank_scalar(
            bank,
            samples,
            total_frames,
            cursor,
            has_looped,
            ratio,
            loop_region,
            dst,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn resample_mono_fallback(
        &self,
        samples: &[f32],
        total_frames: usize,
        cursor: &mut f64,
        has_looped: &mut bool,
        ratio: f64,
        loop_region: Option<LoopRegion>,
        dst: &mut [f32],
    ) -> usize {
        let mut produced = 0usize;
        let loop_bounds = effective_loop(loop_region, total_frames);
        for slot in dst.iter_mut() {
            if loop_bounds.is_none() && *cursor >= total_frames as f64 {
                break;
            }
            *slot = self.reference_mono_sample(
                samples,
                total_frames,
                *cursor,
                ratio,
                loop_region,
                *has_looped,
            );
            advance_cursor(cursor, has_looped, ratio, loop_bounds);
            produced += 1;
        }
        produced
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
            if let Some(frame_idx) = map_index(base_idx, total_frames, loop_region, has_looped) {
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

        if ratio <= 1.02 {
            self.sample_frame_bank(
                &self.band0,
                samples,
                channels,
                total_frames,
                base_idx,
                frac,
                loop_region,
                has_looped,
                out,
            );
        } else if ratio <= 1.28 {
            self.sample_frame_bank(
                &self.band1,
                samples,
                channels,
                total_frames,
                base_idx,
                frac,
                loop_region,
                has_looped,
                out,
            );
        } else if ratio <= 1.60 {
            self.sample_frame_bank(
                &self.band2,
                samples,
                channels,
                total_frames,
                base_idx,
                frac,
                loop_region,
                has_looped,
                out,
            );
        } else if ratio <= 2.10 {
            self.sample_frame_bank(
                &self.band3,
                samples,
                channels,
                total_frames,
                base_idx,
                frac,
                loop_region,
                has_looped,
                out,
            );
        } else {
            self.sample_frame_fallback(
                samples,
                channels,
                total_frames,
                base_idx,
                frac,
                ratio,
                loop_region,
                has_looped,
                out,
            );
        }
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn sample_frame_bank<const TAPS: usize>(
        &self,
        bank: &PolyphaseBank<TAPS>,
        samples: &[f32],
        channels: usize,
        total_frames: usize,
        base_idx: isize,
        frac: f64,
        loop_region: Option<LoopRegion>,
        has_looped: bool,
        out: &mut [f32; 8],
    ) {
        let half_w = (TAPS / 2) as isize;
        let left_w = half_w - 1;
        let scaled = frac * (POLYPHASE_PHASES as f64);
        let phase = (scaled as usize).min(POLYPHASE_PHASES - 1);
        let sub = (scaled - (phase as f64)) as f32;
        let entry = &bank.phases[phase];

        if channels == 1 {
            let (safe_lo, safe_hi) =
                safe_interior_bounds(total_frames, loop_region, has_looped, half_w);
            let val = if base_idx >= safe_lo && base_idx < safe_hi {
                let start = (base_idx - left_w) as usize;
                self.dot_mono(&samples[start..start + TAPS], entry, sub)
            } else {
                let mut gathered = [0.0_f32; TAPS];
                gather_mono_taps(
                    samples,
                    total_frames,
                    base_idx,
                    loop_region,
                    has_looped,
                    &mut gathered,
                );
                self.dot_mono(&gathered, entry, sub)
            };
            out[0] = val;
            return;
        }

        let (safe_lo, safe_hi) =
            safe_interior_bounds(total_frames, loop_region, has_looped, half_w);
        if channels == 2 && base_idx >= safe_lo && base_idx < safe_hi {
            let start = (base_idx - left_w) as usize;
            let slice = &samples[start * 2..(start + TAPS) * 2];
            let mut lc = 0.0_f32;
            let mut ld = 0.0_f32;
            let mut rc = 0.0_f32;
            let mut rd = 0.0_f32;
            for t in 0..TAPS {
                let xl = slice[t * 2];
                let xr = slice[t * 2 + 1];
                let c = entry.coeffs[t];
                let d = entry.deltas[t];
                lc += xl * c;
                ld += xl * d;
                rc += xr * c;
                rd += xr * d;
            }
            out[0] = lc + sub * ld;
            out[1] = rc + sub * rd;
            return;
        }

        let mut acc_c = [0.0_f32; 8];
        let mut acc_d = [0.0_f32; 8];
        for t in 0..TAPS {
            let idx = base_idx + (1 - half_w) + t as isize;
            if let Some(frame_idx) = map_index(idx, total_frames, loop_region, has_looped) {
                let off = frame_idx * channels;
                let src = &samples[off..off + channels];
                let c = entry.coeffs[t];
                let d = entry.deltas[t];
                for ch in 0..channels {
                    acc_c[ch] += src[ch] * c;
                    acc_d[ch] += src[ch] * d;
                }
            }
        }
        for ch in 0..channels {
            out[ch] = acc_c[ch] + sub * acc_d[ch];
        }
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn sample_frame_fallback(
        &self,
        samples: &[f32],
        channels: usize,
        total_frames: usize,
        base_idx: isize,
        frac: f64,
        ratio: f64,
        loop_region: Option<LoopRegion>,
        has_looped: bool,
        out: &mut [f32; 8],
    ) {
        let scale = 1.0 / ratio;
        let half_w = ((SINC_HALF_WIDTH as f64) * ratio)
            .ceil()
            .min(MAX_DOWNSAMPLE_HALF_WIDTH as f64) as isize;
        let mut acc = [0.0_f32; 8];
        let mut weight_sum = 0.0_f32;

        for k in (1 - half_w)..=half_w {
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

    #[inline]
    fn dot_mono<const TAPS: usize>(&self, src: &[f32], entry: &PhaseEntry<TAPS>, sub: f32) -> f32 {
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        if self.use_avx2 && src.len() >= TAPS {
            // SAFETY: `self.use_avx2` verified AVX2+FMA support and `src.len() >= TAPS`.
            return unsafe { dot_polyphase_avx2(src, &entry.coeffs, &entry.deltas, sub) };
        }
        dot_polyphase_scalar(src, &entry.coeffs, &entry.deltas, sub)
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

/// Computes `(safe_lo, safe_hi)` such that any `base_idx in safe_lo..safe_hi` has all `TAPS`
/// indices `[base_idx - (half_w - 1) ..= base_idx + half_w]` strictly inside a contiguous
/// unwrapped slice of `samples`.
#[inline]
fn safe_interior_bounds(
    total_frames: usize,
    loop_region: Option<LoopRegion>,
    has_looped: bool,
    half_w: isize,
) -> (isize, isize) {
    let left_w = half_w - 1;
    let hi_limit = match loop_region {
        Some(lr) => (lr.end_frame as usize).min(total_frames) as isize,
        None => total_frames as isize,
    };
    let lo_limit = match loop_region {
        Some(lr) if has_looped => lr.start_frame as isize,
        _ => 0,
    };
    (lo_limit + left_w, hi_limit - half_w)
}

#[inline]
fn effective_loop(loop_region: Option<LoopRegion>, total_frames: usize) -> Option<(f64, f64, f64)> {
    let lr = loop_region?;
    let end = (lr.end_frame as usize).min(total_frames) as f64;
    let start = lr.start_frame as f64;
    let len = end - start;
    if len > 0.0 {
        Some((start, end, len))
    } else {
        None
    }
}

#[inline]
fn advance_cursor(
    cursor: &mut f64,
    has_looped: &mut bool,
    ratio: f64,
    loop_bounds: Option<(f64, f64, f64)>,
) {
    let next_pos = *cursor + ratio;
    if let Some((start, end, len)) = loop_bounds {
        if next_pos >= end {
            *cursor = start + (next_pos - end) % len;
            *has_looped = true;
        } else {
            *cursor = next_pos;
        }
    } else {
        *cursor = next_pos;
    }
}

fn resample_mono_passthrough(
    samples: &[f32],
    total_frames: usize,
    cursor: &mut f64,
    has_looped: &mut bool,
    loop_region: Option<LoopRegion>,
    dst: &mut [f32],
) -> usize {
    let mut idx = (*cursor).round() as usize;
    let mut written = 0usize;
    let total = dst.len();

    if let Some(lr) = loop_region {
        let start = lr.start_frame as usize;
        let end = (lr.end_frame as usize).min(total_frames);
        if end > start {
            while written < total {
                if idx >= end {
                    idx = start + (idx - end) % (end - start);
                    *has_looped = true;
                }
                let avail = end - idx;
                let take = avail.min(total - written);
                dst[written..written + take].copy_from_slice(&samples[idx..idx + take]);
                written += take;
                idx += take;
                if idx >= end {
                    idx = start;
                    *has_looped = true;
                }
            }
            *cursor = idx as f64;
            return written;
        }
    }

    if idx >= total_frames {
        return 0;
    }
    let take = (total_frames - idx).min(total);
    dst[..take].copy_from_slice(&samples[idx..idx + take]);
    *cursor = (idx + take) as f64;
    take
}

#[inline]
fn gather_mono_taps<const TAPS: usize>(
    samples: &[f32],
    total_frames: usize,
    base_idx: isize,
    loop_region: Option<LoopRegion>,
    has_looped: bool,
    out: &mut [f32; TAPS],
) {
    let half_w = (TAPS / 2) as isize;
    for (t, slot) in out.iter_mut().enumerate() {
        let idx = base_idx + (1 - half_w) + t as isize;
        *slot = map_index(idx, total_frames, loop_region, has_looped).map_or(0.0, |i| samples[i]);
    }
}

/// Portable fixed-width 8-lane dot product (`acc_c + sub * acc_d`) designed for compiler
/// auto-vectorization (SSE2/NEON) when AVX2+FMA is unavailable.
#[inline]
fn dot_polyphase_scalar<const TAPS: usize>(
    src: &[f32],
    coeffs: &[f32; TAPS],
    deltas: &[f32; TAPS],
    sub: f32,
) -> f32 {
    let s = &src[..TAPS];
    let mut acc_c = [0.0_f32; 8];
    let mut acc_d = [0.0_f32; 8];
    for l in 0..8 {
        let x = s[l];
        acc_c[l] = x * coeffs[l];
        acc_d[l] = x * deltas[l];
    }
    let chunks = TAPS / 8;
    for ch in 1..chunks {
        let base = ch * 8;
        for l in 0..8 {
            let x = s[base + l];
            acc_c[l] += x * coeffs[base + l];
            acc_d[l] += x * deltas[base + l];
        }
    }
    let mut sum = [0.0_f32; 8];
    for l in 0..8 {
        sum[l] = acc_c[l] + sub * acc_d[l];
    }
    (sum[0] + sum[1]) + (sum[2] + sum[3]) + (sum[4] + sum[5]) + (sum[6] + sum[7])
}

/// Converts a non-negative `f64` frame cursor to 32.32 unsigned fixed-point, preserving all 32
/// fractional bits even for large frame offsets.
#[inline]
fn cursor_to_fp32(pos: f64) -> u64 {
    let base = pos.floor() as u64;
    let frac = pos - (base as f64);
    let frac_u32 = (frac * 4_294_967_296.0) as u64;
    (base << 32) | (frac_u32 & 0xFFFF_FFFF)
}

/// Extracts sub-phase interpolation fraction `[0.0, 1.0)` from the low 25 bits of a 32.32
/// fixed-point cursor (after the top 7 fractional bits selected the 128-entry phase index).
#[inline(always)]
fn fp32_sub_f32(fp: u64) -> f32 {
    f32::from_bits(0x3F80_0000_u32 | (((fp >> 2) as u32) & 0x007F_FFFF_u32)) - 1.0
}

/// Computes `(run_len, pos_fp, step_fp)` for a contiguous interior run whose 32.32 fixed-point
/// base indices are guaranteed to remain strictly inside `[safe_lo, safe_hi)`.
#[inline]
fn interior_run_fp32(
    pos: f64,
    ratio: f64,
    safe_lo: isize,
    safe_hi: isize,
    rem: usize,
) -> (usize, u64, u64) {
    if rem == 0 || ratio <= 0.0 || safe_lo < 0 || safe_hi <= safe_lo || safe_hi > (1_isize << 30) {
        return (0, 0, 0);
    }
    let lo_f = safe_lo as f64;
    let hi_f = safe_hi as f64;
    if pos < lo_f || pos >= hi_f {
        return (0, 0, 0);
    }
    let pos_fp = cursor_to_fp32(pos);
    let step_fp = (ratio * 4_294_967_296.0).round() as u64;
    let mut run = (((hi_f - pos) / ratio).floor() as usize)
        .saturating_add(1)
        .min(rem);
    while run > 0 {
        let last_fp = pos_fp.wrapping_add(((run - 1) as u64).wrapping_mul(step_fp));
        let last_base = (last_fp >> 32) as isize;
        if last_base >= safe_lo && last_base < safe_hi {
            break;
        }
        run -= 1;
    }
    (run, pos_fp, step_fp)
}

#[allow(clippy::too_many_arguments)]
fn resample_mono_bank_scalar<const TAPS: usize>(
    bank: &PolyphaseBank<TAPS>,
    samples: &[f32],
    total_frames: usize,
    cursor: &mut f64,
    has_looped: &mut bool,
    ratio: f64,
    loop_region: Option<LoopRegion>,
    dst: &mut [f32],
) -> usize {
    let half_w = (TAPS / 2) as isize;
    let left_w = (half_w - 1) as usize;
    let loop_bounds = effective_loop(loop_region, total_frames);
    let mut pos = *cursor;
    let mut looped = *has_looped;
    let (mut safe_lo, safe_hi) = safe_interior_bounds(total_frames, loop_region, looped, half_w);
    let phases_f64 = POLYPHASE_PHASES as f64;
    let mut produced = 0usize;
    let total_out = dst.len();

    while produced < total_out {
        if loop_bounds.is_none() && pos >= total_frames as f64 {
            break;
        }
        let (run, mut fp, step_fp) =
            interior_run_fp32(pos, ratio, safe_lo, safe_hi, total_out - produced);
        if run > 0 {
            let out_slice = &mut dst[produced..produced + run];
            for slot in out_slice.iter_mut() {
                let start = ((fp >> 32) as usize) - left_w;
                let phase = ((fp >> 25) & (POLYPHASE_PHASES as u64 - 1)) as usize;
                let sub = fp32_sub_f32(fp);
                let entry = &bank.phases[phase];
                *slot = dot_polyphase_scalar(
                    &samples[start..start + TAPS],
                    &entry.coeffs,
                    &entry.deltas,
                    sub,
                );
                fp = fp.wrapping_add(step_fp);
            }
            let was_looped = looped;
            advance_cursor(&mut pos, &mut looped, ratio * (run as f64), loop_bounds);
            if looped && !was_looped {
                safe_lo = safe_interior_bounds(total_frames, loop_region, looped, half_w).0;
            }
            produced += run;
            continue;
        }

        let base_idx = pos.floor() as isize;
        let frac = pos - (base_idx as f64);
        let scaled = frac * phases_f64;
        let phase = (scaled as usize).min(POLYPHASE_PHASES - 1);
        let sub = (scaled - (phase as f64)) as f32;
        let entry = &bank.phases[phase];

        dst[produced] = if base_idx >= safe_lo && base_idx < safe_hi {
            let start = (base_idx - (half_w - 1)) as usize;
            dot_polyphase_scalar(
                &samples[start..start + TAPS],
                &entry.coeffs,
                &entry.deltas,
                sub,
            )
        } else {
            let mut gathered = [0.0_f32; TAPS];
            gather_mono_taps(
                samples,
                total_frames,
                base_idx,
                loop_region,
                looped,
                &mut gathered,
            );
            dot_polyphase_scalar(&gathered, &entry.coeffs, &entry.deltas, sub)
        };

        let was_looped = looped;
        advance_cursor(&mut pos, &mut looped, ratio, loop_bounds);
        if looped && !was_looped {
            safe_lo = safe_interior_bounds(total_frames, loop_region, looped, half_w).0;
        }
        produced += 1;
    }

    *cursor = pos;
    *has_looped = looped;
    produced
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[inline]
#[target_feature(enable = "avx2,fma")]
unsafe fn dot_polyphase_avx2<const TAPS: usize>(
    src: &[f32],
    coeffs: &[f32; TAPS],
    deltas: &[f32; TAPS],
    sub: f32,
) -> f32 {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;

    debug_assert!(src.len() >= TAPS);
    debug_assert!(TAPS.is_multiple_of(8));

    let chunks = TAPS / 8;
    let s_ptr = src.as_ptr();
    let c_ptr = coeffs.as_ptr();
    let d_ptr = deltas.as_ptr();

    // SAFETY: `src.len() >= TAPS`, `coeffs` and `deltas` have length `TAPS` and 64-byte
    // alignment via `PhaseEntry`, and `off + 8 <= TAPS`.
    let (mut acc_c, mut acc_d) = unsafe {
        let x0 = _mm256_loadu_ps(s_ptr);
        (
            _mm256_mul_ps(x0, _mm256_load_ps(c_ptr)),
            _mm256_mul_ps(x0, _mm256_load_ps(d_ptr)),
        )
    };
    for ch in 1..chunks {
        let off = ch * 8;
        // SAFETY: `off + 8 <= TAPS <= src.len()`, and `coeffs`/`deltas` are 64-byte aligned.
        unsafe {
            let x = _mm256_loadu_ps(s_ptr.add(off));
            acc_c = _mm256_fmadd_ps(x, _mm256_load_ps(c_ptr.add(off)), acc_c);
            acc_d = _mm256_fmadd_ps(x, _mm256_load_ps(d_ptr.add(off)), acc_d);
        }
    }

    let v_sub = _mm256_set1_ps(sub);
    let combined = _mm256_fmadd_ps(acc_d, v_sub, acc_c);
    let hi = _mm256_extractf128_ps::<1>(combined);
    let lo = _mm256_castps256_ps128(combined);
    let sum128 = _mm_add_ps(lo, hi);
    let shuf = _mm_movehdup_ps(sum128);
    let sums = _mm_add_ps(sum128, shuf);
    let shuf2 = _mm_movehl_ps(shuf, sums);
    let total = _mm_add_ss(sums, shuf2);
    _mm_cvtss_f32(total)
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2,fma")]
#[allow(clippy::too_many_arguments)]
unsafe fn resample_mono_bank_avx2<const TAPS: usize>(
    bank: &PolyphaseBank<TAPS>,
    samples: &[f32],
    total_frames: usize,
    cursor: &mut f64,
    has_looped: &mut bool,
    ratio: f64,
    loop_region: Option<LoopRegion>,
    dst: &mut [f32],
) -> usize {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;

    let half_w = (TAPS / 2) as isize;
    let left_w = (half_w - 1) as usize;
    let chunks = TAPS / 8;
    let loop_bounds = effective_loop(loop_region, total_frames);
    let mut pos = *cursor;
    let mut looped = *has_looped;
    let (mut safe_lo, safe_hi) = safe_interior_bounds(total_frames, loop_region, looped, half_w);
    let phases_f64 = POLYPHASE_PHASES as f64;
    let phase_mask = (POLYPHASE_PHASES as u64) - 1;
    let mut produced = 0usize;
    let total_out = dst.len();
    let samples_ptr = samples.as_ptr();
    let phases_ptr = bank.phases.as_ptr();

    while produced < total_out {
        if loop_bounds.is_none() && pos >= total_frames as f64 {
            break;
        }
        let (run, mut fp, step_fp) =
            interior_run_fp32(pos, ratio, safe_lo, safe_hi, total_out - produced);
        if run > 0 {
            let dst_ptr = dst.as_mut_ptr();
            let mut k = 0usize;
            while k + 4 <= run {
                let fp0 = fp;
                let fp1 = fp0.wrapping_add(step_fp);
                let fp2 = fp1.wrapping_add(step_fp);
                let fp3 = fp2.wrapping_add(step_fp);
                fp = fp3.wrapping_add(step_fp);

                let start0 = ((fp0 >> 32) as usize) - left_w;
                let start1 = ((fp1 >> 32) as usize) - left_w;
                let start2 = ((fp2 >> 32) as usize) - left_w;
                let start3 = ((fp3 >> 32) as usize) - left_w;
                let ph0 = ((fp0 >> 25) & phase_mask) as usize;
                let ph1 = ((fp1 >> 25) & phase_mask) as usize;
                let ph2 = ((fp2 >> 25) & phase_mask) as usize;
                let ph3 = ((fp3 >> 25) & phase_mask) as usize;
                let sub0 = fp32_sub_f32(fp0);
                let sub1 = fp32_sub_f32(fp1);
                let sub2 = fp32_sub_f32(fp2);
                let sub3 = fp32_sub_f32(fp3);

                // SAFETY: `interior_run_fp32` verified every `base_idx` in this run satisfies
                // `safe_lo <= base_idx < safe_hi`, guaranteeing `start + TAPS <= total_frames <= samples.len()`.
                // `ph0..ph3 < POLYPHASE_PHASES` via `phase_mask`, `PhaseEntry` is 64-byte aligned,
                // and `produced + k + 4 <= produced + run <= dst.len()`.
                unsafe {
                    let e0 = &*phases_ptr.add(ph0);
                    let e1 = &*phases_ptr.add(ph1);
                    let s0 = samples_ptr.add(start0);
                    let s1 = samples_ptr.add(start1);

                    let x0 = _mm256_loadu_ps(s0);
                    let x1 = _mm256_loadu_ps(s1);
                    let mut c0 = _mm256_mul_ps(x0, _mm256_load_ps(e0.coeffs.as_ptr()));
                    let mut d0 = _mm256_mul_ps(x0, _mm256_load_ps(e0.deltas.as_ptr()));
                    let mut c1 = _mm256_mul_ps(x1, _mm256_load_ps(e1.coeffs.as_ptr()));
                    let mut d1 = _mm256_mul_ps(x1, _mm256_load_ps(e1.deltas.as_ptr()));
                    for ch in 1..chunks {
                        let off = ch * 8;
                        let x0 = _mm256_loadu_ps(s0.add(off));
                        let x1 = _mm256_loadu_ps(s1.add(off));
                        c0 = _mm256_fmadd_ps(x0, _mm256_load_ps(e0.coeffs.as_ptr().add(off)), c0);
                        d0 = _mm256_fmadd_ps(x0, _mm256_load_ps(e0.deltas.as_ptr().add(off)), d0);
                        c1 = _mm256_fmadd_ps(x1, _mm256_load_ps(e1.coeffs.as_ptr().add(off)), c1);
                        d1 = _mm256_fmadd_ps(x1, _mm256_load_ps(e1.deltas.as_ptr().add(off)), d1);
                    }
                    let v0 = _mm256_fmadd_ps(d0, _mm256_set1_ps(sub0), c0);
                    let v1 = _mm256_fmadd_ps(d1, _mm256_set1_ps(sub1), c1);

                    let e2 = &*phases_ptr.add(ph2);
                    let e3 = &*phases_ptr.add(ph3);
                    let s2 = samples_ptr.add(start2);
                    let s3 = samples_ptr.add(start3);

                    let x2 = _mm256_loadu_ps(s2);
                    let x3 = _mm256_loadu_ps(s3);
                    let mut c2 = _mm256_mul_ps(x2, _mm256_load_ps(e2.coeffs.as_ptr()));
                    let mut d2 = _mm256_mul_ps(x2, _mm256_load_ps(e2.deltas.as_ptr()));
                    let mut c3 = _mm256_mul_ps(x3, _mm256_load_ps(e3.coeffs.as_ptr()));
                    let mut d3 = _mm256_mul_ps(x3, _mm256_load_ps(e3.deltas.as_ptr()));
                    for ch in 1..chunks {
                        let off = ch * 8;
                        let x2 = _mm256_loadu_ps(s2.add(off));
                        let x3 = _mm256_loadu_ps(s3.add(off));
                        c2 = _mm256_fmadd_ps(x2, _mm256_load_ps(e2.coeffs.as_ptr().add(off)), c2);
                        d2 = _mm256_fmadd_ps(x2, _mm256_load_ps(e2.deltas.as_ptr().add(off)), d2);
                        c3 = _mm256_fmadd_ps(x3, _mm256_load_ps(e3.coeffs.as_ptr().add(off)), c3);
                        d3 = _mm256_fmadd_ps(x3, _mm256_load_ps(e3.deltas.as_ptr().add(off)), d3);
                    }
                    let v2 = _mm256_fmadd_ps(d2, _mm256_set1_ps(sub2), c2);
                    let v3 = _mm256_fmadd_ps(d3, _mm256_set1_ps(sub3), c3);

                    let s01 = _mm256_hadd_ps(v0, v1);
                    let s23 = _mm256_hadd_ps(v2, v3);
                    let s0123 = _mm256_hadd_ps(s01, s23);
                    let lo = _mm256_castps256_ps128(s0123);
                    let hi = _mm256_extractf128_ps::<1>(s0123);
                    _mm_storeu_ps(dst_ptr.add(produced + k), _mm_add_ps(lo, hi));
                }
                k += 4;
            }
            while k < run {
                let start = ((fp >> 32) as usize) - left_w;
                let ph = ((fp >> 25) & phase_mask) as usize;
                let sub = fp32_sub_f32(fp);
                let entry = &bank.phases[ph];
                // SAFETY: `start + TAPS <= total_frames <= samples.len()` and AVX2+FMA is active.
                dst[produced + k] = unsafe {
                    dot_polyphase_avx2(
                        &samples[start..start + TAPS],
                        &entry.coeffs,
                        &entry.deltas,
                        sub,
                    )
                };
                fp = fp.wrapping_add(step_fp);
                k += 1;
            }
            let was_looped = looped;
            advance_cursor(&mut pos, &mut looped, ratio * (run as f64), loop_bounds);
            if looped && !was_looped {
                safe_lo = safe_interior_bounds(total_frames, loop_region, looped, half_w).0;
            }
            produced += run;
            continue;
        }

        let base_idx = pos.floor() as isize;
        let frac = pos - (base_idx as f64);
        let scaled = frac * phases_f64;
        let phase = (scaled as usize).min(POLYPHASE_PHASES - 1);
        let sub = (scaled - (phase as f64)) as f32;
        let entry = &bank.phases[phase];

        dst[produced] = if base_idx >= safe_lo && base_idx < safe_hi {
            let start = (base_idx - (half_w - 1)) as usize;
            // SAFETY: `base_idx >= safe_lo` and `base_idx < safe_hi` guarantee
            // `start + TAPS <= total_frames <= samples.len()`, and AVX2+FMA is active.
            unsafe {
                dot_polyphase_avx2(
                    &samples[start..start + TAPS],
                    &entry.coeffs,
                    &entry.deltas,
                    sub,
                )
            }
        } else {
            let mut gathered = [0.0_f32; TAPS];
            gather_mono_taps(
                samples,
                total_frames,
                base_idx,
                loop_region,
                looped,
                &mut gathered,
            );
            // SAFETY: `gathered` has exact length `TAPS` and AVX2+FMA is active.
            unsafe { dot_polyphase_avx2(&gathered, &entry.coeffs, &entry.deltas, sub) }
        };

        let was_looped = looped;
        advance_cursor(&mut pos, &mut looped, ratio, loop_bounds);
        if looped && !was_looped {
            safe_lo = safe_interior_bounds(total_frames, loop_region, looped, half_w).0;
        }
        produced += 1;
    }

    *cursor = pos;
    *has_looped = looped;
    produced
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
