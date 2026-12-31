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

/// One point of a contact that lasts.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
#[repr(C)]
pub struct Point {
    /// From the centre of mass of the first body, with the axes of the world.
    pub a: Vec3,
    pub gap: f32,
}

/// Up to [`POINTS`] points with one normal, in the world.
///
/// It has three lines of the cache: what stays while the two hardly move, the points, and what the
/// solver pushed. The solver reads all of it for eight at once, eight numbers at a time, and writes
/// only the last line.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
#[repr(C, align(64))]
pub struct Manifold {
    /// Of length one, from the first body to the second.
    pub normal: Vec3,
    pub count: u32,
    /// From the centre of mass of the second body to that of the first when the points were found.
    pub between: Vec3,
    pub triangle: u32,
    /// The gaps less what the arms of both bodies contribute, for contacts that are not worked out
    /// anew.
    pub bases: [f32; POINTS],
    pub features: [Feature; POINTS],
    pub points: [Point; POINTS],
    pub pushes: Pushes,
}

/// What the solver did to a manifold, and what the next step starts from. All of it is zero for
/// points that there are not.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
#[repr(C, align(64))]
pub struct Pushes {
    /// Friction of the last substep, in newton seconds.
    pub friction: Vec3,
    /// Friction about the normal of the last substep, in newton metre seconds.
    pub twist: f32,
    /// What slowed the rolling.
    pub rolling: Vec3,
    /// How fast the two met along the normal before the step, at the point where they did so fastest.
    /// Zero if they parted.
    pub met: f32,
    /// Newton seconds of the last substep at each point.
    pub last: [f32; POINTS],
    /// Newton seconds of all substeps together.
    pub total: [f32; POINTS],
}

const _: () = assert!(size_of::<Manifold>() == 3 * 64);
const _: () = assert!(size_of::<Pushes>() == 64);

impl Manifold {
    pub fn points(&self) -> &[Point] {
        &self.points[..self.count as usize]
    }

    pub fn points_mut(&mut self) -> &mut [Point] {
        &mut self.points[..self.count as usize]
    }

    /// Where a point is from the centre of mass of the second body.
    pub fn from_second(&self, point: usize) -> Vec3 {
        self.points[point].a + self.between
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
        /// Of the closest point.
        gap: f32,
        /// How high the lowest corner was above the face, which may lie beside it. Only for triangles.
        lowest: f32,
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
    /// Which way kept a large hull and another shape apart, as parts of 32767, and which face of which of
    /// the two has it for a normal. Of [`AxisKind::Edges`] neither. See `collide/large.rs`.
    Large {
        kind: AxisKind,
        way: [i16; 3],
        a: u16,
        b: u16,
        gap: f32,
    },
}

const _: () = assert!(size_of::<Cache>() == 16);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AxisKind {
    FaceA,
    FaceB,
    Edges,
}
