//! Quaternion log/exp maps, SQUAD (spherical quadrangle) interpolation and a C1
//! quaternion spline sampled over time.
//!
//! The module carries its own double-precision [`Quatd`] so it stays independent
//! of the crate's other math types. All entry points validate their inputs and
//! fail closed with [`SquadError`]; every quaternion they return is unit length.

use std::f64::consts::PI;
use std::fmt;
use std::ops::{Add, Mul, Neg};

/// Angle (radians) below which [`slerp`] falls back to a normalized lerp.
pub const SLERP_LERP_THRESHOLD: f64 = 1e-6;

/// Minimum norm a key must have to be normalizable.
pub const MIN_KEY_NORM: f64 = 1e-12;

/// Vector-part length below which log/exp use their small-angle limits.
const SMALL_VECTOR: f64 = 1e-12;

/// Fraction of the spline's time span used as the finite-difference step in
/// [`QuatSpline::angular_velocity`].
const FD_STEP_FRACTION: f64 = 1e-7;

/// Double-precision quaternion `w + xi + yj + zk`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Quatd {
    pub w: f64,
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

impl Quatd {
    /// Identity rotation.
    pub const IDENTITY: Self = Self {
        w: 1.0,
        x: 0.0,
        y: 0.0,
        z: 0.0,
    };

    #[must_use]
    pub const fn new(w: f64, x: f64, y: f64, z: f64) -> Self {
        Self { w, x, y, z }
    }

    /// Pure quaternion `(0, v)`.
    #[must_use]
    pub const fn pure(v: [f64; 3]) -> Self {
        Self::new(0.0, v[0], v[1], v[2])
    }

    /// Unit rotation of `angle` radians about `axis`. Returns `None` when the
    /// axis is degenerate or any input is non-finite.
    #[must_use]
    pub fn from_axis_angle(axis: [f64; 3], angle: f64) -> Option<Self> {
        if !angle.is_finite() || axis.iter().any(|c| !c.is_finite()) {
            return None;
        }
        let len = (axis[0] * axis[0] + axis[1] * axis[1] + axis[2] * axis[2]).sqrt();
        if len <= MIN_KEY_NORM || !len.is_finite() {
            return None;
        }
        let (s, c) = (angle * 0.5).sin_cos();
        let k = s / len;
        Self::new(c, axis[0] * k, axis[1] * k, axis[2] * k).normalize()
    }

    /// Vector part `(x, y, z)`.
    #[must_use]
    pub const fn vector(self) -> [f64; 3] {
        [self.x, self.y, self.z]
    }

    #[must_use]
    pub fn is_finite(self) -> bool {
        self.w.is_finite() && self.x.is_finite() && self.y.is_finite() && self.z.is_finite()
    }

    #[must_use]
    pub fn dot(self, o: Self) -> f64 {
        self.w * o.w + self.x * o.x + self.y * o.y + self.z * o.z
    }

    #[must_use]
    pub fn norm(self) -> f64 {
        self.dot(self).sqrt()
    }

    /// Unit quaternion in the same direction, or `None` when the input is
    /// non-finite or its norm is not above [`MIN_KEY_NORM`].
    #[must_use]
    pub fn normalize(self) -> Option<Self> {
        if !self.is_finite() {
            return None;
        }
        let n = self.norm();
        if !n.is_finite() || n <= MIN_KEY_NORM {
            return None;
        }
        Some(self.scale(1.0 / n))
    }

    #[must_use]
    pub fn scale(self, s: f64) -> Self {
        Self::new(self.w * s, self.x * s, self.y * s, self.z * s)
    }

    /// Conjugate; the inverse for unit quaternions.
    #[must_use]
    pub fn conj(self) -> Self {
        Self::new(self.w, -self.x, -self.y, -self.z)
    }

    /// Logarithm of a unit quaternion: the pure quaternion `(0, axis * angle/2)`.
    ///
    /// The input is normalized first; a degenerate input maps to zero. For
    /// `w < 0` the half-angle exceeds `pi/2`, so `exp(log(q)) == q` holds for
    /// both hemispheres.
    #[must_use]
    pub fn log(self) -> Self {
        let Some(q) = self.normalize() else {
            return Self::pure([0.0; 3]);
        };
        let s = (q.x * q.x + q.y * q.y + q.z * q.z).sqrt();
        if q.w < 0.0 && s <= SMALL_VECTOR {
            // Near -identity the half-angle is atan2(s, w) -> pi, not 0, so
            // the result is pi along the (tiny) vector direction. The axis is
            // rescaled by its largest component first so subnormal parts do
            // not overflow; at exactly -identity any axis works and we pick x.
            let half = s.atan2(q.w);
            let m = q.x.abs().max(q.y.abs()).max(q.z.abs());
            if m == 0.0 {
                return Self::pure([half, 0.0, 0.0]);
            }
            let u = [q.x / m, q.y / m, q.z / m];
            let k = half / (u[0] * u[0] + u[1] * u[1] + u[2] * u[2]).sqrt();
            return Self::pure([u[0] * k, u[1] * k, u[2] * k]);
        }
        if s <= SMALL_VECTOR {
            // atan2(s, w) / s -> 1 / w = 1 as s -> 0 for w = +1.
            return Self::pure([q.x, q.y, q.z]);
        }
        let half = s.atan2(q.w);
        let k = half / s;
        Self::pure([q.x * k, q.y * k, q.z * k])
    }

    /// Exponential of the pure part of `self` (the scalar part is ignored):
    /// `(cos |v|, sin |v| * v / |v|)`. Always unit for finite input.
    #[must_use]
    pub fn exp(self) -> Self {
        let v = self.vector();
        let theta = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
        let q = if theta <= SMALL_VECTOR {
            Self::new(1.0, v[0], v[1], v[2])
        } else {
            let (s, c) = theta.sin_cos();
            let k = s / theta;
            Self::new(c, v[0] * k, v[1] * k, v[2] * k)
        };
        q.normalize().unwrap_or(Self::IDENTITY)
    }

    /// Rotation angle (radians, in `[0, pi]`) between two unit rotations.
    #[must_use]
    pub fn angle_to(self, o: Self) -> f64 {
        let d = self.dot(o).abs().min(1.0);
        2.0 * d.acos()
    }

    /// `self` or `-self`, whichever lies in the hemisphere of `reference`.
    #[must_use]
    pub fn aligned_to(self, reference: Self) -> Self {
        if self.dot(reference) < 0.0 {
            -self
        } else {
            self
        }
    }

    /// Rotates vector `v` by this (unit) quaternion.
    #[must_use]
    pub fn rotate(self, v: [f64; 3]) -> [f64; 3] {
        (self * Self::pure(v) * self.conj()).vector()
    }
}

impl Add for Quatd {
    type Output = Self;

    fn add(self, o: Self) -> Self {
        Self::new(self.w + o.w, self.x + o.x, self.y + o.y, self.z + o.z)
    }
}

impl Neg for Quatd {
    type Output = Self;

    fn neg(self) -> Self {
        self.scale(-1.0)
    }
}

/// Hamilton product `self * o`.
impl Mul for Quatd {
    type Output = Self;

    fn mul(self, o: Self) -> Self {
        Self::new(
            self.w * o.w - self.x * o.x - self.y * o.y - self.z * o.z,
            self.w * o.x + self.x * o.w + self.y * o.z - self.z * o.y,
            self.w * o.y - self.x * o.z + self.y * o.w + self.z * o.x,
            self.w * o.z + self.x * o.y - self.y * o.x + self.z * o.w,
        )
    }
}

/// Errors from spline construction and sampling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SquadError {
    /// Fewer than two keys were supplied.
    TooFewKeys(usize),
    /// `times` and `keys` have different lengths.
    LengthMismatch { times: usize, keys: usize },
    /// The time at this index is NaN or infinite.
    NonFiniteTime(usize),
    /// The time at this index is not strictly greater than its predecessor.
    NonIncreasingTime(usize),
    /// The key at this index is non-finite or has (near) zero norm.
    InvalidKey(usize),
    /// A sample time or interpolation parameter is NaN or infinite.
    NonFiniteParameter,
    /// An argument quaternion is non-finite or not normalizable.
    InvalidQuaternion,
    /// The angular velocity is not representable (the time span is so small
    /// that the finite-difference rate overflows `f64`).
    NonFiniteVelocity,
}

impl fmt::Display for SquadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooFewKeys(n) => write!(f, "quaternion spline needs at least 2 keys, got {n}"),
            Self::LengthMismatch { times, keys } => {
                write!(f, "times/keys length mismatch: {times} times, {keys} keys")
            }
            Self::NonFiniteTime(i) => write!(f, "time {i} is not finite"),
            Self::NonIncreasingTime(i) => write!(f, "time {i} is not strictly increasing"),
            Self::InvalidKey(i) => write!(f, "key {i} is not a normalizable finite quaternion"),
            Self::NonFiniteParameter => write!(f, "sample parameter is not finite"),
            Self::InvalidQuaternion => write!(f, "quaternion is not finite and normalizable"),
            Self::NonFiniteVelocity => write!(f, "angular velocity is not finite"),
        }
    }
}

impl std::error::Error for SquadError {}

fn check_quat(q: Quatd) -> Result<Quatd, SquadError> {
    q.normalize().ok_or(SquadError::InvalidQuaternion)
}

fn check_param(t: f64) -> Result<f64, SquadError> {
    if t.is_finite() {
        Ok(t)
    } else {
        Err(SquadError::NonFiniteParameter)
    }
}

/// Spherical linear interpolation along the short arc, on already-unit inputs.
fn slerp_unit(a: Quatd, b: Quatd, t: f64) -> Quatd {
    slerp_direct(a, b.aligned_to(a), t)
}

/// Slerp along the arc from `a` to `b` as given (no short-arc sign flip), on
/// unit inputs. Falls back to the short arc when `a` and `b` are (nearly)
/// antipodal, where the direct arc is undefined.
fn slerp_direct(a: Quatd, b: Quatd, t: f64) -> Quatd {
    let d = a.dot(b).clamp(-1.0, 1.0);
    let angle = d.acos();
    let q = if angle < SLERP_LERP_THRESHOLD {
        a.scale(1.0 - t) + b.scale(t)
    } else if PI - angle < SLERP_LERP_THRESHOLD {
        return slerp_direct(a, -b, t);
    } else {
        let s = angle.sin();
        let ka = ((1.0 - t) * angle).sin() / s;
        let kb = (t * angle).sin() / s;
        a.scale(ka) + b.scale(kb)
    };
    q.normalize().unwrap_or(a)
}

/// Short-arc spherical linear interpolation. Inputs are normalized first;
/// below [`SLERP_LERP_THRESHOLD`] radians of separation a normalized lerp is
/// used. The result is unit and lies in the hemisphere of `a`.
pub fn slerp(a: Quatd, b: Quatd, t: f64) -> Result<Quatd, SquadError> {
    let a = check_quat(a)?;
    let b = check_quat(b)?;
    let t = check_param(t)?;
    Ok(slerp_unit(a, b, t))
}

/// SQUAD intermediate control quaternion for key `q` with neighbours `prev`
/// and `next`: `q * exp(-(log(q^-1 next) + log(q^-1 prev)) / 4)`. The
/// neighbours are aligned to the hemisphere of `q` first.
pub fn squad_control(prev: Quatd, q: Quatd, next: Quatd) -> Result<Quatd, SquadError> {
    let q = check_quat(q)?;
    let prev = check_quat(prev)?.aligned_to(q);
    let next = check_quat(next)?.aligned_to(q);
    Ok(control_unit(prev, q, next))
}

fn control_unit(prev: Quatd, q: Quatd, next: Quatd) -> Quatd {
    let inv = q.conj();
    let l_next = (inv * next).log();
    let l_prev = (inv * prev).log();
    let arg = (l_next + l_prev).scale(-0.25);
    (q * arg.exp()).normalize().unwrap_or(q)
}

/// SQUAD on unit inputs. `q1` is aligned to `q0` and each control to its key
/// once; the inner and blending slerps then follow the direct arc. A per-`t`
/// short-arc flip there would jump whenever the inner and outer paths drift
/// more than 90 degrees (in quaternion space) apart.
fn squad_unit(q0: Quatd, s0: Quatd, s1: Quatd, q1: Quatd, t: f64) -> Quatd {
    let q1 = q1.aligned_to(q0);
    let s0 = s0.aligned_to(q0);
    let s1 = s1.aligned_to(q1);
    let outer = slerp_direct(q0, q1, t);
    let inner = slerp_direct(s0, s1, t);
    slerp_direct(outer, inner, 2.0 * t * (1.0 - t))
}

/// SQUAD: `slerp(slerp(q0, q1, t), slerp(s0, s1, t), 2t(1 - t))`.
///
/// `q1` is first aligned to the hemisphere of `q0`, and `s0`/`s1` to their
/// keys; the inner and blending slerps then take the direct arc, so the curve
/// is continuous in `t`. Returns `q0` at `t = 0` and (the aligned) `q1` at
/// `t = 1`.
pub fn squad(q0: Quatd, s0: Quatd, s1: Quatd, q1: Quatd, t: f64) -> Result<Quatd, SquadError> {
    let q0 = check_quat(q0)?;
    let s0 = check_quat(s0)?;
    let s1 = check_quat(s1)?;
    let q1 = check_quat(q1)?;
    let t = check_param(t)?;
    Ok(squad_unit(q0, s0, s1, q1, t))
}

/// C1 quaternion spline through timed keys, interpolated segment-wise with
/// SQUAD.
///
/// Keys are normalized and sign-aligned to their predecessor on construction,
/// so antipodal inputs describing the same rotation never produce a long-way
/// spin. The spline is C1 in time for uniformly spaced keys.
#[derive(Debug, Clone, PartialEq)]
pub struct QuatSpline {
    times: Vec<f64>,
    keys: Vec<Quatd>,
    controls: Vec<Quatd>,
}

impl QuatSpline {
    /// Builds a spline. Requires at least two keys, equal lengths, strictly
    /// increasing finite times and finite keys with norm above
    /// [`MIN_KEY_NORM`]. Endpoint control quaternions clamp to their key.
    pub fn new(times: &[f64], keys: &[Quatd]) -> Result<Self, SquadError> {
        if times.len() != keys.len() {
            return Err(SquadError::LengthMismatch {
                times: times.len(),
                keys: keys.len(),
            });
        }
        if keys.len() < 2 {
            return Err(SquadError::TooFewKeys(keys.len()));
        }
        for (i, &t) in times.iter().enumerate() {
            if !t.is_finite() {
                return Err(SquadError::NonFiniteTime(i));
            }
            if i > 0 && t <= times[i - 1] {
                return Err(SquadError::NonIncreasingTime(i));
            }
        }
        if !(times[times.len() - 1] - times[0]).is_finite() {
            return Err(SquadError::NonFiniteTime(times.len() - 1));
        }

        let mut aligned: Vec<Quatd> = Vec::with_capacity(keys.len());
        for (i, &k) in keys.iter().enumerate() {
            let q = k.normalize().ok_or(SquadError::InvalidKey(i))?;
            let q = match aligned.last() {
                Some(&prev) => q.aligned_to(prev),
                None => q,
            };
            aligned.push(q);
        }

        let n = aligned.len();
        let mut controls = Vec::with_capacity(n);
        for i in 0..n {
            if i == 0 || i == n - 1 {
                controls.push(aligned[i]);
            } else {
                controls.push(control_unit(aligned[i - 1], aligned[i], aligned[i + 1]));
            }
        }

        Ok(Self {
            times: times.to_vec(),
            keys: aligned,
            controls,
        })
    }

    /// Key times.
    #[must_use]
    pub fn times(&self) -> &[f64] {
        &self.times
    }

    /// Normalized, hemisphere-aligned keys.
    #[must_use]
    pub fn keys(&self) -> &[Quatd] {
        &self.keys
    }

    /// SQUAD control quaternions (one per key; endpoints equal their key).
    #[must_use]
    pub fn controls(&self) -> &[Quatd] {
        &self.controls
    }

    #[must_use]
    pub fn start_time(&self) -> f64 {
        self.times[0]
    }

    #[must_use]
    pub fn end_time(&self) -> f64 {
        self.times[self.times.len() - 1]
    }

    /// Index `i` of the segment `[times[i], times[i + 1]]` containing `t`
    /// (already clamped into range).
    fn segment(&self, t: f64) -> usize {
        let last = self.times.len() - 2;
        // First index whose time is > t, minus one.
        let upper = self.times.partition_point(|&k| k <= t);
        upper.saturating_sub(1).min(last)
    }

    fn sample_clamped(&self, t: f64) -> Quatd {
        let t = t.clamp(self.start_time(), self.end_time());
        let i = self.segment(t);
        let (t0, t1) = (self.times[i], self.times[i + 1]);
        let u = ((t - t0) / (t1 - t0)).clamp(0.0, 1.0);
        // Keys are hemisphere-aligned in sequence and each segment is
        // continuous from keys[i] to keys[i + 1], so consecutive samples are
        // sign-continuous without a per-sample flip.
        squad_unit(
            self.keys[i],
            self.controls[i],
            self.controls[i + 1],
            self.keys[i + 1],
            u,
        )
    }

    /// Samples the spline at `t`, clamping outside `[start_time, end_time]`.
    /// The result is unit and sign-continuous along the curve (it starts each
    /// segment exactly in the hemisphere of the aligned key).
    pub fn sample(&self, t: f64) -> Result<Quatd, SquadError> {
        let t = check_param(t)?;
        Ok(self.sample_clamped(t))
    }

    /// Samples at each time, flipping each output into the hemisphere of the
    /// previous output so the sequence is sign-continuous.
    pub fn sample_many(&self, ts: &[f64]) -> Result<Vec<Quatd>, SquadError> {
        let mut out: Vec<Quatd> = Vec::with_capacity(ts.len());
        for &t in ts {
            let q = self.sample(t)?;
            let q = match out.last() {
                Some(&prev) => q.aligned_to(prev),
                None => q,
            };
            out.push(q);
        }
        Ok(out)
    }

    /// World-frame angular velocity (radians per unit time) at `t`, from a
    /// central finite difference over the log map:
    /// `omega = 2 log(q(t + h) q(t - h)^-1) / (2h)`. The stencil is clamped to
    /// the spline's range (becoming one-sided at the ends).
    pub fn angular_velocity(&self, t: f64) -> Result<[f64; 3], SquadError> {
        let t = check_param(t)?;
        let (start, end) = (self.start_time(), self.end_time());
        let t = t.clamp(start, end);
        let h = (end - start) * FD_STEP_FRACTION;
        let ta = (t - h).max(start);
        let tb = (t + h).min(end);
        let dt = tb - ta;
        if dt <= 0.0 || !dt.is_finite() {
            return Ok([0.0; 3]);
        }
        let qa = self.sample_clamped(ta);
        let qb = self.sample_clamped(tb).aligned_to(qa);
        let delta = (qb * qa.conj()).log().vector();
        // Divide before scaling: `2.0 / dt` overflows for subnormal `dt`
        // (tiny but valid spans), which would turn a zero delta into NaN.
        let omega = [
            2.0 * (delta[0] / dt),
            2.0 * (delta[1] / dt),
            2.0 * (delta[2] / dt),
        ];
        if omega.iter().all(|c| c.is_finite()) {
            Ok(omega)
        } else {
            Err(SquadError::NonFiniteVelocity)
        }
    }
}
