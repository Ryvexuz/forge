//! TRS rigid/scaled transforms (`Transform`, `DTransform`), refusing shear.

use crate::mat::{DMat3, DMat4, Mat3, Mat4};
use crate::quat::{DQuat, Quat};
use crate::vec::{DVec3, Vec3};
use core::fmt;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TransformError {
    ZeroScale,
    ShearDetected,
    NonFinite,
    BottomRowInvalid,
}

impl fmt::Display for TransformError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZeroScale => write!(f, "transform has zero scale component"),
            Self::ShearDetected => write!(f, "matrix contains shear and cannot be represented as TRS"),
            Self::NonFinite => write!(f, "transform contains non-finite value"),
            Self::BottomRowInvalid => write!(f, "matrix bottom row must be [0, 0, 0, 1]"),
        }
    }
}

impl std::error::Error for TransformError {}

macro_rules! impl_transform {
    ($name:ident, $vec3:ident, $quat:ident, $mat3:ident, $mat4:ident, $scalar:ty, $scale_eps:expr, $shear_tol:expr, $row_tol:expr) => {
        #[derive(Debug, Clone, Copy, PartialEq)]
        pub struct $name {
            pub translation: $vec3,
            pub rotation: $quat,
            pub scale: $vec3,
        }

        impl Default for $name {
            fn default() -> Self {
                Self::IDENTITY
            }
        }

        impl $name {
            pub const IDENTITY: Self = Self {
                translation: $vec3::ZERO,
                rotation: $quat::IDENTITY,
                scale: $vec3::ONE,
            };

            #[inline]
            pub const fn new(translation: $vec3, rotation: $quat, scale: $vec3) -> Self {
                Self {
                    translation,
                    rotation,
                    scale,
                }
            }

            #[inline]
            pub fn transform_point(self, p: $vec3) -> $vec3 {
                let scaled = $vec3::new(p.x * self.scale.x, p.y * self.scale.y, p.z * self.scale.z);
                self.rotation.rotate_vec(scaled) + self.translation
            }

            #[inline]
            pub fn transform_vec(self, v: $vec3) -> $vec3 {
                let scaled = $vec3::new(v.x * self.scale.x, v.y * self.scale.y, v.z * self.scale.z);
                self.rotation.rotate_vec(scaled)
            }

            /// Compose `self * rhs` (apply `rhs` first, then `self`).
            /// Exact TRS composition holds when `self.scale` is uniform (or `rhs.rotation` is identity);
            /// for general non-uniform scales this falls back to matrix composition and rejects shear.
            pub fn try_compose(self, rhs: Self) -> Result<Self, TransformError> {
                let uniform_parent = (self.scale.x - self.scale.y).abs() <= $shear_tol
                    && (self.scale.y - self.scale.z).abs() <= $shear_tol;
                if uniform_parent {
                    let translation = self.transform_point(rhs.translation);
                    let rotation = (self.rotation * rhs.rotation).normalize();
                    let scale = $vec3::new(
                        self.scale.x * rhs.scale.x,
                        self.scale.y * rhs.scale.y,
                        self.scale.z * rhs.scale.z,
                    );
                    Ok(Self::new(translation, rotation, scale))
                } else {
                    Self::from_mat4(self.to_mat4() * rhs.to_mat4())
                }
            }

            /// Compute inverse TRS transform. Fails if any scale component is zero.
            pub fn try_inverse(self) -> Result<Self, TransformError> {
                if self.scale.x.abs() <= $scale_eps
                    || self.scale.y.abs() <= $scale_eps
                    || self.scale.z.abs() <= $scale_eps
                {
                    return Err(TransformError::ZeroScale);
                }
                let inv_scale = $vec3::new(1.0 / self.scale.x, 1.0 / self.scale.y, 1.0 / self.scale.z);
                let inv_rot = self.rotation.inverse().normalize();
                let uniform = (self.scale.x - self.scale.y).abs() <= $shear_tol
                    && (self.scale.y - self.scale.z).abs() <= $shear_tol;
                if uniform {
                    let rotated = inv_rot.rotate_vec(-self.translation);
                    let translation = $vec3::new(
                        rotated.x * inv_scale.x,
                        rotated.y * inv_scale.y,
                        rotated.z * inv_scale.z,
                    );
                    Ok(Self::new(translation, inv_rot, inv_scale))
                } else {
                    let mat_inv = self.to_mat4().inverse().ok_or(TransformError::ZeroScale)?;
                    Self::from_mat4(mat_inv)
                }
            }

            #[inline]
            pub fn to_mat4(self) -> $mat4 {
                let r = self.rotation.to_mat3();
                let m = $mat3::from_cols(
                    r.cols[0] * self.scale.x,
                    r.cols[1] * self.scale.y,
                    r.cols[2] * self.scale.z,
                );
                $mat4::from_mat3_translation(m, self.translation)
            }

            pub fn from_mat4(m: $mat4) -> Result<Self, TransformError> {
                for c in m.cols {
                    if !c.is_finite() {
                        return Err(TransformError::NonFinite);
                    }
                }
                if (m.cols[0].w).abs() > $row_tol
                    || (m.cols[1].w).abs() > $row_tol
                    || (m.cols[2].w).abs() > $row_tol
                    || (m.cols[3].w - 1.0).abs() > $row_tol
                {
                    return Err(TransformError::BottomRowInvalid);
                }

                let c0 = m.cols[0].truncate();
                let c1 = m.cols[1].truncate();
                let c2 = m.cols[2].truncate();
                let sx = c0.length();
                let sy = c1.length();
                let mut sz = c2.length();
                if sx <= $scale_eps || sy <= $scale_eps || sz <= $scale_eps {
                    return Err(TransformError::ZeroScale);
                }

                let u0 = c0 / sx;
                let mut u1 = c1 / sy;
                let mut u2 = c2 / sz;
                if u0.dot(u1.cross(u2)) < 0.0 {
                    sz = -sz;
                    u2 = -u2;
                }

                // Check orthogonality of normalized basis vectors (refuse shear).
                if u0.dot(u1).abs() > $shear_tol
                    || u1.dot(u2).abs() > $shear_tol
                    || u2.dot(u0).abs() > $shear_tol
                {
                    return Err(TransformError::ShearDetected);
                }

                // Re-orthonormalize minor numerical drift before converting to quaternion.
                u1 = (u1 - u0 * u0.dot(u1)).normalize();
                u2 = u0.cross(u1).normalize();
                let rot_mat = $mat3::from_cols(u0, u1, u2);
                let rotation = $quat::from_mat3(rot_mat);

                Ok(Self::new(
                    m.cols[3].truncate(),
                    rotation,
                    $vec3::new(sx, sy, sz),
                ))
            }

            #[inline]
            pub fn approx_eq(self, rhs: Self, eps: $scalar) -> bool {
                self.translation.approx_eq(rhs.translation, eps)
                    && self.scale.approx_eq(rhs.scale, eps)
                    && self.rotation.approx_eq_rotation(rhs.rotation, eps)
            }
        }
    };
}

impl_transform!(Transform, Vec3, Quat, Mat3, Mat4, f32, 1e-7_f32, 1e-4_f32, 1e-4_f32);
impl_transform!(DTransform, DVec3, DQuat, DMat3, DMat4, f64, 1e-12_f64, 1e-9_f64, 1e-9_f64);
