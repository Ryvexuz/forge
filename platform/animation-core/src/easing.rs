//! Easing function library and CSS cubic-bezier timing function with a
//! safeguarded Newton-bisection inverse.
//!
//! All evaluation entry points are pure, deterministic, and fail closed on
//! invalid inputs (`NaN`, non-finite values, or out-of-range parameters).

use std::f64::consts::{FRAC_PI_2, PI};
use std::fmt;

/// Default Penner overshoot constant for [`Ease::BackIn`] and [`Ease::BackOut`].
pub const DEFAULT_BACK_S: f64 = 1.70158;

/// Default oscillation period for [`Ease::ElasticOut`].
pub const DEFAULT_ELASTIC_PERIOD: f64 = 0.3;

/// Residual tolerance `|x(u) - t|` guaranteed by [`CubicBezier::eval`] and
/// [`CubicBezier::solve_u`].
pub const SOLVER_TOLERANCE: f64 = 1e-12;

/// Maximum number of iterations performed by the cubic-bezier inverse solver.
pub const MAX_SOLVER_ITERATIONS: usize = 64;

/// Tighter internal tolerance so converged residuals stay strictly below
/// [`SOLVER_TOLERANCE`].
const INTERNAL_SOLVER_TOLERANCE: f64 = 1e-14;

/// Errors returned by easing validation and evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EaseError {
    /// An input time or curve parameter was `NaN` or infinite.
    NonFinite,
    /// A cubic-bezier `x` control point (`x1` or `x2`) was outside `[0, 1]`.
    XOutOfRange,
    /// A stepped easing function was configured with `n == 0`.
    ZeroSteps,
    /// A parameter failed its domain constraint (e.g. non-positive `s` or
    /// `period`, or `StepPosition::None` with `n < 2`).
    BadParameter,
}

impl fmt::Display for EaseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonFinite => write!(f, "non-finite easing input or parameter"),
            Self::XOutOfRange => write!(f, "cubic-bezier x control point must be in [0, 1]"),
            Self::ZeroSteps => write!(f, "steps easing requires n >= 1"),
            Self::BadParameter => write!(f, "invalid easing parameter"),
        }
    }
}

impl std::error::Error for EaseError {}

/// Step jump mode matching CSS Easing Functions Level 1 (`jump-start`,
/// `jump-end`, `jump-none`, `jump-both`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StepPosition {
    /// `jump-start`: first jump occurs at `t = 0`, output in `{1/n, ..., n/n}`.
    Start,
    /// `jump-end`: final jump occurs at `t = 1`, output in `{0/n, ..., n/n}`.
    End,
    /// `jump-none`: no jump at `t = 0` or `t = 1`, output in `{0/(n-1), ..., 1}` (requires `n >= 2`).
    None,
    /// `jump-both`: jumps occur at both `t = 0` and `t = 1`, output in `{1/(n+1), ..., 1}`.
    Both,
}

/// Standard animation easing functions.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Ease {
    Linear,
    QuadIn,
    QuadOut,
    QuadInOut,
    CubicIn,
    CubicOut,
    CubicInOut,
    SineIn,
    SineOut,
    SineInOut,
    ExpoIn,
    ExpoOut,
    CircIn,
    CircOut,
    BackIn { s: f64 },
    BackOut { s: f64 },
    ElasticOut { period: f64 },
    BounceOut,
    Steps { n: u32, jump: StepPosition },
}

impl Ease {
    /// Validates the easing variant's parameters without evaluating it.
    pub fn validate(&self) -> Result<(), EaseError> {
        match *self {
            Self::BackIn { s } | Self::BackOut { s } => {
                if !s.is_finite() {
                    return Err(EaseError::NonFinite);
                }
                if s <= 0.0 {
                    return Err(EaseError::BadParameter);
                }
            }
            Self::ElasticOut { period } => {
                if !period.is_finite() {
                    return Err(EaseError::NonFinite);
                }
                if period <= 0.0 || !(2.0 * PI / period).is_finite() {
                    return Err(EaseError::BadParameter);
                }
            }
            Self::Steps { n, jump } => {
                if n == 0 {
                    return Err(EaseError::ZeroSteps);
                }
                if jump == StepPosition::None && n < 2 {
                    return Err(EaseError::BadParameter);
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Evaluates the easing function at normalized progress `t`.
    ///
    /// Finite `t` is clamped to `[0, 1]`. Non-finite `t` (`NaN` or `±Inf`)
    /// returns [`EaseError::NonFinite`]. Every non-step variant returns `0.0`
    /// at `t <= 0.0` and `1.0` at `t >= 1.0` exactly.
    pub fn eval(&self, t: f64) -> Result<f64, EaseError> {
        self.validate()?;
        if !t.is_finite() {
            return Err(EaseError::NonFinite);
        }
        let t = t.clamp(0.0, 1.0);

        if let Self::Steps { n, jump } = *self {
            return Ok(eval_steps(t, n, jump));
        }

        if t == 0.0 {
            return Ok(0.0);
        }
        if t == 1.0 {
            return Ok(1.0);
        }

        let value = match *self {
            Self::Linear => t,
            Self::QuadIn => t * t,
            Self::QuadOut => {
                let inv = 1.0 - t;
                1.0 - inv * inv
            }
            Self::QuadInOut => {
                if t < 0.5 {
                    2.0 * t * t
                } else {
                    let inv = 1.0 - t;
                    1.0 - 2.0 * inv * inv
                }
            }
            Self::CubicIn => t * t * t,
            Self::CubicOut => {
                let inv = 1.0 - t;
                1.0 - inv * inv * inv
            }
            Self::CubicInOut => {
                if t < 0.5 {
                    4.0 * t * t * t
                } else {
                    let inv = 1.0 - t;
                    1.0 - 4.0 * inv * inv * inv
                }
            }
            Self::SineIn => 1.0 - (FRAC_PI_2 * t).cos(),
            Self::SineOut => (FRAC_PI_2 * t).sin(),
            Self::SineInOut => 0.5 * (1.0 - (PI * t).cos()),
            Self::ExpoIn => 2.0_f64.powf(10.0 * (t - 1.0)),
            Self::ExpoOut => 1.0 - 2.0_f64.powf(-10.0 * t),
            Self::CircIn => 1.0 - (1.0 - t * t).max(0.0).sqrt(),
            Self::CircOut => (t * (2.0 - t)).max(0.0).sqrt(),
            Self::BackIn { s } => t * t * ((s + 1.0) * t - s),
            Self::BackOut { s } => {
                let u = t - 1.0;
                1.0 + u * u * ((s + 1.0) * u + s)
            }
            Self::ElasticOut { period } => {
                let omega = 2.0 * PI / period;
                let phase = (t - 0.25 * period) * omega;
                2.0_f64.powf(-10.0 * t) * phase.sin() + 1.0
            }
            Self::BounceOut => eval_bounce_out(t),
            Self::Steps { .. } => unreachable!("handled above"),
        };

        if !value.is_finite() {
            return Err(EaseError::NonFinite);
        }
        Ok(value)
    }
}

/// Standard Penner `easeOutBounce` piecewise quadratic curve.
fn eval_bounce_out(t: f64) -> f64 {
    const N1: f64 = 7.5625;
    const D1: f64 = 2.75;

    if t < 1.0 / D1 {
        N1 * t * t
    } else if t < 2.0 / D1 {
        let u = t - 1.5 / D1;
        N1 * u * u + 0.75
    } else if t < 2.5 / D1 {
        let u = t - 2.25 / D1;
        N1 * u * u + 0.9375
    } else {
        let u = t - 2.625 / D1;
        N1 * u * u + 0.984375
    }
}

/// Evaluates CSS Easing Functions Level 1 `steps(n, jump)` for clamped `t` in `[0, 1]`.
fn eval_steps(t: f64, n: u32, jump: StepPosition) -> f64 {
    let n_f = f64::from(n);
    let mut current_step = (t * n_f).floor();
    if matches!(jump, StepPosition::Start | StepPosition::Both) {
        current_step += 1.0;
    }

    let jumps = match jump {
        StepPosition::Start | StepPosition::End => n_f,
        StepPosition::None => f64::from(n - 1),
        StepPosition::Both => n_f + 1.0,
    };

    let clamped_step = current_step.clamp(0.0, jumps);
    clamped_step / jumps
}

/// CSS cubic-bezier timing function with control points `(0, 0)`, `(x1, y1)`,
/// `(x2, y2)`, `(1, 1)`.
///
/// The `x` control points must lie in `[0, 1]` so that `x(u)` is monotonically
/// non-decreasing on `[0, 1]` and has a unique inverse `u(t)` for every
/// `t` in `[0, 1]`. The `y` control points may be any finite numbers.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CubicBezier {
    pub x1: f64,
    pub y1: f64,
    pub x2: f64,
    pub y2: f64,
}

impl CubicBezier {
    /// CSS `linear` equivalent: `cubic-bezier(0, 0, 1, 1)`.
    pub const LINEAR: Self = Self {
        x1: 0.0,
        y1: 0.0,
        x2: 1.0,
        y2: 1.0,
    };

    /// CSS `ease` preset: `cubic-bezier(0.25, 0.1, 0.25, 1.0)`.
    pub const EASE: Self = Self {
        x1: 0.25,
        y1: 0.1,
        x2: 0.25,
        y2: 1.0,
    };

    /// CSS `ease-in` preset: `cubic-bezier(0.42, 0.0, 1.0, 1.0)`.
    pub const EASE_IN: Self = Self {
        x1: 0.42,
        y1: 0.0,
        x2: 1.0,
        y2: 1.0,
    };

    /// CSS `ease-out` preset: `cubic-bezier(0.0, 0.0, 0.58, 1.0)`.
    pub const EASE_OUT: Self = Self {
        x1: 0.0,
        y1: 0.0,
        x2: 0.58,
        y2: 1.0,
    };

    /// CSS `ease-in-out` preset: `cubic-bezier(0.42, 0.0, 0.58, 1.0)`.
    pub const EASE_IN_OUT: Self = Self {
        x1: 0.42,
        y1: 0.0,
        x2: 0.58,
        y2: 1.0,
    };

    /// Creates a validated CSS cubic-bezier timing function.
    ///
    /// Fails with [`EaseError::NonFinite`] if any coordinate is non-finite, or
    /// [`EaseError::XOutOfRange`] if `x1` or `x2` is outside `[0, 1]`.
    pub fn new(x1: f64, y1: f64, x2: f64, y2: f64) -> Result<Self, EaseError> {
        let bezier = Self { x1, y1, x2, y2 };
        bezier.validate()?;
        Ok(bezier)
    }

    /// Validates that all control-point coordinates are finite and `x1, x2`
    /// lie within `[0, 1]`.
    pub fn validate(&self) -> Result<(), EaseError> {
        if !self.x1.is_finite()
            || !self.y1.is_finite()
            || !self.x2.is_finite()
            || !self.y2.is_finite()
        {
            return Err(EaseError::NonFinite);
        }
        if !(0.0..=1.0).contains(&self.x1) || !(0.0..=1.0).contains(&self.x2) {
            return Err(EaseError::XOutOfRange);
        }
        Ok(())
    }

    /// Evaluates the parametric `x(u)` coordinate in Bernstein form.
    #[must_use]
    pub fn sample_x(&self, u: f64) -> f64 {
        sample_bezier_1d(self.x1, self.x2, u)
    }

    /// Evaluates the parametric `y(u)` coordinate in Bernstein form.
    #[must_use]
    pub fn sample_y(&self, u: f64) -> f64 {
        sample_bezier_1d(self.y1, self.y2, u)
    }

    /// Evaluates the derivative `dx/du` at parameter `u`.
    #[must_use]
    fn sample_dx(&self, u: f64) -> f64 {
        let inv = 1.0 - u;
        3.0 * (inv * inv * self.x1 + 2.0 * inv * u * (self.x2 - self.x1) + u * u * (1.0 - self.x2))
    }

    /// Solves `x(u) = t` for `u` in `[0, 1]` using safeguarded Newton iteration
    /// with a guaranteed bisection fallback.
    ///
    /// Finite `t` is clamped to `[0, 1]`. Converges to `|x(u) - t| < 1e-12`
    /// within at most [`MAX_SOLVER_ITERATIONS`] (64) iterations.
    pub fn solve_u(&self, t: f64) -> Result<f64, EaseError> {
        self.validate()?;
        if !t.is_finite() {
            return Err(EaseError::NonFinite);
        }
        let t = t.clamp(0.0, 1.0);
        if t == 0.0 {
            return Ok(0.0);
        }
        if t == 1.0 {
            return Ok(1.0);
        }

        let mut lo = 0.0_f64;
        let mut hi = 1.0_f64;
        let mut u = t;
        let mut prev_step = 1.0_f64;
        let mut step = 1.0_f64;
        let tol = INTERNAL_SOLVER_TOLERANCE
            .min(SOLVER_TOLERANCE * t)
            .max(f64::EPSILON * t);

        for _ in 0..MAX_SOLVER_ITERATIONS {
            let err = self.sample_x(u) - t;
            if err.abs() <= tol {
                return Ok(u);
            }

            if err < 0.0 {
                lo = u;
            } else {
                hi = u;
            }

            let mid = 0.5 * (lo + hi);
            if mid == lo || mid == hi {
                return Ok(mid);
            }

            let d = self.sample_dx(u);
            let newton_out_of_range = ((u - hi) * d - err) * ((u - lo) * d - err) >= 0.0;
            let newton_too_slow = (2.0 * err).abs() > (prev_step * d).abs();

            prev_step = step;
            if newton_out_of_range || newton_too_slow || d <= 0.0 {
                step = mid - lo;
                u = mid;
            } else {
                step = err / d;
                let next = u - step;
                if next > lo && next < hi {
                    u = next;
                } else {
                    step = mid - lo;
                    u = mid;
                }
            }
        }

        let mid = 0.5 * (lo + hi);
        if (self.sample_x(mid) - t).abs() < (self.sample_x(u) - t).abs() {
            Ok(mid)
        } else {
            Ok(u)
        }
    }

    /// Evaluates the cubic-bezier easing function `y(u(t))` at progress `t`.
    ///
    /// Finite `t` is clamped to `[0, 1]`; non-finite `t` returns
    /// [`EaseError::NonFinite`]. Returns `0.0` at `t <= 0.0` and `1.0` at
    /// `t >= 1.0` exactly.
    pub fn eval(&self, t: f64) -> Result<f64, EaseError> {
        let u = self.solve_u(t)?;
        if u == 0.0 {
            return Ok(0.0);
        }
        if u == 1.0 {
            return Ok(1.0);
        }
        let y = self.sample_y(u);
        if !y.is_finite() {
            return Err(EaseError::NonFinite);
        }
        Ok(y)
    }
}

/// Evaluates the 1-D cubic Bernstein polynomial with endpoints `0` and `1` and
/// interior control points `p1` and `p2`.
#[inline]
fn sample_bezier_1d(p1: f64, p2: f64, u: f64) -> f64 {
    let inv = 1.0 - u;
    let inv2 = inv * inv;
    let u2 = u * u;
    3.0 * inv2 * u * p1 + 3.0 * inv * u2 * p2 + u2 * u
}
