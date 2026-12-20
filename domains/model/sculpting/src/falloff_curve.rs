//! Closed-form brush falloff kernels.
//!
//! A falloff maps the normalized distance `t = dist / radius` to a brush weight in `[0, 1]`.
//! Every kernel satisfies `w(0) = 1` and `w(1) = 0` exactly (except [`Falloff::Constant`],
//! which is `1` on `[0, 1)` and `0` at `1`). Inputs are clamped: `t <= 0` gives `1` and
//! `t >= 1` gives `0`. Every built-in kernel is monotone non-increasing on `[0, 1]`.
//!
//! [`Falloff::radial_integral`] returns `∫₀¹ w(t)·2t dt`, the area-weighted mean of the
//! kernel over a unit disc, in closed form for built-ins and exactly for piecewise-linear
//! [`Falloff::Custom`] curves.
//!
//! Every entry point validates its inputs and fails closed with a [`FalloffError`] instead of
//! panicking or returning NaN.

use std::fmt;

/// Smallest accepted Gaussian `sigma` (inclusive).
pub const SIGMA_MIN: f64 = 0.01;
/// Largest accepted Gaussian `sigma` (inclusive).
pub const SIGMA_MAX: f64 = 10.0;

/// Brush falloff kernel as a function of normalized distance `t` in `[0, 1]`.
#[derive(Debug, Clone, PartialEq)]
pub enum Falloff {
    /// `w = 1` on `[0, 1)`, `0` at `t >= 1`.
    Constant,
    /// `w = 1 - t`.
    Linear,
    /// Smoothstep complement: `w = 1 - (3t² - 2t³)`.
    Smooth,
    /// Smootherstep complement: `w = 1 - (6t⁵ - 15t⁴ + 10t³)`.
    Smoother,
    /// Hemisphere profile: `w = sqrt(1 - t²)`.
    Sphere,
    /// `w = 1 - sqrt(t)`.
    Root,
    /// `w = (1 - t)²`.
    Sharp,
    /// `w = (1 - t²)²`.
    InverseSquare,
    /// Gaussian `exp(-t² / (2σ²))`, shifted and rescaled so `w(0) = 1` and `w(1) = 0`.
    /// `sigma` must lie in [`SIGMA_MIN`]`..=`[`SIGMA_MAX`].
    Gaussian {
        /// Standard deviation in normalized-distance units.
        sigma: f64,
    },
    /// Piecewise-linear curve through `(x, y)` knots. Knots must start at `(0, 1)`, end at
    /// `(1, 0)`, have strictly increasing `x`, and have every `y` in `[0, 1]`.
    Custom(Vec<(f64, f64)>),
}

/// Validation failure for a falloff evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FalloffError {
    /// An input (`t`, distance, radius, sigma, or a knot coordinate) is NaN or infinite.
    NonFinite,
    /// Gaussian `sigma` lies outside [`SIGMA_MIN`]`..=`[`SIGMA_MAX`].
    SigmaOutOfRange,
    /// A custom curve has fewer than two knots.
    TooFewPoints,
    /// Custom knot `x` coordinates are not strictly increasing.
    UnsortedKnots,
    /// A custom knot `y` lies outside `[0, 1]`, or the brush radius is not positive.
    ValueOutOfRange,
    /// A custom curve does not start at `(0, 1)` and end at `(1, 0)`.
    EndpointMismatch,
}

impl fmt::Display for FalloffError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            Self::NonFinite => "falloff input is not finite",
            Self::SigmaOutOfRange => "gaussian sigma is out of range",
            Self::TooFewPoints => "custom falloff needs at least two knots",
            Self::UnsortedKnots => "custom falloff knots must have strictly increasing x",
            Self::ValueOutOfRange => "falloff value is out of range",
            Self::EndpointMismatch => "custom falloff must start at (0, 1) and end at (1, 0)",
        };
        f.write_str(msg)
    }
}

impl std::error::Error for FalloffError {}

/// Precomputed Gaussian normalization: `a = 1/(2σ²)`, `e1 = exp(-a)`, `denom = 1 - e1`.
struct GaussNorm {
    a: f64,
    e1: f64,
    denom: f64,
}

impl GaussNorm {
    fn new(sigma: f64) -> Self {
        let a = 1.0 / (2.0 * sigma * sigma);
        Self {
            a,
            e1: (-a).exp(),
            denom: -(-a).exp_m1(),
        }
    }
}

fn check_finite(t: f64) -> Result<(), FalloffError> {
    if t.is_finite() {
        Ok(())
    } else {
        Err(FalloffError::NonFinite)
    }
}

/// Index `i` of the segment `[x_i, x_{i+1}]` containing `t` in `(0, 1)`; knots are validated.
fn segment_index(knots: &[(f64, f64)], t: f64) -> usize {
    // Number of knots with x <= t; at least 1 since x_0 = 0 <= t.
    let count = knots.partition_point(|&(x, _)| x <= t);
    count.saturating_sub(1).min(knots.len() - 2)
}

impl Falloff {
    /// Checks the kernel parameters.
    ///
    /// # Errors
    /// Returns [`FalloffError::NonFinite`] or [`FalloffError::SigmaOutOfRange`] for a bad
    /// Gaussian `sigma`, and the knot errors for an invalid [`Falloff::Custom`] curve, checked
    /// in the order `TooFewPoints`, `NonFinite`, `EndpointMismatch`, `UnsortedKnots`,
    /// `ValueOutOfRange`.
    pub fn validate(&self) -> Result<(), FalloffError> {
        match self {
            Self::Gaussian { sigma } => {
                check_finite(*sigma)?;
                if (SIGMA_MIN..=SIGMA_MAX).contains(sigma) {
                    Ok(())
                } else {
                    Err(FalloffError::SigmaOutOfRange)
                }
            }
            Self::Custom(knots) => validate_knots(knots),
            _ => Ok(()),
        }
    }

    /// Weight at normalized distance `t`; `t <= 0` gives `1` and `t >= 1` gives `0`.
    ///
    /// # Errors
    /// [`FalloffError::NonFinite`] for NaN or infinite `t`, or any [`Falloff::validate`] error.
    pub fn weight(&self, t: f64) -> Result<f64, FalloffError> {
        self.validate()?;
        check_finite(t)?;
        Ok(self.weight_unchecked(t))
    }

    /// Weight at `dist` from the brush center for a brush of `radius`.
    ///
    /// # Errors
    /// [`FalloffError::NonFinite`] for a non-finite `dist` or `radius`,
    /// [`FalloffError::ValueOutOfRange`] for `radius <= 0`, or any [`Falloff::validate`] error.
    pub fn weight_at(&self, dist: f64, radius: f64) -> Result<f64, FalloffError> {
        self.validate()?;
        check_finite(dist)?;
        check_finite(radius)?;
        if radius <= 0.0 {
            return Err(FalloffError::ValueOutOfRange);
        }
        // Finite inputs may still overflow the quotient (huge dist, tiny radius); the sign
        // alone then decides which clamped side applies, so `weight_unchecked` handles it.
        Ok(self.weight_unchecked(dist / radius))
    }

    /// Derivative `dw/dt` at normalized distance `t`.
    ///
    /// Outside `[0, 1]` the weight is clamped and the derivative is `0`. On `[0, 1]` the
    /// closed-form derivative is returned; the jump of [`Falloff::Constant`] at `t = 1` is
    /// ignored (`0`), and the singular endpoints of [`Falloff::Sphere`] at `t = 1` and
    /// [`Falloff::Root`] at `t = 0` return `f64::NEG_INFINITY`. For [`Falloff::Custom`] the
    /// slope of the segment starting at `t` is returned (the last segment at `t = 1`).
    ///
    /// # Errors
    /// [`FalloffError::NonFinite`] for NaN or infinite `t`, or any [`Falloff::validate`] error.
    pub fn derivative(&self, t: f64) -> Result<f64, FalloffError> {
        self.validate()?;
        check_finite(t)?;
        if !(0.0..=1.0).contains(&t) {
            return Ok(0.0);
        }
        let d = match self {
            Self::Constant => 0.0,
            Self::Linear => -1.0,
            Self::Smooth => -6.0 * t * (1.0 - t),
            Self::Smoother => {
                let u = t * (1.0 - t);
                -30.0 * u * u
            }
            Self::Sphere => {
                if t >= 1.0 {
                    f64::NEG_INFINITY
                } else {
                    -t / ((1.0 - t) * (1.0 + t)).sqrt()
                }
            }
            Self::Root => {
                if t <= 0.0 {
                    f64::NEG_INFINITY
                } else {
                    -0.5 / t.sqrt()
                }
            }
            Self::Sharp => -2.0 * (1.0 - t),
            Self::InverseSquare => -4.0 * t * (1.0 - t) * (1.0 + t),
            Self::Gaussian { sigma } => {
                let g = GaussNorm::new(*sigma);
                -2.0 * g.a * t * (-g.a * t * t).exp() / g.denom
            }
            Self::Custom(knots) => {
                let i = segment_index(knots, t);
                let (x0, y0) = knots[i];
                let (x1, y1) = knots[i + 1];
                (y1 - y0) / (x1 - x0)
            }
        };
        Ok(d)
    }

    /// Radial integral `∫₀¹ w(t)·2t dt` (the mean weight over a unit disc).
    ///
    /// Closed form for built-ins; exact per-segment integration of the piecewise-linear curve
    /// for [`Falloff::Custom`].
    ///
    /// # Errors
    /// Any [`Falloff::validate`] error.
    pub fn radial_integral(&self) -> Result<f64, FalloffError> {
        self.validate()?;
        let v = match self {
            Self::Constant => 1.0,
            Self::Linear => 1.0 / 3.0,
            Self::Smooth => 0.3,
            Self::Smoother => 2.0 / 7.0,
            Self::Sphere => 2.0 / 3.0,
            Self::Root => 0.2,
            Self::Sharp => 1.0 / 6.0,
            Self::InverseSquare => 1.0 / 3.0,
            Self::Gaussian { sigma } => {
                // ∫₀¹ exp(-a t²)·2t dt = (1 - e1)/a, then apply the shift and scale.
                let g = GaussNorm::new(*sigma);
                (g.denom / g.a - g.e1) / g.denom
            }
            Self::Custom(knots) => knots
                .windows(2)
                .map(|w| {
                    let (a, ya) = w[0];
                    let (b, yb) = w[1];
                    // Exact ∫ₐᵇ lerp(ya, yb)·2t dt.
                    (b - a) / 3.0 * (ya * (2.0 * a + b) + yb * (a + 2.0 * b))
                })
                .sum(),
        };
        Ok(v)
    }

    /// Weight for a finite (or overflowed-to-infinite) `t` on an already validated kernel.
    fn weight_unchecked(&self, t: f64) -> f64 {
        if t <= 0.0 {
            return 1.0;
        }
        if t >= 1.0 {
            return 0.0;
        }
        let w = match self {
            Self::Constant => 1.0,
            Self::Linear => 1.0 - t,
            Self::Smooth => 1.0 - t * t * (3.0 - 2.0 * t),
            Self::Smoother => 1.0 - t * t * t * (t * (6.0 * t - 15.0) + 10.0),
            Self::Sphere => ((1.0 - t) * (1.0 + t)).sqrt(),
            Self::Root => 1.0 - t.sqrt(),
            Self::Sharp => {
                let u = 1.0 - t;
                u * u
            }
            Self::InverseSquare => {
                let u = (1.0 - t) * (1.0 + t);
                u * u
            }
            Self::Gaussian { sigma } => {
                let g = GaussNorm::new(*sigma);
                ((-g.a * t * t).exp() - g.e1) / g.denom
            }
            Self::Custom(knots) => {
                let i = segment_index(knots, t);
                let (x0, y0) = knots[i];
                let (x1, y1) = knots[i + 1];
                y0 + (y1 - y0) * ((t - x0) / (x1 - x0))
            }
        };
        w.clamp(0.0, 1.0)
    }
}

fn validate_knots(knots: &[(f64, f64)]) -> Result<(), FalloffError> {
    if knots.len() < 2 {
        return Err(FalloffError::TooFewPoints);
    }
    if knots.iter().any(|&(x, y)| !x.is_finite() || !y.is_finite()) {
        return Err(FalloffError::NonFinite);
    }
    let first = knots[0];
    let last = knots[knots.len() - 1];
    if first != (0.0, 1.0) || last != (1.0, 0.0) {
        return Err(FalloffError::EndpointMismatch);
    }
    if knots.windows(2).any(|w| w[1].0 <= w[0].0) {
        return Err(FalloffError::UnsortedKnots);
    }
    if knots.iter().any(|&(_, y)| !(0.0..=1.0).contains(&y)) {
        return Err(FalloffError::ValueOutOfRange);
    }
    Ok(())
}
