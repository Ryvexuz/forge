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
