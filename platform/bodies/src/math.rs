//! Poses, and small things that `foundation` does not have.

pub use foundation::aabb::Aabb3 as Aabb;
pub use foundation::mat::Mat3;
pub use foundation::quat::Quat;
pub use foundation::vec::Vec3;

/// Where something is and how it is turned.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pose {
    pub at: Vec3,
    pub turn: Quat,
}

impl Default for Pose {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Pose {
    pub const IDENTITY: Self = Self {
        at: Vec3::ZERO,
        turn: Quat::IDENTITY,
    };

    #[inline]
    pub const fn new(at: Vec3, turn: Quat) -> Self {
        Self { at, turn }
    }

    /// A point from inside this pose to outside of it.
    #[inline]
    pub fn point(&self, p: Vec3) -> Vec3 {
        self.turn.rotate_vec(p) + self.at
    }

    /// A direction from inside this pose to outside of it.
    #[inline]
    pub fn way(&self, v: Vec3) -> Vec3 {
        self.turn.rotate_vec(v)
    }

    /// A point from outside to inside.
    #[inline]
    pub fn point_in(&self, p: Vec3) -> Vec3 {
        self.turn.conjugate().rotate_vec(p - self.at)
    }

    /// A direction from outside to inside.
    #[inline]
    pub fn way_in(&self, v: Vec3) -> Vec3 {
        self.turn.conjugate().rotate_vec(v)
    }

    /// `other`, which is given inside this one, seen from outside.
    #[inline]
    pub fn then(&self, other: &Self) -> Self {
        Self::new(self.point(other.at), self.turn * other.turn)
    }

    /// `other`, which is given outside, seen from inside this one.
    #[inline]
    pub fn seen(&self, other: &Self) -> Self {
        Self::new(self.point_in(other.at), self.turn.conjugate() * other.turn)
    }
}

/// `turn` after the small rotation `by` (its axis times its angle), of length one again.
#[inline]
pub fn turned(turn: Quat, by: Vec3) -> Quat {
    let half = Quat::new(0.0, 0.5 * by.x, 0.5 * by.y, 0.5 * by.z);
    let change = half * turn;
    unit(Quat::new(
        turn.w + change.w,
        turn.x + change.x,
        turn.y + change.y,
        turn.z + change.z,
    ))
}

/// A quaternion of length one. Division and root are exact on every processor.
#[inline]
pub fn unit(q: Quat) -> Quat {
    let s = 1.0 / q.norm_sq().sqrt();
    Quat::new(q.w * s, q.x * s, q.y * s, q.z * s)
}

/// Any direction square to the unit vector `n`, and the one square to both. `n`, the first and the
/// second are right-handed. The same for the same `n` always.
#[inline]
pub fn square(n: Vec3) -> (Vec3, Vec3) {
    // One of the components is at least 1/√3.
    let first = if n.x.abs() >= 0.57735 || n.y.abs() >= 0.57735 {
        Vec3::new(n.y, -n.x, 0.0)
    } else {
        Vec3::new(0.0, n.z, -n.y)
    };
    let first = first * (1.0 / first.length());
    (first, n.cross(first))
}

/// `r` × as a matrix.
#[inline]
pub fn skew(r: Vec3) -> Mat3 {
    Mat3::from_cols(
        Vec3::new(0.0, r.z, -r.y),
        Vec3::new(-r.z, 0.0, r.x),
        Vec3::new(r.y, -r.x, 0.0),
    )
}

/// `m` given inside `turn`, seen from outside: `R m Rᵀ`.
#[inline]
pub fn outside(turn: Quat, m: &Mat3) -> Mat3 {
    let r = turn.to_mat3();
    r * *m * r.transpose()
}

/// The box around `inner`, which stands in `pose`.
#[inline]
pub fn boxed(inner: Aabb, pose: &Pose) -> Aabb {
    let half = (inner.max - inner.min) * 0.5;
    let r = pose.turn.to_mat3();
    let reach = r.cols[0].abs() * half.x + r.cols[1].abs() * half.y + r.cols[2].abs() * half.z;
    let middle = pose.point((inner.max + inner.min) * 0.5);
    Aabb {
        min: middle - reach,
        max: middle + reach,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pose() -> Pose {
        Pose::new(
            Vec3::new(1.0, -2.0, 3.0),
            unit(Quat::new(0.7, 0.1, -0.5, 0.3)),
        )
    }

    #[test]
    fn a_pose_undoes_itself() {
        let (a, p) = (pose(), Vec3::new(0.3, 5.0, -2.0));
        assert!(a.point_in(a.point(p)).approx_eq(p, 1e-5));
        assert!(a.way_in(a.way(p)).approx_eq(p, 1e-5));
        let b = Pose::new(p, unit(Quat::new(0.2, 0.9, 0.1, 0.0)));
        let back = a.then(&a.seen(&b));
        assert!(back.at.approx_eq(b.at, 1e-5));
        assert!(back.point(p).approx_eq(b.point(p), 1e-4));
    }

    #[test]
    fn square_is_right_handed() {
        for n in [
            Vec3::X,
            Vec3::Y,
            Vec3::Z,
            Vec3::new(1.0, 1.0, 1.0).normalize(),
            -Vec3::Z,
        ] {
            let (a, b) = square(n);
            assert!(a.dot(n).abs() < 1e-6 && (a.length() - 1.0).abs() < 1e-6);
            assert!(a.cross(b).approx_eq(n, 1e-6));
        }
    }

    #[test]
    fn skew_is_the_cross_product() {
        let (a, b) = (Vec3::new(1.0, 2.0, 3.0), Vec3::new(-4.0, 0.5, 2.0));
        assert!(skew(a).mul_vec3(b).approx_eq(a.cross(b), 1e-6));
    }

    #[test]
    fn a_small_turn_turns_the_way_it_says() {
        let q = turned(Quat::IDENTITY, Vec3::new(0.0, 0.01, 0.0));
        assert!(q.rotate_vec(Vec3::Z).x > 0.0099);
    }
}
