#![forbid(unsafe_code)]

pub mod body;
pub mod broadphase;
pub mod contact;
pub mod epa;
pub mod gjk;
pub mod joints;
pub mod rapier_backend;
pub mod replay;
pub mod settings;
pub mod step;

pub use rapier_backend::{RapierRigidWorld, RigidBackend};

use std::fmt;
use std::ops::{
    Add, AddAssign, Div, Index, IndexMut, Mul, MulAssign, Neg, Sub, SubAssign,
};

#[derive(Debug)]
pub enum PhysicsError {
    EmptyInput,
    MalformedSyntax { line: usize, detail: String },
    DuplicateKey { key: String },
    MissingSetting { key: String },
    UnknownSetting { key: String },
    UnknownVersion(u64),
    OutOfBand { field: String, detail: String },
    NonFinite { context: String },
    ResourceLimit { context: String },
    UnsafePath { path: String, reason: String },
    AmbiguousRoot { detail: String },
    StaleHandle { id: u64 },
    InvalidBody { detail: String },
    GjkNonConvergence { iterations: usize },
    EpaFailure { detail: String },
    ReplayMismatch {
        step: u64,
        byte_offset: u64,
        detail: String,
    },
    ProcessFailure { detail: String },
    Io {
        path: String,
        source: std::io::Error,
    },
}

impl fmt::Display for PhysicsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyInput => write!(f, "empty input"),
            Self::MalformedSyntax { line, detail } => {
                write!(f, "malformed syntax at line {line}: {detail}")
            }
            Self::DuplicateKey { key } => write!(f, "duplicate key '{key}'"),
            Self::MissingSetting { key } => write!(f, "missing required setting '{key}'"),
            Self::UnknownSetting { key } => write!(f, "unknown setting '{key}'"),
            Self::UnknownVersion(v) => write!(f, "unknown schema/stream version {v}"),
            Self::OutOfBand { field, detail } => {
                write!(f, "out-of-band value for '{field}': {detail}")
            }
            Self::NonFinite { context } => write!(f, "non-finite value in {context}"),
            Self::ResourceLimit { context } => write!(f, "resource limit exceeded: {context}"),
            Self::UnsafePath { path, reason } => write!(f, "unsafe path '{path}': {reason}"),
            Self::AmbiguousRoot { detail } => write!(f, "ambiguous/missing root: {detail}"),
            Self::StaleHandle { id } => write!(f, "stale handle id 0x{id:016x}"),
            Self::InvalidBody { detail } => write!(f, "invalid body: {detail}"),
            Self::GjkNonConvergence { iterations } => {
                write!(f, "GJK did not converge within {iterations} iterations")
            }
            Self::EpaFailure { detail } => write!(f, "EPA failure: {detail}"),
            Self::ReplayMismatch {
                step,
                byte_offset,
                detail,
            } => write!(
                f,
                "replay mismatch at step {step} byte {byte_offset}: {detail}"
            ),
            Self::ProcessFailure { detail } => write!(f, "process failure: {detail}"),
            Self::Io { path, source } => write!(f, "I/O error for '{path}': {source}"),
        }
    }
}

impl std::error::Error for PhysicsError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

/// Convert a finite `f64` to canonical IEEE-754 little-endian bit representation,
/// rejecting `NaN` and `±Inf` and normalizing `-0.0` to `+0.0`.
pub fn canonical_f64_bits(v: f64) -> Result<u64, PhysicsError> {
    if !v.is_finite() {
        return Err(PhysicsError::NonFinite {
            context: "canonical_f64_bits".to_string(),
        });
    }
    if v == 0.0 {
        Ok(0.0_f64.to_bits())
    } else {
        Ok(v.to_bits())
    }
}

pub fn validate_finite_f64(v: f64, context: &str) -> Result<f64, PhysicsError> {
    if !v.is_finite() {
        return Err(PhysicsError::NonFinite {
            context: context.to_string(),
        });
    }
    Ok(if v == 0.0 { 0.0 } else { v })
}

pub fn validate_non_subnormal_f64(v: f64, context: &str) -> Result<f64, PhysicsError> {
    if !v.is_finite() {
        return Err(PhysicsError::NonFinite {
            context: context.to_string(),
        });
    }
    if v != 0.0 && v.abs() < f64::MIN_POSITIVE {
        return Err(PhysicsError::OutOfBand {
            field: context.to_string(),
            detail: format!("unsupported subnormal value {v:e}"),
        });
    }
    Ok(if v == 0.0 { 0.0 } else { v })
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Vec3 {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

impl Vec3 {
    pub const ZERO: Self = Self {
        x: 0.0,
        y: 0.0,
        z: 0.0,
    };
    pub const ONE: Self = Self {
        x: 1.0,
        y: 1.0,
        z: 1.0,
    };
    pub const X: Self = Self {
        x: 1.0,
        y: 0.0,
        z: 0.0,
    };
    pub const Y: Self = Self {
        x: 0.0,
        y: 1.0,
        z: 0.0,
    };
    pub const Z: Self = Self {
        x: 0.0,
        y: 0.0,
        z: 1.0,
    };

    #[inline]
    pub const fn new(x: f64, y: f64, z: f64) -> Self {
        Self { x, y, z }
    }

    #[inline]
    pub const fn splat(v: f64) -> Self {
        Self { x: v, y: v, z: v }
    }

    #[inline]
    pub fn dot(self, rhs: Self) -> f64 {
        self.x * rhs.x + self.y * rhs.y + self.z * rhs.z
    }

    #[inline]
    pub fn cross(self, rhs: Self) -> Self {
        Self {
            x: self.y * rhs.z - self.z * rhs.y,
            y: self.z * rhs.x - self.x * rhs.z,
            z: self.x * rhs.y - self.y * rhs.x,
        }
    }

    #[inline]
    pub fn norm_sq(self) -> f64 {
        self.dot(self)
    }

    #[inline]
    pub fn norm(self) -> f64 {
        self.norm_sq().sqrt()
    }

    #[inline]
    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite() && self.z.is_finite()
    }

    #[inline]
    pub fn abs(self) -> Self {
        Self {
            x: self.x.abs(),
            y: self.y.abs(),
            z: self.z.abs(),
        }
    }

    #[inline]
    pub fn min(self, rhs: Self) -> Self {
        Self {
            x: self.x.min(rhs.x),
            y: self.y.min(rhs.y),
            z: self.z.min(rhs.z),
        }
    }

    #[inline]
    pub fn max(self, rhs: Self) -> Self {
        Self {
            x: self.x.max(rhs.x),
            y: self.y.max(rhs.y),
            z: self.z.max(rhs.z),
        }
    }

    #[inline]
    pub fn component_mul(self, rhs: Self) -> Self {
        Self {
            x: self.x * rhs.x,
            y: self.y * rhs.y,
            z: self.z * rhs.z,
        }
    }

    #[inline]
    pub fn try_normalized(self, min_norm: f64) -> Option<Self> {
        if !self.is_finite() {
            return None;
        }
        let n = self.norm();
        if !n.is_finite() || n <= min_norm {
            None
        } else {
            let inv = 1.0 / n;
            Some(self * inv)
        }
    }

    #[inline]
    pub fn normalized_or_zero(self) -> Self {
        self.try_normalized(1e-15).unwrap_or(Self::ZERO)
    }

    #[inline]
    pub fn max_abs_component(self) -> f64 {
        self.x.abs().max(self.y.abs()).max(self.z.abs())
    }

    #[inline]
    pub fn to_array(self) -> [f64; 3] {
        [self.x, self.y, self.z]
    }
}

impl Add for Vec3 {
    type Output = Self;
    #[inline]
    fn add(self, rhs: Self) -> Self {
        Self::new(self.x + rhs.x, self.y + rhs.y, self.z + rhs.z)
    }
}

impl AddAssign for Vec3 {
    #[inline]
    fn add_assign(&mut self, rhs: Self) {
        self.x += rhs.x;
        self.y += rhs.y;
        self.z += rhs.z;
    }
}

impl Sub for Vec3 {
    type Output = Self;
    #[inline]
    fn sub(self, rhs: Self) -> Self {
        Self::new(self.x - rhs.x, self.y - rhs.y, self.z - rhs.z)
    }
}

impl SubAssign for Vec3 {
    #[inline]
    fn sub_assign(&mut self, rhs: Self) {
        self.x -= rhs.x;
        self.y -= rhs.y;
        self.z -= rhs.z;
    }
}

impl Mul<f64> for Vec3 {
    type Output = Self;
    #[inline]
    fn mul(self, rhs: f64) -> Self {
        Self::new(self.x * rhs, self.y * rhs, self.z * rhs)
    }
}

impl Mul<Vec3> for f64 {
    type Output = Vec3;
    #[inline]
    fn mul(self, rhs: Vec3) -> Vec3 {
        Vec3::new(self * rhs.x, self * rhs.y, self * rhs.z)
    }
}

impl MulAssign<f64> for Vec3 {
    #[inline]
    fn mul_assign(&mut self, rhs: f64) {
        self.x *= rhs;
        self.y *= rhs;
        self.z *= rhs;
    }
}

impl Div<f64> for Vec3 {
    type Output = Self;
    #[inline]
    fn div(self, rhs: f64) -> Self {
        Self::new(self.x / rhs, self.y / rhs, self.z / rhs)
    }
}

impl Neg for Vec3 {
    type Output = Self;
    #[inline]
    fn neg(self) -> Self {
        Self::new(-self.x, -self.y, -self.z)
    }
}

impl Index<usize> for Vec3 {
    type Output = f64;
    #[inline]
    fn index(&self, idx: usize) -> &f64 {
        match idx {
            0 => &self.x,
            1 => &self.y,
            2 => &self.z,
            _ => panic!("Vec3 index out of bounds: {idx}"),
        }
    }
}

impl IndexMut<usize> for Vec3 {
    #[inline]
    fn index_mut(&mut self, idx: usize) -> &mut f64 {
        match idx {
            0 => &mut self.x,
            1 => &mut self.y,
            2 => &mut self.z,
            _ => panic!("Vec3 index out of bounds: {idx}"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Quat {
    pub w: f64,
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

impl Default for Quat {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Quat {
    pub const IDENTITY: Self = Self {
        w: 1.0,
        x: 0.0,
        y: 0.0,
        z: 0.0,
    };

    #[inline]
    pub const fn new(w: f64, x: f64, y: f64, z: f64) -> Self {
        Self { w, x, y, z }
    }

    #[inline]
    pub fn is_finite(self) -> bool {
        self.w.is_finite() && self.x.is_finite() && self.y.is_finite() && self.z.is_finite()
    }

    #[inline]
    pub fn norm_sq(self) -> f64 {
        self.w * self.w + self.x * self.x + self.y * self.y + self.z * self.z
    }

    #[inline]
    pub fn norm(self) -> f64 {
        self.norm_sq().sqrt()
    }

    pub fn try_normalized(self, context: &str) -> Result<Self, PhysicsError> {
        if !self.is_finite() {
            return Err(PhysicsError::NonFinite {
                context: context.to_string(),
            });
        }
        let n = self.norm();
        if !n.is_finite() || !(1e-6..=1e6).contains(&n) {
            return Err(PhysicsError::InvalidBody {
                detail: format!("{context}: quaternion norm {n:e} outside [1e-6, 1e6]"),
            });
        }
        let inv = 1.0 / n;
        let q = Self::new(self.w * inv, self.x * inv, self.y * inv, self.z * inv);
        if !q.is_finite() {
            return Err(PhysicsError::NonFinite {
                context: context.to_string(),
            });
        }
        Ok(q)
    }

    #[inline]
    pub fn conjugate(self) -> Self {
        Self::new(self.w, -self.x, -self.y, -self.z)
    }

    #[inline]
    pub fn mul_quat(self, rhs: Self) -> Self {
        Self {
            w: self.w * rhs.w - self.x * rhs.x - self.y * rhs.y - self.z * rhs.z,
            x: self.w * rhs.x + self.x * rhs.w + self.y * rhs.z - self.z * rhs.y,
            y: self.w * rhs.y - self.x * rhs.z + self.y * rhs.w + self.z * rhs.x,
            z: self.w * rhs.z + self.x * rhs.y - self.y * rhs.x + self.z * rhs.w,
        }
    }

    #[inline]
    pub fn rotate_vec3(self, v: Vec3) -> Vec3 {
        let qv = Vec3::new(self.x, self.y, self.z);
        let t = qv.cross(v) * 2.0;
        v + t * self.w + qv.cross(t)
    }

    #[inline]
    pub fn inv_rotate_vec3(self, v: Vec3) -> Vec3 {
        self.conjugate().rotate_vec3(v)
    }

    #[inline]
    pub fn to_mat3(self) -> Mat3 {
        Mat3::from_quat(self)
    }

    #[inline]
    pub fn integrate_angular_velocity(self, omega: Vec3, dt: f64) -> Result<Self, PhysicsError> {
        let dq = Self::new(0.0, omega.x, omega.y, omega.z).mul_quat(self);
        let half_dt = 0.5 * dt;
        let next = Self::new(
            self.w + half_dt * dq.w,
            self.x + half_dt * dq.x,
            self.y + half_dt * dq.y,
            self.z + half_dt * dq.z,
        );
        next.try_normalized("integrate_angular_velocity")
    }

    #[inline]
    pub fn to_array(self) -> [f64; 4] {
        [self.w, self.x, self.y, self.z]
    }
}

impl Mul<Quat> for Quat {
    type Output = Self;
    #[inline]
    fn mul(self, rhs: Self) -> Self {
        self.mul_quat(rhs)
    }
}

impl Mul<Vec3> for Quat {
    type Output = Vec3;
    #[inline]
    fn mul(self, rhs: Vec3) -> Vec3 {
        self.rotate_vec3(rhs)
    }
}

/// Column-major 3x3 matrix (`cols[0]`, `cols[1]`, `cols[2]`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Mat3 {
    pub cols: [Vec3; 3],
}

impl Default for Mat3 {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Mat3 {
    pub const ZERO: Self = Self {
        cols: [Vec3::ZERO, Vec3::ZERO, Vec3::ZERO],
    };
    pub const IDENTITY: Self = Self {
        cols: [Vec3::X, Vec3::Y, Vec3::Z],
    };

    #[inline]
    pub const fn from_cols(c0: Vec3, c1: Vec3, c2: Vec3) -> Self {
        Self { cols: [c0, c1, c2] }
    }

    #[inline]
    pub const fn from_rows(r0: Vec3, r1: Vec3, r2: Vec3) -> Self {
        Self {
            cols: [
                Vec3::new(r0.x, r1.x, r2.x),
                Vec3::new(r0.y, r1.y, r2.y),
                Vec3::new(r0.z, r1.z, r2.z),
            ],
        }
    }

    #[inline]
    pub const fn from_diagonal(d: Vec3) -> Self {
        Self {
            cols: [
                Vec3::new(d.x, 0.0, 0.0),
                Vec3::new(0.0, d.y, 0.0),
                Vec3::new(0.0, 0.0, d.z),
            ],
        }
    }

    #[inline]
    pub fn from_quat(q: Quat) -> Self {
        let xx = q.x * q.x;
        let yy = q.y * q.y;
        let zz = q.z * q.z;
        let xy = q.x * q.y;
        let xz = q.x * q.z;
        let yz = q.y * q.z;
        let wx = q.w * q.x;
        let wy = q.w * q.y;
        let wz = q.w * q.z;

        Self {
            cols: [
                Vec3::new(1.0 - 2.0 * (yy + zz), 2.0 * (xy + wz), 2.0 * (xz - wy)),
                Vec3::new(2.0 * (xy - wz), 1.0 - 2.0 * (xx + zz), 2.0 * (yz + wx)),
                Vec3::new(2.0 * (xz + wy), 2.0 * (yz - wx), 1.0 - 2.0 * (xx + yy)),
            ],
        }
    }

    #[inline]
    pub fn is_finite(self) -> bool {
        self.cols[0].is_finite() && self.cols[1].is_finite() && self.cols[2].is_finite()
    }

    #[inline]
    pub fn transpose(self) -> Self {
        Self::from_rows(self.cols[0], self.cols[1], self.cols[2])
    }

    #[inline]
    pub fn mul_vec3(self, v: Vec3) -> Vec3 {
        self.cols[0] * v.x + self.cols[1] * v.y + self.cols[2] * v.z
    }

    #[inline]
    pub fn mul_mat3(self, rhs: Self) -> Self {
        Self::from_cols(
            self.mul_vec3(rhs.cols[0]),
            self.mul_vec3(rhs.cols[1]),
            self.mul_vec3(rhs.cols[2]),
        )
    }

    #[inline]
    pub fn add_mat3(self, rhs: Self) -> Self {
        Self::from_cols(
            self.cols[0] + rhs.cols[0],
            self.cols[1] + rhs.cols[1],
            self.cols[2] + rhs.cols[2],
        )
    }

    #[inline]
    pub fn determinant(self) -> f64 {
        self.cols[0].dot(self.cols[1].cross(self.cols[2]))
    }

    pub fn try_inverse(self) -> Option<Self> {
        let c0 = self.cols[1].cross(self.cols[2]);
        let c1 = self.cols[2].cross(self.cols[0]);
        let c2 = self.cols[0].cross(self.cols[1]);
        let det = self.cols[0].dot(c0);
        if !det.is_finite() || det.abs() <= 1e-18 {
            return None;
        }
        let inv_det = 1.0 / det;
        let res = Self::from_rows(c0 * inv_det, c1 * inv_det, c2 * inv_det);
        if res.is_finite() { Some(res) } else { None }
    }
}

impl Mul<Vec3> for Mat3 {
    type Output = Vec3;
    #[inline]
    fn mul(self, rhs: Vec3) -> Vec3 {
        self.mul_vec3(rhs)
    }
}

impl Mul<Mat3> for Mat3 {
    type Output = Self;
    #[inline]
    fn mul(self, rhs: Self) -> Self {
        self.mul_mat3(rhs)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Aabb {
    pub min: Vec3,
    pub max: Vec3,
}

impl Aabb {
    #[inline]
    pub const fn new(min: Vec3, max: Vec3) -> Self {
        Self { min, max }
    }

    #[inline]
    pub fn from_center_half_extents(center: Vec3, half_extents: Vec3) -> Self {
        Self {
            min: center - half_extents,
            max: center + half_extents,
        }
    }

    #[inline]
    pub fn is_finite(self) -> bool {
        self.min.is_finite() && self.max.is_finite()
    }

    #[inline]
    pub fn is_valid(self) -> bool {
        self.is_finite()
            && self.min.x <= self.max.x
            && self.min.y <= self.max.y
            && self.min.z <= self.max.z
    }

    #[inline]
    pub fn overlaps(self, other: Self) -> bool {
        self.min.x <= other.max.x
            && self.max.x >= other.min.x
            && self.min.y <= other.max.y
            && self.max.y >= other.min.y
            && self.min.z <= other.max.z
            && self.max.z >= other.min.z
    }

    #[inline]
    pub fn expand(self, margin: f64) -> Self {
        let m = Vec3::splat(margin);
        Self {
            min: self.min - m,
            max: self.max + m,
        }
    }

    #[inline]
    pub fn merge(self, other: Self) -> Self {
        Self {
            min: self.min.min(other.min),
            max: self.max.max(other.max),
        }
    }

    #[inline]
    pub fn center(self) -> Vec3 {
        (self.min + self.max) * 0.5
    }

    #[inline]
    pub fn half_extents(self) -> Vec3 {
        (self.max - self.min) * 0.5
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Transform {
    pub position: Vec3,
    pub orientation: Quat,
}

impl Transform {
    pub const IDENTITY: Self = Self {
        position: Vec3::ZERO,
        orientation: Quat::IDENTITY,
    };

    #[inline]
    pub const fn new(position: Vec3, orientation: Quat) -> Self {
        Self {
            position,
            orientation,
        }
    }

    #[inline]
    pub fn is_finite(self) -> bool {
        self.position.is_finite() && self.orientation.is_finite()
    }

    #[inline]
    pub fn transform_point(self, local: Vec3) -> Vec3 {
        self.position + self.orientation.rotate_vec3(local)
    }

    #[inline]
    pub fn inv_transform_point(self, world: Vec3) -> Vec3 {
        self.orientation.inv_rotate_vec3(world - self.position)
    }

    #[inline]
    pub fn transform_dir(self, local_dir: Vec3) -> Vec3 {
        self.orientation.rotate_vec3(local_dir)
    }

    #[inline]
    pub fn inv_transform_dir(self, world_dir: Vec3) -> Vec3 {
        self.orientation.inv_rotate_vec3(world_dir)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_f64_bits_handles_signed_zero_and_non_finite() {
        assert_eq!(canonical_f64_bits(-0.0).unwrap(), 0);
        assert_eq!(canonical_f64_bits(0.0).unwrap(), 0);
        assert!(matches!(
            canonical_f64_bits(f64::NAN),
            Err(PhysicsError::NonFinite { .. })
        ));
        assert!(matches!(
            canonical_f64_bits(f64::INFINITY),
            Err(PhysicsError::NonFinite { .. })
        ));
    }

    #[test]
    fn quat_and_mat3_rotation_agree() {
        let q = Quat::new(0.8, 0.0, 0.0, 0.6)
            .try_normalized("test")
            .unwrap();
        let v = Vec3::new(1.0, 2.0, -3.0);
        let r_q = q.rotate_vec3(v);
        let r_m = q.to_mat3().mul_vec3(v);
        assert!((r_q - r_m).norm() < 1e-14);
        assert!((q.inv_rotate_vec3(r_q) - v).norm() < 1e-14);
    }
}
