//! TRS rigid/scaled transforms (`Transform`, `DTransform`), refusing shear.

use crate::mat::{DMat3, DMat4, DRowMat3, Mat3, Mat4, RowMat4};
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

            fn checked(self) -> Result<Self, TransformError> {
                if !self.translation.is_finite() || !self.rotation.norm_sq().is_finite() || !self.scale.is_finite() {
                    return Err(TransformError::NonFinite);
                }
                if self.scale.x.abs() <= $scale_eps
                    || self.scale.y.abs() <= $scale_eps
                    || self.scale.z.abs() <= $scale_eps
                {
                    return Err(TransformError::ZeroScale);
                }
                Ok(self)
            }

            // Only a scalar multiple of the identity commutes with every rotation.
            // An absolute tolerance here misclassifies small anisotropic scales.
            fn uniform_scale(self) -> bool {
                self.scale.x == self.scale.y && self.scale.y == self.scale.z
            }

            /// Compose self * rhs (apply rhs first). Reject any resulting shear.
            pub fn try_compose(self, rhs: Self) -> Result<Self, TransformError> {
                self.checked()?;
                rhs.checked()?;
                if self.uniform_scale() {
                    let translation = self.transform_point(rhs.translation);
                    let rotation = (self.rotation * rhs.rotation).normalize();
                    let scale = $vec3::new(
                        self.scale.x * rhs.scale.x,
                        self.scale.y * rhs.scale.y,
                        self.scale.z * rhs.scale.z,
                    );
                    Self::new(translation, rotation, scale).checked()
                } else {
                    Self::from_mat4(self.to_mat4() * rhs.to_mat4())
                }
            }

            /// Compute the inverse if it is representable without shear.
            /// Both the input and its reciprocal must clear the scale threshold
            /// used by from_mat4 and try_compose.
            pub fn try_inverse(self) -> Result<Self, TransformError> {
                self.checked()?;
                let inv_scale = $vec3::new(1.0 / self.scale.x, 1.0 / self.scale.y, 1.0 / self.scale.z);
                let inv_rot = self.rotation.inverse().normalize();
                if self.uniform_scale() {
                    let rotated = inv_rot.rotate_vec(-self.translation);
                    let translation = $vec3::new(
                        rotated.x * inv_scale.x,
                        rotated.y * inv_scale.y,
                        rotated.z * inv_scale.z,
                    );
                    Self::new(translation, inv_rot, inv_scale).checked()
                } else {
                    // (R S)^-1 = S^-1 R^-1. Form it directly so a small but
                    // well-conditioned scale is not rejected by a determinant cutoff.
                    let linear = $mat3::from_diagonal(inv_scale) * inv_rot.to_mat3();
                    Self::from_mat4($mat4::from_mat3_translation(linear, linear * -self.translation))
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
                // Keep the ordinary path, but avoid overflow when the norm
                // fits in the scalar type and its square does not.
                let length = |c: $vec3| {
                    let n = c.length();
                    if n.is_finite() { n } else { c.x.hypot(c.y).hypot(c.z) }
                };
                let sx = length(c0);
                let sy = length(c1);
                let mut sz = length(c2);
                if !sx.is_finite() || !sy.is_finite() || !sz.is_finite() {
                    return Err(TransformError::NonFinite);
                }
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

impl Transform {
    /// Convert TRS to row-major `RowMat4` using `f64` rotation intermediates; `None` if non-finite.
    #[inline]
    pub fn to_row_mat4(self) -> Option<RowMat4> {
        RowMat4::from_trs(self.translation, self.rotation, self.scale)
    }
}

/// Rigid SE(3) transform in `f64` (`rotation: DRowMat3`, `translation: DVec3`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DSe3 {
    pub rotation: DRowMat3,
    pub translation: DVec3,
}

impl Default for DSe3 {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl DSe3 {
    pub const IDENTITY: Self = Self {
        rotation: DRowMat3::IDENTITY,
        translation: DVec3::ZERO,
    };

    #[inline]
    pub const fn from_translation(translation: DVec3) -> Self {
        Self {
            rotation: DRowMat3::IDENTITY,
            translation,
        }
    }

    pub fn from_axis_angle(
        axis: DVec3,
        angle_rad: f64,
        translation: DVec3,
    ) -> Result<Self, TransformError> {
        if !angle_rad.is_finite() || !axis.is_finite() || !translation.is_finite() {
            return Err(TransformError::NonFinite);
        }
        let u = axis.try_normalize(1e-12).ok_or(TransformError::ZeroScale)?;
        let rot = DRowMat3::from_axis_angle(u, angle_rad)
            .orthonormalize(1e-12)
            .ok_or(TransformError::ZeroScale)?;
        Ok(Self {
            rotation: rot,
            translation,
        })
    }

    /// SE(3) exponential map from twist `[wx, wy, wz, vx, vy, vz]`.
    pub fn exp(twist: [f64; 6]) -> Result<Self, TransformError> {
        if !twist.iter().all(|v| v.is_finite()) {
            return Err(TransformError::NonFinite);
        }
        let w = DVec3::new(twist[0], twist[1], twist[2]);
        let v = DVec3::new(twist[3], twist[4], twist[5]);
        let theta2 = w.dot(w);
        let theta = theta2.sqrt();

        let (a, b, c) = if theta < 1e-4 {
            let t2 = theta2;
            let t4 = t2 * t2;
            (
                1.0 - t2 / 6.0 + t4 / 120.0,
                0.5 - t2 / 24.0 + t4 / 720.0,
                1.0 / 6.0 - t2 / 120.0 + t4 / 5040.0,
            )
        } else {
            let s = theta.sin();
            let cs = theta.cos();
            let a = s / theta;
            let b = (1.0 - cs) / theta2;
            let c = (1.0 - a) / theta2;
            (a, b, c)
        };

        let w_hat = DRowMat3::from_rows([
            [0.0, -w.z, w.y],
            [w.z, 0.0, -w.x],
            [-w.y, w.x, 0.0],
        ]);
        let w_hat2 = w_hat.mul(&w_hat);

        let mut rot = DRowMat3::IDENTITY;
        let mut v_mat = DRowMat3::IDENTITY;
        for i in 0..3 {
            for j in 0..3 {
                rot.m[i][j] += a * w_hat.m[i][j] + b * w_hat2.m[i][j];
                v_mat.m[i][j] += b * w_hat.m[i][j] + c * w_hat2.m[i][j];
            }
        }
        let rot = rot.orthonormalize(1e-12).ok_or(TransformError::ZeroScale)?;
        let translation = v_mat.mul_vec(v);
        Ok(Self {
            rotation: rot,
            translation,
        })
    }

    #[inline]
    pub fn compose(&self, other: &Self) -> Self {
        Self {
            rotation: self.rotation.mul(&other.rotation),
            translation: self.rotation.mul_vec(other.translation) + self.translation,
        }
    }

    #[inline]
    pub fn inverse(&self) -> Self {
        let rotation = self.rotation.transpose();
        let translation = rotation.mul_vec(self.translation) * -1.0;
        Self {
            rotation,
            translation,
        }
    }

    #[inline]
    pub fn transform_point(&self, p: DVec3) -> DVec3 {
        self.rotation.mul_vec(p) + self.translation
    }

    #[inline]
    pub fn transform_dir(&self, d: DVec3) -> DVec3 {
        self.rotation.mul_vec(d)
    }

    /// Verify finite entries, orthogonality (`||R^T R - I||_inf <= tol`), and `det(R) == +1`.
    pub fn validate(&self, tol: f64) -> Result<(), TransformError> {
        for row in &self.rotation.m {
            if !row.iter().all(|v| v.is_finite()) {
                return Err(TransformError::NonFinite);
            }
        }
        if !self.translation.is_finite() {
            return Err(TransformError::NonFinite);
        }
        let rt = self.rotation.transpose();
        let rtr = rt.mul(&self.rotation);
        let mut max_err = 0.0_f64;
        for (i, row) in rtr.m.iter().enumerate() {
            for (j, &val) in row.iter().enumerate() {
                let target = if i == j { 1.0 } else { 0.0 };
                max_err = max_err.max((val - target).abs());
            }
        }
        if max_err > tol {
            return Err(TransformError::ShearDetected);
        }
        let det = self.rotation.determinant();
        if (det - 1.0).abs() > tol {
            return Err(TransformError::ShearDetected);
        }
        Ok(())
    }
}
