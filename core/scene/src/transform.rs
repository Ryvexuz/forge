//! Local transforms, applied in scale, rotation, translation order,
//! backed by `foundation::transform::Transform`.

use crate::math::{Mat4, Quat, Vec3};
use foundation::transform::Transform as FoundationTransform;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Transform {
    pub translation: Vec3,
    pub rotation: Quat,
    pub scale: Vec3,
}

impl Default for Transform {
    fn default() -> Self {
        Self {
            translation: Vec3::default(),
            rotation: Quat::IDENTITY,
            scale: Vec3::new(1.0, 1.0, 1.0),
        }
    }
}

impl From<Transform> for FoundationTransform {
    #[inline]
    fn from(t: Transform) -> Self {
        FoundationTransform::new(t.translation.into(), t.rotation.into(), t.scale.into())
    }
}

impl Transform {
    /// `None` means a non-finite input or an unrepresentable result.
    #[inline]
    pub fn to_matrix(&self) -> Option<Mat4> {
        FoundationTransform::from(*self)
            .to_row_mat4()
            .map(Mat4::from)
    }
}

/// Decompose a row-major column-vector affine matrix `[row][col]` into TRS for [`Transform`],
/// delegating matrix determinant and rotation extraction to `foundation`.
#[cfg(feature = "openusd")]
pub(crate) fn decompose_affine_trs(m: &[[f64; 4]; 4]) -> Transform {
    use foundation::mat::DMat3;
    use foundation::quat::DQuat;
    use foundation::vec::DVec3;

    let translation = Vec3::new(m[0][3] as f32, m[1][3] as f32, m[2][3] as f32);
    let c0 = DVec3::new(m[0][0], m[1][0], m[2][0]);
    let c1 = DVec3::new(m[0][1], m[1][1], m[2][1]);
    let c2 = DVec3::new(m[0][2], m[1][2], m[2][2]);

    let sx = c0.length();
    let sy = c1.length();
    let sz_raw = c2.length();
    let det = DMat3::from_cols(c0, c1, c2).determinant();
    let sz = if det < 0.0 { -sz_raw } else { sz_raw };

    let safe_inv = |s: f64| if s.abs() > 1e-12 { 1.0 / s } else { 0.0 };
    let rot_mat = DMat3::from_cols(c0 * safe_inv(sx), c1 * safe_inv(sy), c2 * safe_inv(sz));
    let dq = DQuat::from_mat3(rot_mat);
    let rotation = Quat::new(dq.x as f32, dq.y as f32, dq.z as f32, dq.w as f32)
        .unwrap_or(Quat::IDENTITY);

    Transform {
        translation,
        rotation,
        scale: Vec3::new(sx as f32, sy as f32, sz as f32),
    }
}
