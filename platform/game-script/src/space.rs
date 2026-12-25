//! How the place of an entity follows from its parent's.

use foundation::transform::Transform;
use foundation::vec::Vec3;

/// Places `local` in the space of `parent`. Unlike an exact product this also works for stretched
/// and rotated parents, by leaving the shear out.
pub fn place(parent: Transform, local: Transform) -> Transform {
    Transform::new(
        parent.transform_point(local.translation),
        (parent.rotation * local.rotation).normalize(),
        scaled(parent.scale, local.scale),
    )
}

/// The opposite of [`place`].
pub fn unplace(parent: Transform, world: Transform) -> Transform {
    let back = parent.rotation.conjugate();
    // Nothing can be undone along an axis that was squashed to nothing.
    let inverse = |x: f32| if x == 0.0 { 0.0 } else { 1.0 / x };
    let s = parent.scale;
    let scale = Vec3::new(inverse(s.x), inverse(s.y), inverse(s.z));
    Transform::new(
        scaled(
            back.rotate_vec(world.translation - parent.translation),
            scale,
        ),
        (back * world.rotation).normalize(),
        scaled(world.scale, scale),
    )
}

pub fn scaled(a: Vec3, b: Vec3) -> Vec3 {
    Vec3::new(a.x * b.x, a.y * b.y, a.z * b.z)
}
