//! Cubic Bezier easing curve solver with bracketed Newton/bisection inversion.

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CubicBezierEase {
    pub x1: f64,
    pub y1: f64,
    pub x2: f64,
    pub y2: f64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CurveError {
    InvalidControlPoint,
    OutOfRangeTime,
}

impl fmt::Display for CurveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidControlPoint => write!(f, "bezier x control points must lie in [0, 1]"),
            Self::OutOfRangeTime => write!(f, "curve query time must be finite"),
        }
    }
}

impl std::error::Error for CurveError {}

impl CubicBezierEase {
    pub const EASE_IN_OUT: Self = Self { x1: 0.42, y1: 0.0, x2: 0.58, y2: 1.0 };

    pub fn new(x1: f64, y1: f64, x2: f64, y2: f64) -> Result<Self, CurveError> {
        if ![x1, y1, x2, y2].iter().all(|v| v.is_finite()) || !(0.0..=1.0).contains(&x1) || !(0.0..=1.0).contains(&x2) {
            return Err(CurveError::InvalidControlPoint);
        }
        Ok(Self { x1, y1, x2, y2 })
    }

    #[inline]
    #[must_use]
    pub fn sample_x(self, u: f64) -> f64 {
        let omt = 1.0 - u;
        3.0 * omt * omt * u * self.x1 + 3.0 * omt * u * u * self.x2 + u * u * u
    }

    #[inline]
    #[must_use]
    pub fn sample_dx(self, u: f64) -> f64 {
        let omt = 1.0 - u;
        3.0 * omt * omt * self.x1 + 6.0 * omt * u * (self.x2 - self.x1) + 3.0 * u * u * (1.0 - self.x2)
    }

    #[inline]
    #[must_use]
    pub fn sample_y(self, u: f64) -> f64 {
        let omt = 1.0 - u;
        3.0 * omt * omt * u * self.y1 + 3.0 * omt * u * u * self.y2 + u * u * u
    }

    pub fn eval(self, t: f64) -> Result<f64, CurveError> {
        if !t.is_finite() {
            return Err(CurveError::OutOfRangeTime);
        }
        let x = t.clamp(0.0, 1.0);
        if x <= 0.0 {
            return Ok(0.0);
        }
        if x >= 1.0 {
            return Ok(1.0);
        }
        let mut lo = 0.0_f64;
        let mut hi = 1.0_f64;
        let mut u = x;
        for _ in 0..32 {
            let err = self.sample_x(u) - x;
            if err.abs() < 1e-11 {
                break;
            }
            if err < 0.0 {
                lo = u;
            } else {
                hi = u;
            }
            let d = self.sample_dx(u);
            let next = if d.abs() > 1e-9 { u - err / d } else { 0.5 * (lo + hi) };
            u = if next > lo && next < hi { next } else { 0.5 * (lo + hi) };
        }
        Ok(self.sample_y(u))
    }
}
