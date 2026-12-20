//! Dual-quaternion rigid transforms, screw interpolation (ScLERP), dual-quaternion linear
//! blending (DLB) and DLB skinning.
//!
//! The types here are self-contained and do not depend on [`crate::math`].
//!
//! Conventions:
//! - Quaternions use the Hamilton product and are stored as `w, x, y, z`.
//! - A unit dual quaternion `real + ε·dual` encodes the rigid motion "rotate by `real`, then
//!   translate by `t`", with `dual = ½·(0, t)·real`.
//! - 4x4 matrices are column-major (`m[column][row]`), matching [`crate::math::Mat4`]: the
//!   translation lives in `m[3][0..3]` and the bottom row is `m[0..4][3] = [0, 0, 0, 1]`.
//! - `a * b` composes like the matrix product `A·B`: `b` is applied first, then `a`.

use core::fmt;
use core::ops::{Add, Mul, Neg, Sub};

/// Norm below which a quaternion is treated as degenerate.
const NORM_EPSILON: f64 = 1e-12;

/// Absolute tolerance on orthonormality and the affine bottom row for [`DualQuat::from_mat4`].
pub const RIGID_TOLERANCE: f64 = 1e-9;

/// `sin(θ/2)` below which [`sclerp`] treats the relative motion as a pure translation.
const SCREW_ANGLE_EPSILON: f64 = 1e-9;

/// Errors produced by dual-quaternion construction, interpolation, blending and skinning.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DqError {
    /// The matrix is not a rigid transform (non-orthonormal rotation, reflection or
    /// non-affine bottom row).
    NotRigid,
    /// An input contained NaN or infinity.
    NonFinite,
    /// A quaternion that must be invertible or normalizable had (near) zero norm.
    ZeroNorm,
    /// [`dlb`] was called with no entries.
    EmptyBlend,
    /// A blend weight was NaN, infinite or negative (`index` is the entry or influence slot).
    InvalidWeight { index: usize },
    /// The weights summed to zero or less. `vertex` is set when skinning.
    WeightSumNotPositive { vertex: Option<usize> },
    /// The `rest`, `influences` and `out` slices passed to [`skin_vertices`] differ in length.
    LengthMismatch {
        rest: usize,
        influences: usize,
        out: usize,
    },
    /// A vertex referenced a joint index outside `joints`.
    JointIndexOutOfRange {
        vertex: usize,
        joint: u16,
        joint_count: usize,
    },
    /// A joint transform was non-finite or not normalizable.
    InvalidJoint { joint: usize },
    /// A rest-pose vertex was non-finite.
    InvalidVertex { vertex: usize },
}

impl fmt::Display for DqError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotRigid => write!(f, "matrix is not a rigid transform"),
            Self::NonFinite => write!(f, "non-finite input"),
            Self::ZeroNorm => write!(f, "quaternion has zero norm"),
            Self::EmptyBlend => write!(f, "dual-quaternion blend has no entries"),
            Self::InvalidWeight { index } => write!(f, "invalid blend weight at index {index}"),
            Self::WeightSumNotPositive { vertex: Some(v) } => {
                write!(f, "weights of vertex {v} do not sum to a positive value")
            }
            Self::WeightSumNotPositive { vertex: None } => {
                write!(f, "blend weights do not sum to a positive value")
            }
            Self::LengthMismatch {
                rest,
                influences,
                out,
            } => write!(
                f,
                "length mismatch: rest {rest}, influences {influences}, out {out}"
            ),
            Self::JointIndexOutOfRange {
                vertex,
                joint,
                joint_count,
            } => write!(
                f,
                "vertex {vertex} references joint {joint} but only {joint_count} joints exist"
            ),
            Self::InvalidJoint { joint } => {
                write!(f, "joint {joint} is not a valid rigid transform")
            }
            Self::InvalidVertex { vertex } => write!(f, "rest vertex {vertex} is non-finite"),
        }
    }
}

impl std::error::Error for DqError {}

#[inline]
fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[inline]
fn dot3(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
fn finite3(v: [f64; 3]) -> bool {
    v.iter().all(|c| c.is_finite())
}

/// Quaternion `w + x·i + y·j + z·k` (Hamilton convention).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Quat {
    pub w: f64,
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

impl Quat {
    pub const IDENTITY: Self = Self::new(1.0, 0.0, 0.0, 0.0);
    pub const ZERO: Self = Self::new(0.0, 0.0, 0.0, 0.0);

    #[inline]
    pub const fn new(w: f64, x: f64, y: f64, z: f64) -> Self {
        Self { w, x, y, z }
    }

    #[inline]
    pub const fn identity() -> Self {
        Self::IDENTITY
    }

    /// Pure quaternion `(0, v)`.
    #[inline]
    pub const fn from_vector(v: [f64; 3]) -> Self {
        Self::new(0.0, v[0], v[1], v[2])
    }

    /// Rotation of `angle` radians about `axis` (normalized internally).
    pub fn from_axis_angle(axis: [f64; 3], angle: f64) -> Result<Self, DqError> {
        if !finite3(axis) || !angle.is_finite() {
            return Err(DqError::NonFinite);
        }
        let len = dot3(axis, axis).sqrt();
        if !len.is_finite() {
            return Err(DqError::NonFinite);
        }
        if len < NORM_EPSILON {
            return Err(DqError::ZeroNorm);
        }
        let (s, c) = (0.5 * angle).sin_cos();
        let k = s / len;
        Ok(Self::new(c, axis[0] * k, axis[1] * k, axis[2] * k))
    }

    /// Vector part `(x, y, z)`.
    #[inline]
    pub const fn vector(self) -> [f64; 3] {
        [self.x, self.y, self.z]
    }

    #[inline]
    pub fn is_finite(self) -> bool {
        self.w.is_finite() && self.x.is_finite() && self.y.is_finite() && self.z.is_finite()
    }

    #[inline]
    pub fn dot(self, other: Self) -> f64 {
        self.w * other.w + self.x * other.x + self.y * other.y + self.z * other.z
    }

    #[inline]
    pub fn norm(self) -> f64 {
        self.dot(self).sqrt()
    }

    #[inline]
    pub fn conjugate(self) -> Self {
        Self::new(self.w, -self.x, -self.y, -self.z)
    }

    #[inline]
    pub fn scale(self, s: f64) -> Self {
        Self::new(self.w * s, self.x * s, self.y * s, self.z * s)
    }

    /// Hamilton product `self · rhs`.
    #[inline]
    fn product(self, rhs: Self) -> Self {
        Self::new(
            self.w * rhs.w - self.x * rhs.x - self.y * rhs.y - self.z * rhs.z,
            self.w * rhs.x + self.x * rhs.w + self.y * rhs.z - self.z * rhs.y,
            self.w * rhs.y - self.x * rhs.z + self.y * rhs.w + self.z * rhs.x,
            self.w * rhs.z + self.x * rhs.y - self.y * rhs.x + self.z * rhs.w,
        )
    }

    /// Hamilton product `self · rhs` (rotation `rhs` applied first).
    #[allow(clippy::should_implement_trait)]
    #[inline]
    pub fn mul(self, rhs: Self) -> Self {
        self.product(rhs)
    }

    /// Unit quaternion in the same direction.
    pub fn normalize(self) -> Result<Self, DqError> {
        if !self.is_finite() {
            return Err(DqError::NonFinite);
        }
        let n = self.norm();
        if !n.is_finite() {
            return Err(DqError::NonFinite);
        }
        if n < NORM_EPSILON {
            return Err(DqError::ZeroNorm);
        }
        Ok(self.scale(1.0 / n))
    }

    /// Rotates `v` by this quaternion, which is assumed to be unit length.
    #[inline]
    pub fn rotate_vector(self, v: [f64; 3]) -> [f64; 3] {
        let u = self.vector();
        let t = cross(u, v);
        let t = [2.0 * t[0], 2.0 * t[1], 2.0 * t[2]];
        let ut = cross(u, t);
        [
            v[0] + self.w * t[0] + ut[0],
            v[1] + self.w * t[1] + ut[1],
            v[2] + self.w * t[2] + ut[2],
        ]
    }

    /// Row-major 3x3 rotation matrix `r[row][col]` of a unit quaternion.
    fn to_rotation_rows(self) -> [[f64; 3]; 3] {
        let Self { w, x, y, z } = self;
        [
            [
                1.0 - 2.0 * (y * y + z * z),
                2.0 * (x * y - w * z),
                2.0 * (x * z + w * y),
            ],
            [
                2.0 * (x * y + w * z),
                1.0 - 2.0 * (x * x + z * z),
                2.0 * (y * z - w * x),
            ],
            [
                2.0 * (x * z - w * y),
                2.0 * (y * z + w * x),
                1.0 - 2.0 * (x * x + y * y),
            ],
        ]
    }

    /// Quaternion from an orthonormal, right-handed row-major rotation matrix (Shepperd's method).
    fn from_rotation_rows(r: [[f64; 3]; 3]) -> Self {
        let trace = r[0][0] + r[1][1] + r[2][2];
        if trace > 0.0 {
            let s = (trace + 1.0).sqrt() * 2.0;
            Self::new(
                0.25 * s,
                (r[2][1] - r[1][2]) / s,
                (r[0][2] - r[2][0]) / s,
                (r[1][0] - r[0][1]) / s,
            )
        } else if r[0][0] > r[1][1] && r[0][0] > r[2][2] {
            let s = (1.0 + r[0][0] - r[1][1] - r[2][2]).sqrt() * 2.0;
            Self::new(
                (r[2][1] - r[1][2]) / s,
                0.25 * s,
                (r[0][1] + r[1][0]) / s,
                (r[0][2] + r[2][0]) / s,
            )
        } else if r[1][1] > r[2][2] {
            let s = (1.0 + r[1][1] - r[0][0] - r[2][2]).sqrt() * 2.0;
            Self::new(
                (r[0][2] - r[2][0]) / s,
                (r[0][1] + r[1][0]) / s,
                0.25 * s,
                (r[1][2] + r[2][1]) / s,
            )
        } else {
            let s = (1.0 + r[2][2] - r[0][0] - r[1][1]).sqrt() * 2.0;
            Self::new(
                (r[1][0] - r[0][1]) / s,
                (r[0][2] + r[2][0]) / s,
                (r[1][2] + r[2][1]) / s,
                0.25 * s,
            )
        }
    }
}

impl Mul for Quat {
    type Output = Self;
    #[inline]
    fn mul(self, rhs: Self) -> Self {
        self.product(rhs)
    }
}

impl Add for Quat {
    type Output = Self;
    #[inline]
    fn add(self, rhs: Self) -> Self {
        Self::new(
            self.w + rhs.w,
            self.x + rhs.x,
            self.y + rhs.y,
            self.z + rhs.z,
        )
    }
}

impl Sub for Quat {
    type Output = Self;
    #[inline]
    fn sub(self, rhs: Self) -> Self {
        Self::new(
            self.w - rhs.w,
            self.x - rhs.x,
            self.y - rhs.y,
            self.z - rhs.z,
        )
    }
}

impl Neg for Quat {
    type Output = Self;
    #[inline]
    fn neg(self) -> Self {
        Self::new(-self.w, -self.x, -self.y, -self.z)
    }
}

/// Dual quaternion `real + ε·dual`. Unit dual quaternions represent rigid transforms.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DualQuat {
    pub real: Quat,
    pub dual: Quat,
}

impl DualQuat {
    pub const IDENTITY: Self = Self {
        real: Quat::IDENTITY,
        dual: Quat::ZERO,
    };

    #[inline]
    pub const fn new(real: Quat, dual: Quat) -> Self {
        Self { real, dual }
    }

    #[inline]
    pub const fn identity() -> Self {
        Self::IDENTITY
    }

    /// Rigid transform "rotate by `q`, then translate by `t`". `q` is normalized.
    pub fn from_rotation_translation(q: Quat, t: [f64; 3]) -> Result<Self, DqError> {
        if !finite3(t) {
            return Err(DqError::NonFinite);
        }
        let real = q.normalize()?;
        // Halve before the product so translations near `f64::MAX` do not overflow needlessly.
        let half_t = [0.5 * t[0], 0.5 * t[1], 0.5 * t[2]];
        let dual = Quat::from_vector(half_t).product(real);
        if !dual.is_finite() {
            return Err(DqError::NonFinite);
        }
        Ok(Self { real, dual })
    }

    /// Pure translation.
    pub fn from_translation(t: [f64; 3]) -> Result<Self, DqError> {
        Self::from_rotation_translation(Quat::IDENTITY, t)
    }

    /// Converts a column-major rigid 4x4 matrix (`m[column][row]`).
    ///
    /// Fails with [`DqError::NotRigid`] when the upper 3x3 is not orthonormal with determinant
    /// `+1` or the bottom row is not `[0, 0, 0, 1]` (within [`RIGID_TOLERANCE`]).
    pub fn from_mat4(m: &[[f64; 4]; 4]) -> Result<Self, DqError> {
        if m.iter().flatten().any(|v| !v.is_finite()) {
            return Err(DqError::NonFinite);
        }
        let bottom = [m[0][3], m[1][3], m[2][3], m[3][3] - 1.0];
        if bottom.iter().any(|v| v.abs() > RIGID_TOLERANCE) {
            return Err(DqError::NotRigid);
        }
        let cols = [
            [m[0][0], m[0][1], m[0][2]],
            [m[1][0], m[1][1], m[1][2]],
            [m[2][0], m[2][1], m[2][2]],
        ];
        for i in 0..3 {
            for j in i..3 {
                let expected = if i == j { 1.0 } else { 0.0 };
                if (dot3(cols[i], cols[j]) - expected).abs() > RIGID_TOLERANCE {
                    return Err(DqError::NotRigid);
                }
            }
        }
        if (dot3(cross(cols[0], cols[1]), cols[2]) - 1.0).abs() > RIGID_TOLERANCE {
            return Err(DqError::NotRigid);
        }
        let rows = [
            [cols[0][0], cols[1][0], cols[2][0]],
            [cols[0][1], cols[1][1], cols[2][1]],
            [cols[0][2], cols[1][2], cols[2][2]],
        ];
        let q = Quat::from_rotation_rows(rows);
        Self::from_rotation_translation(q, [m[3][0], m[3][1], m[3][2]])
    }

    #[inline]
    pub fn is_finite(self) -> bool {
        self.real.is_finite() && self.dual.is_finite()
    }

    /// Composition `self · rhs` (matching the matrix product: `rhs` is applied first).
    #[inline]
    fn product(self, rhs: Self) -> Self {
        Self {
            real: self.real.product(rhs.real),
            dual: self.real.product(rhs.dual) + self.dual.product(rhs.real),
        }
    }

    /// Composition `self · rhs` (matching the matrix product: `rhs` is applied first).
    #[allow(clippy::should_implement_trait)]
    #[inline]
    pub fn mul(self, rhs: Self) -> Self {
        self.product(rhs)
    }

    /// Quaternion conjugate of both parts. For unit dual quaternions this is the inverse.
    #[inline]
    pub fn conjugate(self) -> Self {
        Self {
            real: self.real.conjugate(),
            dual: self.dual.conjugate(),
        }
    }

    /// Multiplicative inverse (`self · inverse = identity`); valid for non-unit inputs too.
    pub fn inverse(self) -> Result<Self, DqError> {
        if !self.is_finite() {
            return Err(DqError::NonFinite);
        }
        let n2 = self.real.dot(self.real);
        if !n2.is_finite() {
            return Err(DqError::NonFinite);
        }
        if n2 < NORM_EPSILON * NORM_EPSILON {
            return Err(DqError::ZeroNorm);
        }
        let real_inv = self.real.conjugate().scale(1.0 / n2);
        let dual_inv = -real_inv.product(self.dual).product(real_inv);
        let out = Self {
            real: real_inv,
            dual: dual_inv,
        };
        if !out.is_finite() {
            return Err(DqError::NonFinite);
        }
        Ok(out)
    }

    /// Unit dual quaternion: unit real part and dual part orthogonal to it. Idempotent.
    pub fn normalize(self) -> Result<Self, DqError> {
        if !self.is_finite() {
            return Err(DqError::NonFinite);
        }
        let n = self.real.norm();
        if !n.is_finite() {
            return Err(DqError::NonFinite);
        }
        if n < NORM_EPSILON {
            return Err(DqError::ZeroNorm);
        }
        let inv = 1.0 / n;
        let real = self.real.scale(inv);
        let dual = self.dual.scale(inv);
        let dual = dual - real.scale(real.dot(dual));
        let out = Self { real, dual };
        if out.is_finite() {
            Ok(out)
        } else {
            Err(DqError::NonFinite)
        }
    }

    /// 8-component dot product.
    #[inline]
    pub fn dot(self, other: Self) -> f64 {
        self.real.dot(other.real) + self.dual.dot(other.dual)
    }

    #[inline]
    fn scale(self, s: f64) -> Self {
        Self {
            real: self.real.scale(s),
            dual: self.dual.scale(s),
        }
    }

    #[inline]
    fn add(self, other: Self) -> Self {
        Self {
            real: self.real + other.real,
            dual: self.dual + other.dual,
        }
    }

    /// Translation of a unit dual quaternion.
    #[inline]
    pub fn translation(self) -> [f64; 3] {
        let t = self.dual.product(self.real.conjugate()).vector();
        [2.0 * t[0], 2.0 * t[1], 2.0 * t[2]]
    }

    /// `(rotation, translation)` of a unit dual quaternion.
    #[inline]
    pub fn to_rotation_translation(self) -> (Quat, [f64; 3]) {
        (self.real, self.translation())
    }

    /// Applies the rigid transform to a point. Assumes a unit dual quaternion.
    #[inline]
    pub fn transform_point(self, p: [f64; 3]) -> [f64; 3] {
        let r = self.real.rotate_vector(p);
        let t = self.translation();
        [r[0] + t[0], r[1] + t[1], r[2] + t[2]]
    }

    /// Applies only the rotation to a direction vector. Assumes a unit dual quaternion.
    #[inline]
    pub fn transform_vector(self, v: [f64; 3]) -> [f64; 3] {
        self.real.rotate_vector(v)
    }

    /// Column-major 4x4 matrix (`m[column][row]`). Assumes a unit dual quaternion.
    pub fn to_mat4(self) -> [[f64; 4]; 4] {
        let r = self.real.to_rotation_rows();
        let t = self.translation();
        [
            [r[0][0], r[1][0], r[2][0], 0.0],
            [r[0][1], r[1][1], r[2][1], 0.0],
            [r[0][2], r[1][2], r[2][2], 0.0],
            [t[0], t[1], t[2], 1.0],
        ]
    }

    /// Raises a unit dual quaternion with `real.w >= 0` to the power `t` along its screw.
    fn screw_pow(self, t: f64) -> Result<Self, DqError> {
        let w = self.real.w;
        let v = self.real.vector();
        let s = dot3(v, v).sqrt();
        if s < SCREW_ANGLE_EPSILON {
            // Pure translation (rotation angle ~0): interpolate the translation linearly.
            let trans = self.translation();
            let real = Quat::IDENTITY.scale(1.0 - t) + self.real.scale(t);
            return Self::from_rotation_translation(
                real,
                [t * trans[0], t * trans[1], t * trans[2]],
            );
        }
        // Screw parameters: angle θ = 2·half, pitch d, axis l, moment m.
        let half = s.atan2(w);
        let l = [v[0] / s, v[1] / s, v[2] / s];
        let pitch = -2.0 * self.dual.w / s;
        let dv = self.dual.vector();
        let k = 0.5 * pitch * w;
        let moment = [
            (dv[0] - k * l[0]) / s,
            (dv[1] - k * l[1]) / s,
            (dv[2] - k * l[2]) / s,
        ];
        let half_t = half * t;
        let pitch_t = pitch * t;
        let (sn, cs) = half_t.sin_cos();
        let h = 0.5 * pitch_t * cs;
        let real = Quat::new(cs, sn * l[0], sn * l[1], sn * l[2]);
        let dual = Quat::new(
            -0.5 * pitch_t * sn,
            sn * moment[0] + h * l[0],
            sn * moment[1] + h * l[1],
            sn * moment[2] + h * l[2],
        );
        Self { real, dual }.normalize()
    }
}

impl Mul for DualQuat {
    type Output = Self;
    #[inline]
    fn mul(self, rhs: Self) -> Self {
        self.product(rhs)
    }
}

impl Neg for DualQuat {
    type Output = Self;
    #[inline]
    fn neg(self) -> Self {
        Self {
            real: -self.real,
            dual: -self.dual,
        }
    }
}

/// Screw linear interpolation from `a` (t = 0) to `b` (t = 1) at constant linear and angular
/// speed along the screw axis, taking the shortest path (`b` is negated when
/// `a.real · b.real < 0`).
///
/// Inputs are normalized first. At `t == 0` the normalized `a` is returned exactly; at
/// `t == 1` the normalized, hemisphere-aligned `b`. Values of `t` outside `[0, 1]` extrapolate.
pub fn sclerp(a: DualQuat, b: DualQuat, t: f64) -> Result<DualQuat, DqError> {
    if !t.is_finite() {
        return Err(DqError::NonFinite);
    }
    let a = a.normalize()?;
    let mut b = b.normalize()?;
    if a.real.dot(b.real) < 0.0 {
        b = -b;
    }
    if t == 0.0 {
        return Ok(a);
    }
    if t == 1.0 {
        return Ok(b);
    }
    let diff = a.conjugate().product(b).normalize()?;
    let step = diff.screw_pow(t)?;
    a.product(step).normalize()
}

/// Dual-quaternion linear blending: normalizes each entry, aligns it to the hemisphere of the
/// first entry's real part, sums the weighted entries and normalizes the result.
///
/// Weights must be finite and non-negative with a positive sum.
pub fn dlb(weights: &[(DualQuat, f64)]) -> Result<DualQuat, DqError> {
    let Some(&(first, _)) = weights.first() else {
        return Err(DqError::EmptyBlend);
    };
    let mut sum = 0.0;
    for (index, &(_, w)) in weights.iter().enumerate() {
        if !w.is_finite() || w < 0.0 {
            return Err(DqError::InvalidWeight { index });
        }
        sum += w;
    }
    if sum <= 0.0 || !sum.is_finite() {
        return Err(DqError::WeightSumNotPositive { vertex: None });
    }
    let pivot = first.normalize()?.real;
    let mut acc = DualQuat::new(Quat::ZERO, Quat::ZERO);
    for &(dq, w) in weights {
        let q = dq.normalize()?;
        let sign = if q.real.dot(pivot) < 0.0 { -1.0 } else { 1.0 };
        acc = acc.add(q.scale(sign * w / sum));
    }
    acc.normalize()
}

/// DLB skinning: `out[i]` is `rest[i]` transformed by the dual-quaternion blend of its (up to
/// four) joint influences. Weights are renormalized to sum to one.
///
/// All inputs are validated before anything is written, so `out` is untouched on error.
/// Every influence index is range-checked, including zero-weight slots.
pub fn skin_vertices(
    rest: &[[f64; 3]],
    joints: &[DualQuat],
    influences: &[[(u16, f32); 4]],
    out: &mut [[f64; 3]],
) -> Result<(), DqError> {
    if rest.len() != influences.len() || rest.len() != out.len() {
        return Err(DqError::LengthMismatch {
            rest: rest.len(),
            influences: influences.len(),
            out: out.len(),
        });
    }
    let mut unit_joints = Vec::with_capacity(joints.len());
    for (joint, dq) in joints.iter().enumerate() {
        unit_joints.push(
            dq.normalize()
                .map_err(|_| DqError::InvalidJoint { joint })?,
        );
    }
    for (vertex, (p, infl)) in rest.iter().zip(influences).enumerate() {
        if !finite3(*p) {
            return Err(DqError::InvalidVertex { vertex });
        }
        let mut sum = 0.0_f64;
        for (index, &(joint, w)) in infl.iter().enumerate() {
            if usize::from(joint) >= unit_joints.len() {
                return Err(DqError::JointIndexOutOfRange {
                    vertex,
                    joint,
                    joint_count: unit_joints.len(),
                });
            }
            if !w.is_finite() || w < 0.0 {
                return Err(DqError::InvalidWeight { index });
            }
            sum += f64::from(w);
        }
        if sum <= 0.0 {
            return Err(DqError::WeightSumNotPositive {
                vertex: Some(vertex),
            });
        }
    }
    // Blend and transform every vertex before writing, so a late failure leaves `out` untouched.
    let mut skinned = Vec::with_capacity(rest.len());
    for (p, infl) in rest.iter().zip(influences) {
        let sum: f64 = infl.iter().map(|&(_, w)| f64::from(w)).sum();
        let mut pivot: Option<Quat> = None;
        let mut acc = DualQuat::new(Quat::ZERO, Quat::ZERO);
        for &(joint, w) in infl {
            if w == 0.0 {
                continue;
            }
            let q = unit_joints[usize::from(joint)];
            let pivot_real = *pivot.get_or_insert(q.real);
            let sign = if q.real.dot(pivot_real) < 0.0 {
                -1.0
            } else {
                1.0
            };
            acc = acc.add(q.scale(sign * f64::from(w) / sum));
        }
        let blended = acc.normalize()?;
        skinned.push(blended.transform_point(*p));
    }
    out.copy_from_slice(&skinned);
    Ok(())
}
