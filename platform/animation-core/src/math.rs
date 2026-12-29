//! 3D math primitives for skeletal animation backed by `foundation`.

use core::ops::{Deref, Mul};

use foundation::mat::{DMat3, DMat4};
use foundation::quat::DQuat;
use foundation::vec::DVec4;

use crate::AnimError;

pub use foundation::vec::DVec3 as Vec3;

/// Unit quaternion stored in `[x, y, z, w]` constructor order (matching glTF), backed by `DQuat`.
#[derive(Debug, Clone, Copy, PartialEq)]
#[repr(transparent)]
pub struct Quat(pub DQuat);

impl Deref for Quat {
    type Target = DQuat;
    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Quat {
    pub const IDENTITY: Self = Self(DQuat::IDENTITY);

    #[inline]
    pub const fn new(x: f64, y: f64, z: f64, w: f64) -> Self {
        Self(DQuat::new(w, x, y, z))
    }

    #[inline]
    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite() && self.z.is_finite() && self.w.is_finite()
    }

    #[inline]
    pub fn dot(self, other: Self) -> f64 {
        self.0.dot(other.0)
    }

    #[inline]
    pub fn length(self) -> f64 {
        self.0.norm()
    }

    #[inline]
    pub fn normalized(self) -> Self {
        self.0.try_normalize(1e-12).map_or(Self::IDENTITY, Self)
    }

    #[inline]
    pub fn conjugate(self) -> Self {
        Self(self.0.conjugate())
    }

    #[inline]
    pub fn negated(self) -> Self {
        Self(-self.0)
    }

    #[inline]
    pub fn mul_quat(self, rhs: Self) -> Self {
        Self(self.0 * rhs.0)
    }

    #[inline]
    pub fn rotate_vec3(self, v: Vec3) -> Vec3 {
        self.0.rotate_vec(v)
    }

    #[inline]
    pub fn from_axis_angle(axis: Vec3, angle_rad: f64) -> Self {
        let unit = axis.try_normalize(1e-12).unwrap_or(Vec3::Z);
        Self(DQuat::from_axis_angle(unit, angle_rad))
    }

    /// Returns the shortest rotation mapping unit direction `from` onto unit direction `to`.
    pub fn from_rotation_arc(from: Vec3, to: Vec3) -> Self {
        let a = from.try_normalize(1e-12).unwrap_or(Vec3::Y);
        let b = to.try_normalize(1e-12).unwrap_or(Vec3::Y);
        let d = a.dot(b);
        if d > 0.999_999_999 {
            return Self::IDENTITY;
        }
        if d < -0.999_999_999 {
            let ortho = if a.x.abs() < 0.9 { Vec3::X } else { Vec3::Y };
            let axis = a.cross(ortho).try_normalize(1e-12).unwrap_or(Vec3::Z);
            return Self::from_axis_angle(axis, std::f64::consts::PI);
        }
        let c = a.cross(b);
        Self::new(c.x, c.y, c.z, 1.0 + d).normalized()
    }

    /// Shortest-path spherical linear interpolation between normalized quaternions.
    #[inline]
    pub fn slerp(a: Self, b: Self, t: f64) -> Self {
        if t <= 0.0 {
            return a.normalized();
        }
        if t >= 1.0 {
            return b.normalized();
        }
        Self(a.normalized().0.slerp(b.normalized().0, t))
    }

    /// Unsigned geodesic angle between two unit orientations in `[0, pi]` radians.
    #[inline]
    pub fn angle_between(self, other: Self) -> f64 {
        self.normalized().0.angular_distance(other.normalized().0)
    }
}

impl Mul for Quat {
    type Output = Self;
    #[inline]
    fn mul(self, rhs: Self) -> Self {
        self.mul_quat(rhs)
    }
}

/// Column-major 4x4 affine/homogeneous transform matrix backed by `foundation::mat::DMat4`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Mat4 {
    pub cols: [[f64; 4]; 4],
}

impl Mat4 {
    pub const IDENTITY: Self = Self {
        cols: [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ],
    };

    #[inline]
    fn to_dmat4(self) -> DMat4 {
        DMat4::from_cols(
            DVec4::from_array(self.cols[0]),
            DVec4::from_array(self.cols[1]),
            DVec4::from_array(self.cols[2]),
            DVec4::from_array(self.cols[3]),
        )
    }

    #[inline]
    fn from_dmat4(m: DMat4) -> Self {
        Self {
            cols: [
                m.cols[0].to_array(),
                m.cols[1].to_array(),
                m.cols[2].to_array(),
                m.cols[3].to_array(),
            ],
        }
    }

    pub fn from_trs(t: Vec3, r: Quat, s: Vec3) -> Self {
        // As `DQuat::to_mat3` has it, which would normalize once more.
        let q = r.normalized();
        let [x2, y2, z2] = [q.x + q.x, q.y + q.y, q.z + q.z];
        let (xx, yy, zz) = (q.x * x2, q.y * y2, q.z * z2);
        let (xy, xz, yz) = (q.x * y2, q.x * z2, q.y * z2);
        let (wx, wy, wz) = (q.w * x2, q.w * y2, q.w * z2);
        Self {
            cols: [
                [
                    (1.0 - (yy + zz)) * s.x,
                    (xy + wz) * s.x,
                    (xz - wy) * s.x,
                    0.0,
                ],
                [
                    (xy - wz) * s.y,
                    (1.0 - (xx + zz)) * s.y,
                    (yz + wx) * s.y,
                    0.0,
                ],
                [
                    (xz + wy) * s.z,
                    (yz - wx) * s.z,
                    (1.0 - (xx + yy)) * s.z,
                    0.0,
                ],
                [t.x, t.y, t.z, 1.0],
            ],
        }
    }

    /// `self * rhs` for a matrix that only turns, scales and moves: its last row is `0 0 0 1`.
    #[inline]
    pub(crate) fn mul_affine(&self, rhs: &Self) -> Self {
        let [x, y, z, w] = &self.cols;
        Self {
            cols: rhs.cols.map(|by| {
                let mut out = [0.0; 4];
                for row in 0..3 {
                    out[row] = x[row] * by[0] + y[row] * by[1] + z[row] * by[2] + w[row] * by[3];
                }
                out[3] = by[3];
                out
            }),
        }
    }

    #[inline]
    pub fn mul_mat(self, rhs: Self) -> Self {
        Self::from_dmat4(self.to_dmat4() * rhs.to_dmat4())
    }

    #[inline]
    pub fn transform_point(self, p: Vec3) -> Vec3 {
        self.to_dmat4().mul_vec4(p.extend(1.0)).truncate()
    }

    #[inline]
    pub fn translation(self) -> Vec3 {
        Vec3::new(self.cols[3][0], self.cols[3][1], self.cols[3][2])
    }

    /// Extracts rotation quaternion assuming uniform/positive basis axes.
    pub fn to_rotation_quat(self) -> Quat {
        let c0 = Vec3::new(self.cols[0][0], self.cols[0][1], self.cols[0][2])
            .try_normalize(1e-12)
            .unwrap_or(Vec3::X);
        let c1 = Vec3::new(self.cols[1][0], self.cols[1][1], self.cols[1][2])
            .try_normalize(1e-12)
            .unwrap_or(Vec3::Y);
        let c2 = Vec3::new(self.cols[2][0], self.cols[2][1], self.cols[2][2])
            .try_normalize(1e-12)
            .unwrap_or(Vec3::Z);
        Quat(DQuat::from_mat3(DMat3::from_cols(c0, c1, c2)))
    }

    pub fn inverse(self) -> Result<Self, AnimError> {
        let dm = self.to_dmat4();
        if dm.determinant().abs() < 1e-14 {
            return Err(AnimError::InvalidInput("singular transform matrix".into()));
        }
        dm.inverse()
            .map(Self::from_dmat4)
            .ok_or_else(|| AnimError::InvalidInput("singular transform matrix".into()))
    }
}

impl Mul for Mat4 {
    type Output = Self;
    #[inline]
    fn mul(self, rhs: Self) -> Self {
        self.mul_mat(rhs)
    }
}

/// Decomposed local joint transform (translation, unit rotation, scale).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Transform {
    pub translation: Vec3,
    pub rotation: Quat,
    pub scale: Vec3,
}

impl Default for Transform {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Transform {
    pub const IDENTITY: Self = Self {
        translation: Vec3::ZERO,
        rotation: Quat::IDENTITY,
        scale: Vec3::ONE,
    };

    pub fn to_matrix(self) -> Mat4 {
        Mat4::from_trs(self.translation, self.rotation, self.scale)
    }

    pub fn lerp(self, other: Self, t: f64) -> Self {
        Self {
            translation: self.translation.lerp(other.translation, t),
            rotation: Quat::slerp(self.rotation, other.rotation, t),
            scale: self.scale.lerp(other.scale, t),
        }
    }
}
