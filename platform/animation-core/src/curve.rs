//! Scalar animation keyframes and Step / Linear / CubicHermite / CubicBezier curve evaluation.

use crate::AnimError;

/// Interpolation mode across keyframe segments.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Interpolation {
    Step,
    Linear,
    CubicHermite,
    CubicBezier,
}

/// Scalar keyframe with segment incoming/outgoing slopes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Keyframe {
    pub time: f64,
    pub value: f64,
    pub in_tangent: f64,
    pub out_tangent: f64,
}

impl Keyframe {
    pub const fn new(time: f64, value: f64) -> Self {
        Self {
            time,
            value,
            in_tangent: 0.0,
            out_tangent: 0.0,
        }
    }

    pub const fn with_tangents(time: f64, value: f64, in_tangent: f64, out_tangent: f64) -> Self {
        Self {
            time,
            value,
            in_tangent,
            out_tangent,
        }
    }
}

/// Monotonic 1D animation curve defined by sorted keyframes.
#[derive(Debug, Clone, PartialEq)]
pub struct Curve {
    keys: Vec<Keyframe>,
    interpolation: Interpolation,
}

impl Curve {
    pub fn new(keys: Vec<Keyframe>, interpolation: Interpolation) -> Result<Self, AnimError> {
        if keys.is_empty() {
            return Err(AnimError::InvalidInput("curve requires at least one keyframe".into()));
        }
        for (i, key) in keys.iter().enumerate() {
            if !key.time.is_finite()
                || !key.value.is_finite()
                || !key.in_tangent.is_finite()
                || !key.out_tangent.is_finite()
            {
                return Err(AnimError::NonFinite("curve keyframe contains non-finite value".into()));
            }
            if i > 0 && key.time <= keys[i - 1].time {
                return Err(AnimError::InvalidInput(
                    "curve keyframe times must be strictly increasing".into(),
                ));
            }
        }
        Ok(Self {
            keys,
            interpolation,
        })
    }

    pub fn keys(&self) -> &[Keyframe] {
        &self.keys
    }

    pub fn interpolation(&self) -> Interpolation {
        self.interpolation
    }

    pub fn evaluate(&self, t: f64) -> Result<f64, AnimError> {
        if !t.is_finite() {
            return Err(AnimError::NonFinite("curve sample time is non-finite".into()));
        }
        let first = self.keys[0];
        if t <= first.time {
            return Ok(first.value);
        }
        let last = *self.keys.last().expect("non-empty keys checked in constructor");
        if t >= last.time {
            return Ok(last.value);
        }
        let idx = self.keys.partition_point(|k| k.time <= t);
        let k0 = self.keys[idx - 1];
        if t == k0.time {
            return Ok(k0.value);
        }
        let k1 = self.keys[idx];
        if t == k1.time {
            return Ok(k1.value);
        }
        let dt = k1.time - k0.time;
        let u = (t - k0.time) / dt;
        Ok(match self.interpolation {
            Interpolation::Step => k0.value,
            Interpolation::Linear => k0.value + (k1.value - k0.value) * u,
            Interpolation::CubicHermite => eval_hermite(k0.value, k0.out_tangent, k1.value, k1.in_tangent, dt, u),
            Interpolation::CubicBezier => {
                let p0 = k0.value;
                let p1 = k0.value + (dt * k0.out_tangent) / 3.0;
                let p2 = k1.value - (dt * k1.in_tangent) / 3.0;
                let p3 = k1.value;
                eval_bezier_1d(p0, p1, p2, p3, u)
            }
        })
    }
}

/// Evaluates a standard cubic Hermite segment over unit parameter `u in [0, 1]`.
pub fn eval_hermite(v0: f64, out_tan0: f64, v1: f64, in_tan1: f64, dt: f64, u: f64) -> f64 {
    let u2 = u * u;
    let u3 = u2 * u;
    let h00 = 2.0 * u3 - 3.0 * u2 + 1.0;
    let h10 = u3 - 2.0 * u2 + u;
    let h01 = -2.0 * u3 + 3.0 * u2;
    let h11 = u3 - u2;
    h00 * v0 + h10 * (dt * out_tan0) + h01 * v1 + h11 * (dt * in_tan1)
}

/// Evaluates a 1D cubic Bezier curve `B(u)` with four scalar control points.
pub fn eval_bezier_1d(p0: f64, p1: f64, p2: f64, p3: f64, u: f64) -> f64 {
    let omt = 1.0 - u;
    let omt2 = omt * omt;
    let u2 = u * u;
    omt2 * omt * p0 + 3.0 * omt2 * u * p1 + 3.0 * omt * u2 * p2 + u2 * u * p3
}
