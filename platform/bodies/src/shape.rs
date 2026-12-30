//! What a collider is made of, in its own space.
//!
//! In a contact the first shape is never simpler than the second: a surface before a hull before a
//! capsule before a sphere. Every function that takes two shapes may rely on it.

use std::sync::Arc;

use crate::hull::Hull;
use crate::math::{Aabb, Mat3, Vec3};

#[derive(Debug, Clone, PartialEq)]
pub enum Shape {
    Sphere(Sphere),
    Capsule(Capsule),
    /// Boxes and cylinders are hulls as well.
    Hull(Arc<Hull>),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sphere {
    pub centre: Vec3,
    pub radius: f32,
}

/// All that is within `radius` of the line from `a` to `b`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Capsule {
    pub a: Vec3,
    pub b: Vec3,
    pub radius: f32,
}

/// The mass of something solid.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Mass {
    pub mass: f32,
    pub centre: Vec3,
    /// About `centre`, with the axes of the space that `centre` is given in.
    pub inertia: Mat3,
}

impl Shape {
    /// How far down the list it is; see the top of the file.
    #[inline]
    pub fn rank(&self) -> u8 {
        match self {
            Self::Sphere(_) => 0,
            Self::Capsule(_) => 1,
            Self::Hull(_) => 2,
        }
    }

    /// The box around it in its own space.
    pub fn bounds(&self) -> Aabb {
        match self {
            Self::Sphere(s) => Aabb {
                min: s.centre - Vec3::splat(s.radius),
                max: s.centre + Vec3::splat(s.radius),
            },
            Self::Capsule(c) => Aabb {
                min: c.a.min(c.b) - Vec3::splat(c.radius),
                max: c.a.max(c.b) + Vec3::splat(c.radius),
            },
            Self::Hull(h) => h.bounds,
        }
    }
}
