//! Speed-ramp retiming curves with closed-form segment integrals and monotone bisection inverse.

use std::fmt;

/// Maximum permitted absolute playback speed magnitude.
pub const MAX_SPEED: f64 = 100.0;

/// Fixed iteration ceiling for monotone bisection within a single segment.
const BISECTION_MAX_ITERS: usize = 64;

/// Interpolation mode governing speed between a keyframe and the following keyframe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyInterp {
    /// Constant speed equal to the left keyframe's speed until the next keyframe.
    Hold,
    /// Speed interpolates linearly between adjacent keyframes.
    Linear,
    /// Speed eases between adjacent keyframes with cubic smoothstep (`3u^2 - 2u^3`).
    Smooth,
}

/// A speed control point defined in output-frame coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpeedKey {
    /// Position of the keyframe in output frames (must be finite and strictly increasing).
    pub out_frame: f64,
    /// Playback speed at this keyframe (`|speed| <= MAX_SPEED`, `0.0` freezes, `< 0.0` reverses).
    pub speed: f64,
    /// Speed interpolation mode used from this keyframe to the next.
    pub interp: KeyInterp,
}

impl SpeedKey {
    /// Constructs a new [`SpeedKey`].
    #[must_use]
    pub const fn new(out_frame: f64, speed: f64, interp: KeyInterp) -> Self {
        Self {
            out_frame,
            speed,
            interp,
        }
    }
}

/// Frame sampling policy used by [`RetimeCurve::frame_for`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameBlendMode {
    /// Select the single nearest integer source frame.
    Nearest,
    /// Linearly blend adjacent integer source frames when the mapped time is fractional.
    Blend,
}

/// Resolved source frame sampling instruction for an output frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FrameBlend {
    /// Sample a single source frame index.
    Nearest(i64),
    /// Linearly blend between frames `a` and `b` using weight `t` in `(0.0, 1.0)`.
    Blend { a: i64, b: i64, t: f32 },
}

/// Errors produced when validating, querying, or inverting a [`RetimeCurve`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetimeError {
    /// No keyframes were provided.
    EmptyKeys,
    /// A keyframe value, `source_start`, query input, or intermediate sum is NaN or infinite.
    NonFinite,
    /// Keyframe `out_frame` values are not strictly ascending (unsorted or duplicate).
    UnsortedOrDuplicateKeys,
    /// A keyframe speed exceeds [`MAX_SPEED`] in absolute value.
    SpeedOutOfRange,
    /// Inverse mapping or duration query requires every keyframe speed to be strictly positive.
    NonMonotonic,
    /// Source duration passed to [`RetimeCurve::output_duration_for`] is negative or non-finite.
    InvalidSourceLength,
}

impl fmt::Display for RetimeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyKeys => write!(f, "retime curve requires at least one keyframe"),
            Self::NonFinite => write!(f, "retime curve encountered a non-finite value"),
            Self::UnsortedOrDuplicateKeys => {
                write!(
                    f,
                    "retime keyframes must have strictly increasing out_frame values"
                )
            }
            Self::SpeedOutOfRange => {
                write!(f, "retime keyframe speed magnitude exceeds {MAX_SPEED}")
            }
            Self::NonMonotonic => {
                write!(
                    f,
                    "retime curve is not strictly monotonic increasing (speed <= 0)"
                )
            }
            Self::InvalidSourceLength => {
                write!(f, "source length must be finite and non-negative")
            }
        }
    }
}

impl std::error::Error for RetimeError {}

/// Piecewise speed-ramp retiming curve mapping output frame time to source frame time.
///
/// The mapping is defined by:
/// `source_frame(out) = source_start + integral from keys[0].out_frame to out of speed(t) dt`.
///
/// Outside the keyframe range, playback continues at the nearest endpoint keyframe's speed.
/// A precomputed prefix-integral table allows `O(log n)` forward and inverse lookups.
#[derive(Debug, Clone, PartialEq)]
pub struct RetimeCurve {
    keys: Vec<SpeedKey>,
    source_start: f64,
    /// Cumulative integral of `speed(t)` from `keys[0].out_frame` to `keys[i].out_frame`.
    prefix: Vec<f64>,
}

impl RetimeCurve {
    /// Validates keyframes and builds a retiming curve anchored at `(keys[0].out_frame, source_start)`.
    ///
    /// Validation fails closed on empty keys, non-finite inputs or segment sums,
    /// unsorted/duplicate `out_frame` values, or `|speed| > MAX_SPEED`.
    pub fn new(keys: Vec<SpeedKey>, source_start: f64) -> Result<Self, RetimeError> {
        if keys.is_empty() {
            return Err(RetimeError::EmptyKeys);
        }
        if !source_start.is_finite() {
            return Err(RetimeError::NonFinite);
        }
        let source_start = normalize_zero(source_start);

        let mut normalized = Vec::with_capacity(keys.len());
        let mut prev_out: Option<f64> = None;

        for key in keys {
            if !key.out_frame.is_finite() || !key.speed.is_finite() {
                return Err(RetimeError::NonFinite);
            }
            if key.speed.abs() > MAX_SPEED {
                return Err(RetimeError::SpeedOutOfRange);
            }
            let out_frame = normalize_zero(key.out_frame);
            let speed = normalize_zero(key.speed);
            if let Some(prev) = prev_out
                && out_frame <= prev
            {
                return Err(RetimeError::UnsortedOrDuplicateKeys);
            }
            prev_out = Some(out_frame);
            normalized.push(SpeedKey {
                out_frame,
                speed,
                interp: key.interp,
            });
        }

        // Fixed left-to-right summation order for cross-platform determinism.
        let mut prefix = Vec::with_capacity(normalized.len());
        prefix.push(0.0);
        for i in 0..(normalized.len() - 1) {
            let k0 = normalized[i];
            let k1 = normalized[i + 1];
            let dt = k1.out_frame - k0.out_frame;
            if !dt.is_finite() {
                return Err(RetimeError::NonFinite);
            }
            let seg = segment_integral(k0.speed, k1.speed, k0.interp, dt, 1.0);
            if !seg.is_finite() {
                return Err(RetimeError::NonFinite);
            }
            let acc = normalize_zero(prefix[i] + seg);
            if !acc.is_finite() {
                return Err(RetimeError::NonFinite);
            }
            prefix.push(acc);
        }

        Ok(Self {
            keys: normalized,
            source_start,
            prefix,
        })
    }

    /// Creates a constant-speed curve anchored at `(0.0, 0.0)`.
    pub fn constant(speed: f64) -> Result<Self, RetimeError> {
        Self::new(vec![SpeedKey::new(0.0, speed, KeyInterp::Hold)], 0.0)
    }

    /// Creates a reverse-playback curve (`speed = -1.0`) starting at `source_start`.
    pub fn reverse(source_start: f64) -> Result<Self, RetimeError> {
        Self::new(
            vec![SpeedKey::new(0.0, -1.0, KeyInterp::Hold)],
            source_start,
        )
    }

    /// Returns the validated keyframes in strictly ascending `out_frame` order.
    #[must_use]
    pub fn keys(&self) -> &[SpeedKey] {
        &self.keys
    }

    /// Returns the source frame anchored at `keys[0].out_frame`.
    #[must_use]
    pub fn source_start(&self) -> f64 {
        self.source_start
    }

    /// Returns `true` when every keyframe speed is strictly positive (`> 0.0`).
    #[must_use]
    pub fn is_strictly_increasing(&self) -> bool {
        self.keys.iter().all(|k| k.speed > 0.0)
    }

    /// Evaluates the instantaneous playback speed at `out_frame`.
    ///
    /// Returns `f64::NAN` if `out_frame` is non-finite.
    #[must_use]
    pub fn speed_at(&self, out_frame: f64) -> f64 {
        if !out_frame.is_finite() {
            return f64::NAN;
        }
        let first = self.keys[0];
        if out_frame <= first.out_frame {
            return first.speed;
        }
        let last = self.keys[self.keys.len() - 1];
        if out_frame >= last.out_frame {
            return last.speed;
        }
        let idx = self.keys.partition_point(|k| k.out_frame <= out_frame) - 1;
        let k0 = self.keys[idx];
        let k1 = self.keys[idx + 1];
        let dt = k1.out_frame - k0.out_frame;
        let u = (out_frame - k0.out_frame) / dt;
        normalize_zero(segment_speed(k0.speed, k1.speed, k0.interp, u))
    }

    /// Evaluates the continuous source frame coordinate for the given `out_frame`.
    ///
    /// Returns `f64::NAN` if `out_frame` is non-finite.
    #[must_use]
    pub fn source_frame(&self, out_frame: f64) -> f64 {
        if !out_frame.is_finite() {
            return f64::NAN;
        }
        let first = self.keys[0];
        if out_frame <= first.out_frame {
            return normalize_zero(self.source_start + first.speed * (out_frame - first.out_frame));
        }
        let last_idx = self.keys.len() - 1;
        let last = self.keys[last_idx];
        if out_frame >= last.out_frame {
            return normalize_zero(
                self.source_start
                    + self.prefix[last_idx]
                    + last.speed * (out_frame - last.out_frame),
            );
        }
        let idx = self.keys.partition_point(|k| k.out_frame <= out_frame) - 1;
        let k0 = self.keys[idx];
        let k1 = self.keys[idx + 1];
        let dt = k1.out_frame - k0.out_frame;
        let elapsed = out_frame - k0.out_frame;
        let u = elapsed / dt;
        let partial = segment_integral(k0.speed, k1.speed, k0.interp, elapsed, u);
        normalize_zero(self.source_start + self.prefix[idx] + partial)
    }

    /// Resolves integer frame index or adjacent-frame linear blend weights at `out_frame`.
    ///
    /// In [`FrameBlendMode::Blend`], exact integer frames (or fractional weights that round
    /// to `0.0` or `1.0` in `f32`) collapse to [`FrameBlend::Nearest`].
    /// Non-finite mapped coordinates safely yield `FrameBlend::Nearest(0)`.
    #[must_use]
    pub fn frame_for(&self, out_frame: f64, mode: FrameBlendMode) -> FrameBlend {
        let src = self.source_frame(out_frame);
        if !src.is_finite() {
            return FrameBlend::Nearest(0);
        }
        match mode {
            FrameBlendMode::Nearest => FrameBlend::Nearest(src.round() as i64),
            FrameBlendMode::Blend => {
                let floor = src.floor();
                let frac = src - floor;
                let a = floor as i64;
                if frac <= 0.0 || a == i64::MAX {
                    return FrameBlend::Nearest(a);
                }
                let t = frac as f32;
                if t <= 0.0 {
                    FrameBlend::Nearest(a)
                } else if t >= 1.0 {
                    FrameBlend::Nearest(a.saturating_add(1))
                } else {
                    FrameBlend::Blend {
                        a,
                        b: a.saturating_add(1),
                        t,
                    }
                }
            }
        }
    }

    /// Inverts the curve to compute the output frame corresponding to `source_frame`.
    ///
    /// Requires every keyframe speed to be strictly positive; otherwise returns
    /// [`RetimeError::NonMonotonic`].
    pub fn out_frame(&self, source_frame: f64) -> Result<f64, RetimeError> {
        if !source_frame.is_finite() {
            return Err(RetimeError::NonFinite);
        }
        if !self.is_strictly_increasing() {
            return Err(RetimeError::NonMonotonic);
        }
        let target = source_frame - self.source_start;
        if !target.is_finite() {
            return Err(RetimeError::NonFinite);
        }
        self.out_frame_for_offset(target)
    }

    /// Computes the output frame duration required to consume `source_len` source frames.
    ///
    /// Requires `source_len >= 0.0` (finite) and every keyframe speed strictly positive.
    pub fn output_duration_for(&self, source_len: f64) -> Result<f64, RetimeError> {
        if !source_len.is_finite() || source_len < 0.0 {
            return Err(RetimeError::InvalidSourceLength);
        }
        if !self.is_strictly_increasing() {
            return Err(RetimeError::NonMonotonic);
        }
        if source_len == 0.0 {
            return Ok(0.0);
        }
        let end_out = self.out_frame_for_offset(source_len)?;
        let duration = end_out - self.keys[0].out_frame;
        if !duration.is_finite() {
            return Err(RetimeError::NonFinite);
        }
        Ok(normalize_zero(duration))
    }

    fn out_frame_for_offset(&self, target: f64) -> Result<f64, RetimeError> {
        let first = self.keys[0];
        if target <= 0.0 {
            let out = first.out_frame + target / first.speed;
            return finite_or_err(out);
        }

        let last_idx = self.keys.len() - 1;
        let last = self.keys[last_idx];
        let total = self.prefix[last_idx];
        if target >= total {
            let out = last.out_frame + (target - total) / last.speed;
            return finite_or_err(out);
        }

        let idx = self.prefix.partition_point(|&p| p <= target) - 1;
        let k0 = self.keys[idx];
        let k1 = self.keys[idx + 1];
        let dt = k1.out_frame - k0.out_frame;
        let local_target = target - self.prefix[idx];

        if local_target <= 0.0 {
            return Ok(normalize_zero(k0.out_frame));
        }
        if k0.interp == KeyInterp::Hold || k0.speed == k1.speed {
            let out = k0.out_frame + local_target / k0.speed;
            return finite_or_err(out);
        }

        let mut lo = 0.0_f64;
        let mut hi = 1.0_f64;
        for _ in 0..BISECTION_MAX_ITERS {
            let mid = 0.5 * (lo + hi);
            if mid == lo || mid == hi {
                break;
            }
            let out_mid = k0.out_frame + mid * dt;
            let elapsed = out_mid - k0.out_frame;
            let u = elapsed / dt;
            let val = segment_integral(k0.speed, k1.speed, k0.interp, elapsed, u);
            if val < local_target {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        let u = 0.5 * (lo + hi);
        finite_or_err(k0.out_frame + u * dt)
    }
}

#[inline]
fn normalize_zero(v: f64) -> f64 {
    if v == 0.0 { 0.0 } else { v }
}

#[inline]
fn finite_or_err(v: f64) -> Result<f64, RetimeError> {
    if v.is_finite() {
        Ok(normalize_zero(v))
    } else {
        Err(RetimeError::NonFinite)
    }
}

#[inline]
fn segment_speed(v0: f64, v1: f64, interp: KeyInterp, u: f64) -> f64 {
    match interp {
        KeyInterp::Hold => v0,
        KeyInterp::Linear => v0 + (v1 - v0) * u,
        KeyInterp::Smooth => {
            let s = u * u * (3.0 - 2.0 * u);
            v0 + (v1 - v0) * s
        }
    }
}

#[inline]
fn segment_integral(v0: f64, v1: f64, interp: KeyInterp, elapsed: f64, u: f64) -> f64 {
    match interp {
        KeyInterp::Hold => v0 * elapsed,
        KeyInterp::Linear => {
            let dv = v1 - v0;
            elapsed * (v0 + 0.5 * dv * u)
        }
        KeyInterp::Smooth => {
            let dv = v1 - v0;
            let u2 = u * u;
            elapsed * (v0 + dv * u2 * (1.0 - 0.5 * u))
        }
    }
}
