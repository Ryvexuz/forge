//! Clip fade curves, in-place clip fade-in/fade-out application, and two-clip crossfades.
//!
//! All computations are deterministic, pure in-memory math, and fail closed on invalid curves,
//! out-of-range positions, malformed interleaved layouts, length mismatches, or non-finite
//! samples.

use std::fmt;

/// Errors returned by clip fade and crossfade operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipFadesError {
    /// Normalized fade position `x` was outside `[0.0, 1.0]` or non-finite.
    OutOfRange,
    /// Curve parameter (such as `Exponential { db_range }`) was non-positive or non-finite.
    InvalidCurve,
    /// Channel count was zero or a buffer length was not divisible by `channels`.
    InvalidLayout,
    /// Crossfade length was zero.
    InvalidLength,
    /// Fade length in frames exceeded the buffer frame count.
    FadeTooLong,
    /// Crossfade input slice length did not equal `length_samples * channels`.
    LengthMismatch,
    /// An audio sample (input or mixed output) was NaN or infinite.
    NonFinite,
}

impl fmt::Display for ClipFadesError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OutOfRange => write!(f, "fade position x must be finite and within [0.0, 1.0]"),
            Self::InvalidCurve => {
                write!(
                    f,
                    "invalid fade curve parameter (db_range must be finite and > 0)"
                )
            }
            Self::InvalidLayout => {
                write!(
                    f,
                    "invalid interleaved layout (channels must be > 0 and divide buffer len)"
                )
            }
            Self::InvalidLength => write!(f, "crossfade length_samples must be > 0"),
            Self::FadeTooLong => write!(f, "fade length_samples exceeds buffer frame count"),
            Self::LengthMismatch => {
                write!(
                    f,
                    "crossfade input slice length does not match length_samples * channels"
                )
            }
            Self::NonFinite => write!(f, "audio sample is NaN or infinite"),
        }
    }
}

impl std::error::Error for ClipFadesError {}

/// Normalized fade curve shape mapping `x` in `[0.0, 1.0]` to gain in `[0.0, 1.0]`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FadeCurve {
    /// Linear ramp: `g(x) = x`.
    Linear,
    /// Quarter-sine equal-power ramp: `g(x) = sin(pi * x / 2)`.
    EqualPower,
    /// Exponential dB ramp: `g(x) = 10^(db_range * (x - 1) / 20)` with `g(0) = 0`.
    Exponential {
        /// Dynamic range in decibels; must be finite and strictly positive.
        db_range: f64,
    },
    /// Cubic smoothstep S-curve: `g(x) = 3x^2 - 2x^3`.
    SCurve,
    /// Concave fast-rise curve: `g(x) = 1 - (1 - x)^2`.
    Logarithmic,
}

/// Fade specification for one end of a clip.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fade {
    /// Curve shape used for the fade.
    pub curve: FadeCurve,
    /// Fade length in frames (samples per channel). `0` is a no-op.
    pub length_samples: u64,
}

/// Crossfade specification between an outgoing clip tail and an incoming clip head.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Crossfade {
    /// Curve shape used for the crossfade.
    pub curve: FadeCurve,
    /// Crossfade length in frames (samples per channel). Must be `>= 1`.
    pub length_samples: u64,
    /// When `true`, the outgoing clip uses the mirrored curve `g_out(x) = g_in(1 - x)`.
    /// When `false`, the outgoing clip uses the amplitude complement `g_out(x) = 1 - g_in(x)`.
    pub symmetric: bool,
}

fn validate_curve(curve: FadeCurve) -> Result<(), ClipFadesError> {
    if let FadeCurve::Exponential { db_range } = curve
        && (!db_range.is_finite() || db_range <= 0.0)
    {
        return Err(ClipFadesError::InvalidCurve);
    }
    Ok(())
}

/// Evaluates `curve` at normalized position `x` in `[0.0, 1.0]`, returning a gain in `[0.0, 1.0]`.
///
/// Guarantees `gain(0.0) == 0.0`, `gain(1.0) == 1.0`, and monotone non-decreasing output.
pub fn fade_gain(curve: FadeCurve, x: f64) -> Result<f64, ClipFadesError> {
    validate_curve(curve)?;
    if !x.is_finite() || !(0.0..=1.0).contains(&x) {
        return Err(ClipFadesError::OutOfRange);
    }
    if x == 0.0 {
        return Ok(0.0);
    }
    if x == 1.0 {
        return Ok(1.0);
    }
    let gain = match curve {
        FadeCurve::Linear => x,
        FadeCurve::EqualPower => (std::f64::consts::FRAC_PI_2 * x).sin(),
        FadeCurve::Exponential { db_range } => 10.0_f64.powf(db_range * (x - 1.0) / 20.0),
        FadeCurve::SCurve => x * x * (3.0 - 2.0 * x),
        FadeCurve::Logarithmic => {
            let one_minus_x = 1.0 - x;
            1.0 - one_minus_x * one_minus_x
        }
    };
    Ok(gain.clamp(0.0, 1.0))
}

/// Applies optional fade-in and fade-out curves in place to an interleaved audio buffer.
///
/// If both fades overlap, both gains apply multiplicatively. A fade with `length_samples == 0`
/// is a no-op after validating its curve and the buffer. On any error, `buf` is left untouched.
pub fn apply_fades(
    buf: &mut [f32],
    channels: usize,
    fade_in: Option<Fade>,
    fade_out: Option<Fade>,
) -> Result<(), ClipFadesError> {
    if channels == 0 || !buf.len().is_multiple_of(channels) {
        return Err(ClipFadesError::InvalidLayout);
    }
    let total_frames = buf.len() / channels;

    if let Some(fi) = fade_in {
        validate_curve(fi.curve)?;
        if fi.length_samples > total_frames as u64 {
            return Err(ClipFadesError::FadeTooLong);
        }
    }
    if let Some(fo) = fade_out {
        validate_curve(fo.curve)?;
        if fo.length_samples > total_frames as u64 {
            return Err(ClipFadesError::FadeTooLong);
        }
    }
    if buf.iter().any(|s| !s.is_finite()) {
        return Err(ClipFadesError::NonFinite);
    }

    let in_len = fade_in.map_or(0, |f| f.length_samples as usize);
    let out_len = fade_out.map_or(0, |f| f.length_samples as usize);
    if in_len == 0 && out_len == 0 {
        return Ok(());
    }

    let out_start = total_frames - out_len;

    if in_len <= out_start {
        // Non-overlapping fades: skip untouched middle `[in_len..out_start)` completely.
        if let Some(fi) = fade_in
            && in_len > 0
        {
            apply_single_fade(
                &mut buf[..in_len * channels],
                channels,
                fi.curve,
                in_len,
                true,
            );
        }
        if let Some(fo) = fade_out
            && out_len > 0
        {
            apply_single_fade(
                &mut buf[out_start * channels..],
                channels,
                fo.curve,
                out_len,
                false,
            );
        }
        return Ok(());
    }

    // Overlapping fades: apply fade-in then fade-out only where active, using exact double-precision
    // multiplication in the overlap zone.
    if let Some(fi) = fade_in
        && out_start > 0
    {
        apply_single_fade_partial(
            &mut buf[..out_start * channels],
            channels,
            fi.curve,
            in_len,
            0,
            out_start,
            true,
        );
    }
    for frame in out_start..in_len {
        let mut gain = 1.0_f64;
        if let Some(fi) = fade_in {
            let x = if in_len == 1 {
                0.0
            } else {
                frame as f64 / (in_len - 1) as f64
            };
            gain *= fade_gain(fi.curve, x)?;
        }
        if let Some(fo) = fade_out {
            let offset = frame - out_start;
            let x = if out_len == 1 {
                0.0
            } else {
                (out_len - 1 - offset) as f64 / (out_len - 1) as f64
            };
            gain *= fade_gain(fo.curve, x)?;
        }
        let base = frame * channels;
        for sample in &mut buf[base..base + channels] {
            *sample = (*sample as f64 * gain) as f32;
        }
    }
    if let Some(fo) = fade_out
        && in_len < total_frames
    {
        apply_single_fade_partial(
            &mut buf[in_len * channels..],
            channels,
            fo.curve,
            out_len,
            in_len - out_start,
            total_frames - out_start,
            false,
        );
    }

    Ok(())
}

#[inline]
fn scale_frame(buf: &mut [f32], frame: usize, channels: usize, gain: f64) {
    if channels == 2 {
        let b = frame * 2;
        buf[b] = (buf[b] as f64 * gain) as f32;
        buf[b + 1] = (buf[b + 1] as f64 * gain) as f32;
    } else if channels == 1 {
        buf[frame] = (buf[frame] as f64 * gain) as f32;
    } else {
        let b = frame * channels;
        for s in &mut buf[b..b + channels] {
            *s = (*s as f64 * gain) as f32;
        }
    }
}

fn apply_single_fade(
    buf: &mut [f32],
    channels: usize,
    curve: FadeCurve,
    len: usize,
    fade_in: bool,
) {
    apply_single_fade_partial(buf, channels, curve, len, 0, len, fade_in);
}

fn apply_single_fade_partial(
    buf: &mut [f32],
    channels: usize,
    curve: FadeCurve,
    len: usize,
    start_offset: usize,
    end_offset: usize,
    fade_in: bool,
) {
    let count = end_offset - start_offset;
    if count == 0 {
        return;
    }
    if len == 1 {
        scale_frame(buf, 0, channels, 0.0);
        return;
    }
    let inv_den = 1.0 / ((len - 1) as f64);
    match curve {
        FadeCurve::Linear => {
            for k in 0..count {
                let off = start_offset + k;
                let x = if fade_in {
                    (off as f64) * inv_den
                } else {
                    ((len - 1 - off) as f64) * inv_den
                };
                scale_frame(buf, k, channels, x);
            }
        }
        FadeCurve::SCurve => {
            for k in 0..count {
                let off = start_offset + k;
                let x = if fade_in {
                    (off as f64) * inv_den
                } else {
                    ((len - 1 - off) as f64) * inv_den
                };
                let g = x * x * (3.0 - 2.0 * x);
                scale_frame(buf, k, channels, g);
            }
        }
        FadeCurve::Logarithmic => {
            for k in 0..count {
                let off = start_offset + k;
                let x = if fade_in {
                    (off as f64) * inv_den
                } else {
                    ((len - 1 - off) as f64) * inv_den
                };
                let u = 1.0 - x;
                let g = 1.0 - u * u;
                scale_frame(buf, k, channels, g);
            }
        }
        FadeCurve::EqualPower => {
            // Phasor recurrence for sin(pi/2 * x), re-synced every 256 frames (err < 1e-14).
            let step = if fade_in {
                std::f64::consts::FRAC_PI_2 * inv_den
            } else {
                -std::f64::consts::FRAC_PI_2 * inv_den
            };
            let (ds, dc) = step.sin_cos();
            let mut k = 0usize;
            while k < count {
                let block_end = (k + 256).min(count);
                let off0 = start_offset + k;
                let x0 = if fade_in {
                    (off0 as f64) * inv_den
                } else {
                    ((len - 1 - off0) as f64) * inv_den
                };
                let (mut s, mut c) = (std::f64::consts::FRAC_PI_2 * x0).sin_cos();
                for j in k..block_end {
                    let off = start_offset + j;
                    let g = if (fade_in && off == 0) || (!fade_in && off == len - 1) {
                        0.0
                    } else if (fade_in && off == len - 1) || (!fade_in && off == 0) {
                        1.0
                    } else {
                        s.clamp(0.0, 1.0)
                    };
                    scale_frame(buf, j, channels, g);
                    let ns = s * dc + c * ds;
                    let nc = c * dc - s * ds;
                    s = ns;
                    c = nc;
                }
                k = block_end;
            }
        }
        FadeCurve::Exponential { db_range } => {
            // Geometric recurrence for 10^(db_range*(x-1)/20), re-synced every 256 frames.
            let ln10_over_20 = std::f64::consts::LN_10 / 20.0;
            let k_exp = db_range * ln10_over_20;
            let step_mul = if fade_in {
                (k_exp * inv_den).exp()
            } else {
                (-k_exp * inv_den).exp()
            };
            let mut k = 0usize;
            while k < count {
                let block_end = (k + 256).min(count);
                let off0 = start_offset + k;
                let x0 = if fade_in {
                    (off0 as f64) * inv_den
                } else {
                    ((len - 1 - off0) as f64) * inv_den
                };
                let mut g_cur = (k_exp * (x0 - 1.0)).exp();
                for j in k..block_end {
                    let off = start_offset + j;
                    let g = if (fade_in && off == 0) || (!fade_in && off == len - 1) {
                        0.0
                    } else if (fade_in && off == len - 1) || (!fade_in && off == 0) {
                        1.0
                    } else {
                        g_cur.clamp(0.0, 1.0)
                    };
                    scale_frame(buf, j, channels, g);
                    g_cur *= step_mul;
                }
                k = block_end;
            }
        }
    }
}

/// Crossfades an outgoing clip tail (`a_tail`) into an incoming clip head (`b_head`) over
/// `xf.length_samples` interleaved frames.
///
/// For symmetric crossfades (`xf.symmetric == true`), the outgoing gain is
/// `g_out(x) = g_in(1 - x)`. For asymmetric crossfades (`xf.symmetric == false`), the outgoing
/// gain is `g_out(x) = 1 - g_in(x)`.
pub fn crossfade(
    a_tail: &[f32],
    b_head: &[f32],
    channels: usize,
    xf: Crossfade,
) -> Result<Vec<f32>, ClipFadesError> {
    validate_curve(xf.curve)?;
    if channels == 0
        || !a_tail.len().is_multiple_of(channels)
        || !b_head.len().is_multiple_of(channels)
    {
        return Err(ClipFadesError::InvalidLayout);
    }
    if xf.length_samples == 0 {
        return Err(ClipFadesError::InvalidLength);
    }
    let length_frames =
        usize::try_from(xf.length_samples).map_err(|_| ClipFadesError::LengthMismatch)?;
    let expected_len = length_frames
        .checked_mul(channels)
        .ok_or(ClipFadesError::LengthMismatch)?;
    if a_tail.len() != expected_len || b_head.len() != expected_len {
        return Err(ClipFadesError::LengthMismatch);
    }
    if a_tail.iter().any(|s| !s.is_finite()) || b_head.iter().any(|s| !s.is_finite()) {
        return Err(ClipFadesError::NonFinite);
    }

    let mut out = Vec::with_capacity(expected_len);
    for frame in 0..length_frames {
        let x = if length_frames == 1 {
            0.5
        } else {
            frame as f64 / (length_frames - 1) as f64
        };
        let g_in = fade_gain(xf.curve, x)?;
        let g_out = if xf.symmetric {
            let x_out = if length_frames == 1 {
                0.5
            } else {
                (length_frames - 1 - frame) as f64 / (length_frames - 1) as f64
            };
            fade_gain(xf.curve, x_out)?
        } else {
            1.0 - g_in
        };

        let base = frame * channels;
        for ch in 0..channels {
            let idx = base + ch;
            let mixed = (a_tail[idx] as f64 * g_out + b_head[idx] as f64 * g_in) as f32;
            if !mixed.is_finite() {
                return Err(ClipFadesError::NonFinite);
            }
            out.push(mixed);
        }
    }

    Ok(out)
}

/// Computes the symmetric crossfade power sum `g_in(x)^2 + g_out(x)^2` where
/// `g_out(x) = g_in(1 - x)`.
///
/// For `FadeCurve::EqualPower`, this evaluates to `1.0` across `[0.0, 1.0]`.
pub fn crossfade_power_sum(curve: FadeCurve, x: f64) -> Result<f64, ClipFadesError> {
    let g_in = fade_gain(curve, x)?;
    let g_out = fade_gain(curve, 1.0 - x)?;
    Ok(g_in * g_in + g_out * g_out)
}
