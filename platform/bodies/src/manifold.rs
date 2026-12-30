//! Where two shapes touch.

use crate::math::Vec3;
use crate::tuning::POINTS;

/// What a point comes from, so that it is known again in the next step.
pub type Feature = u32;

/// One point as the collision functions give it, in the space of the first shape.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct LocalPoint {
    /// Halfway between the two surfaces.
    pub at: Vec3,
    /// Negative when they overlap.
    pub gap: f32,
    pub feature: Feature,
}

/// Up to [`POINTS`] points with one normal, in the space of the first shape.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct LocalManifold {
    /// Of length one, from the first shape to the second.
    pub normal: Vec3,
    pub points: [LocalPoint; POINTS],
    pub count: usize,
    /// Which triangle, if the first shape is a surface.
    pub triangle: u32,
}

impl LocalManifold {
    pub fn points(&self) -> &[LocalPoint] {
        &self.points[..self.count]
    }
}

/// One point of a contact that lasts. `a` and `b` name the same place, so `b - a` is the same for all
/// points of a manifold. The solver reads the first eight numbers of eight points at once.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
#[repr(C)]
pub struct Point {
    /// From the centre of mass of the first body, with the axes of the world.
    pub a: Vec3,
    pub gap: f32,
    /// From the centre of mass of the second body.
    pub b: Vec3,
    /// Newton seconds of the last substep: what the next step starts from.
    pub push: f32,
    /// `gap` less what `a` and `b` contribute, for contacts that are not worked out anew.
    pub base: f32,
    /// Newton seconds of all substeps together.
    pub total: f32,
    /// How fast the two parted along the normal before the step; negative when they met.
    pub speed: f32,
    pub feature: Feature,
}

/// Up to [`POINTS`] points with one normal, in the world. The solver reads the first eight numbers of
/// eight manifolds at once.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
#[repr(C)]
pub struct Manifold {
    /// Of length one, from the first body to the second.
    pub normal: Vec3,
    /// Friction about the normal of the last substep, in newton metre seconds.
    pub twist: f32,
    /// Friction of the last substep, in newton seconds.
    pub friction: Vec3,
    pub count: u32,
    /// What slowed the rolling.
    pub rolling: Vec3,
    pub triangle: u32,
    pub points: [Point; POINTS],
}

impl Manifold {
    pub fn points(&self) -> &[Point] {
        &self.points[..self.count as usize]
    }

    pub fn points_mut(&mut self) -> &mut [Point] {
        &mut self.points[..self.count as usize]
    }
}

/// What a pair of convex shapes remembers from the last step to be quicker in this one.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum Cache {
    #[default]
    Nothing,
    /// Which faces or edges kept two hulls apart, or overlapped least.
    Axis {
        kind: AxisKind,
        a: u8,
        b: u8,
        gap: f32,
    },
    /// Which way kept a round thing and another shape apart, as parts of 32767, and what the hulls
    /// that stood in for them touched with. See `collide/rolling.rs`.
    Rolling {
        kind: AxisKind,
        a: u8,
        b: u8,
        way: [i16; 3],
        gap: f32,
    },
    /// The middle of a hull was this far above a triangle, or below it if negative, and so there
    /// was nothing to do.
    Behind { gap: f32 },
    /// The corners that the closest points lay between.
    Simplex {
        metric: f32,
        count: u8,
        a: [u8; 4],
        b: [u8; 4],
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AxisKind {
    FaceA,
    FaceB,
    Edges,
}
