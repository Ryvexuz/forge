//! Row-major matrices multiplying column vectors, in a right-handed coordinate system,
//! backed by `foundation::vec::Vec3`, `foundation::quat::Quat`, and `foundation::mat::RowMat4`.
//!
//! All operations preserve the exact f32/f64 evaluation order and input contract.

use foundation::mat::RowMat4;
use foundation::quat::Quat as FoundationQuat;
use foundation::vec::Vec3 as FoundationVec3;
use std::ops::{Add, Mul, Neg, Sub};

#[derive(Clone, Copy, Debug, PartialEq, Default)]
#[repr(C)]
pub struct Vec3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl Vec3 {
    #[inline]
    pub const fn new(x: f32, y: f32, z: f32) -> Vec3 {
        Vec3 { x, y, z }
    }

    #[inline]
    pub const fn from_foundation(v: FoundationVec3) -> Self {
        Self {
            x: v.x,
            y: v.y,
            z: v.z,
        }
    }

    #[inline]
    pub const fn to_foundation(self) -> FoundationVec3 {
        FoundationVec3::new(self.x, self.y, self.z)
    }

    #[inline]
    pub fn dot(self, o: Vec3) -> f32 {
        self.to_foundation().dot(o.to_foundation())
    }

    #[inline]
    pub fn cross(self, o: Vec3) -> Vec3 {
        Self::from_foundation(self.to_foundation().cross(o.to_foundation()))
    }

    #[inline]
    pub fn length(self) -> f32 {
        self.to_foundation().length()
    }

    /// Unit vector, or the zero vector if the length is zero.
    #[inline]
    pub fn normalized(self) -> Vec3 {
        Self::from_foundation(self.to_foundation().normalize_recip())
    }

    #[inline]
    pub fn lerp(self, o: Vec3, t: f32) -> Vec3 {
        Self::from_foundation(self.to_foundation().lerp(o.to_foundation(), t))
    }
}

impl From<FoundationVec3> for Vec3 {
    #[inline]
    fn from(v: FoundationVec3) -> Self {
        Self::from_foundation(v)
    }
}

impl From<Vec3> for FoundationVec3 {
    #[inline]
    fn from(v: Vec3) -> Self {
        v.to_foundation()
    }
}

impl Add for Vec3 {
    type Output = Vec3;
    #[inline]
    fn add(self, o: Vec3) -> Vec3 {
        Self::from_foundation(self.to_foundation() + o.to_foundation())
    }
}

impl Sub for Vec3 {
    type Output = Vec3;
    #[inline]
    fn sub(self, o: Vec3) -> Vec3 {
        Self::from_foundation(self.to_foundation() - o.to_foundation())
    }
}

impl Mul<f32> for Vec3 {
    type Output = Vec3;
    #[inline]
    fn mul(self, s: f32) -> Vec3 {
        Self::from_foundation(self.to_foundation() * s)
    }
}

impl Neg for Vec3 {
    type Output = Vec3;
    #[inline]
    fn neg(self) -> Vec3 {
        Self::from_foundation(-self.to_foundation())
    }
}

/// A unit quaternion. Components are normalized in f64 to avoid f32 overflow/underflow.
#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(transparent)]
pub struct Quat(FoundationQuat);

impl Quat {
    pub const IDENTITY: Self = Self(FoundationQuat::IDENTITY);

    /// Returns `None` for a zero or non-finite quaternion.
    #[inline]
    pub fn new(x: f32, y: f32, z: f32, w: f32) -> Option<Self> {
        FoundationQuat::from_xyzw_f64_normalized(x, y, z, w).map(Self)
    }

    /// The stored unit components, in `x, y, z, w` order (the order `new` takes and `from_trs` reads).
    #[inline]
    pub const fn components(self) -> [f32; 4] {
        self.0.to_xyzw()
    }

    #[inline]
    pub const fn to_foundation(self) -> FoundationQuat {
        self.0
    }
}

impl From<Quat> for FoundationQuat {
    #[inline]
    fn from(q: Quat) -> Self {
        q.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(C)]
pub struct Mat4 {
    /// `m[row][col]`.
    pub m: [[f32; 4]; 4],
}

impl Mat4 {
    pub const IDENTITY: Mat4 = Mat4 {
        m: RowMat4::IDENTITY.m,
    };

    #[inline]
    pub const fn from_row_mat4(mat: RowMat4) -> Self {
        Self { m: mat.m }
    }

    #[inline]
    pub const fn to_row_mat4(&self) -> RowMat4 {
        RowMat4::from_rows(self.m)
    }

    /// `self * o`: applying the result applies `o` first, then `self`.
    #[inline]
    pub fn mul(&self, o: &Mat4) -> Mat4 {
        Self::from_row_mat4(self.to_row_mat4().mul(&o.to_row_mat4()))
    }

    #[inline]
    pub fn translation(t: Vec3) -> Mat4 {
        Self::from_row_mat4(RowMat4::translation(t.into()))
    }

    /// Rotation about +Y by `angle` radians (right-handed: +X turns toward -Z).
    #[inline]
    pub fn rotation_y(angle: f32) -> Mat4 {
        Self::from_row_mat4(RowMat4::rotation_y(angle))
    }

    /// Transforms a point by an affine matrix (the last row is ignored).
    #[inline]
    pub fn transform_point3(&self, p: Vec3) -> Vec3 {
        self.to_row_mat4().transform_point3(p.into()).into()
    }

    /// Transforms a direction (the translation is ignored). Correct for normals only if the matrix is a
    /// rotation, possibly with a uniform scale; the caller renormalises.
    #[inline]
    pub fn transform_dir(&self, d: Vec3) -> Vec3 {
        self.to_row_mat4().transform_dir(d.into()).into()
    }

    /// Transforms the point `(x, y, z, 1)` and returns the homogeneous result `[x, y, z, w]`.
    #[inline]
    pub fn transform_point(&self, p: Vec3) -> [f32; 4] {
        self.to_row_mat4().transform_point(p.into())
    }

    /// View matrix for an eye at `eye` looking at `target`. `up` must not be parallel to the view direction.
    #[inline]
    pub fn look_at(eye: Vec3, target: Vec3, up: Vec3) -> Mat4 {
        Self::from_row_mat4(RowMat4::look_at(eye.into(), target.into(), up.into()))
    }

    /// Perspective projection with a vertical field of view (radians). Clip z runs `-w` (near) to `+w` (far).
    #[inline]
    pub fn perspective(fov_y: f32, aspect: f32, near: f32, far: f32) -> Mat4 {
        Self::from_row_mat4(RowMat4::perspective(fov_y, aspect, near, far))
    }

    /// Scale, then rotate, then translate. Returns `None` if inputs or result are non-finite.
    #[inline]
    pub fn from_trs(t: Vec3, q: Quat, s: Vec3) -> Option<Self> {
        RowMat4::from_trs(t.into(), q.into(), s.into()).map(Self::from_row_mat4)
    }

    /// Inverts the actual rounded TRS matrix; `None` for singular or non-finite results.
    #[inline]
    pub fn inverse_trs(t: Vec3, q: Quat, s: Vec3) -> Option<Self> {
        RowMat4::inverse_trs(t.into(), q.into(), s.into()).map(Self::from_row_mat4)
    }
}

impl From<RowMat4> for Mat4 {
    #[inline]
    fn from(mat: RowMat4) -> Self {
        Self::from_row_mat4(mat)
    }
}

impl From<Mat4> for RowMat4 {
    #[inline]
    fn from(mat: Mat4) -> Self {
        mat.to_row_mat4()
    }
}
