//! Convex hulls: what they are made of. How they are built is in the same module, below.

use crate::math::{Aabb, Mat3, Vec3};

/// Half of an edge: the side that belongs to one face.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HalfEdge {
    /// The one after it around its face, against the clock seen from outside.
    pub next: u8,
    /// The other half.
    pub twin: u8,
    /// The corner it starts at.
    pub from: u8,
    pub face: u8,
}

/// Everything in front of it is outside: `normal · p > offset`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Plane {
    pub normal: Vec3,
    pub offset: f32,
}

impl Plane {
    #[inline]
    pub fn distance(&self, p: Vec3) -> f32 {
        self.normal.dot(p) - self.offset
    }
}

/// A convex body with flat faces, never changed once built and shared by all that have it. A box is
/// one too. At most [`crate::tuning::MOST_HULL`] corners, faces and edges.
///
/// Half-edge `i ^ 1` is the twin of `i`, so every second one is an edge of its own.
#[derive(Debug, Clone, PartialEq)]
pub struct Hull {
    pub corners: Vec<Vec3>,
    pub edges: Vec<HalfEdge>,
    /// The first half-edge of each face.
    pub faces: Vec<u8>,
    pub planes: Vec<Plane>,
    /// One half-edge that starts at each corner.
    pub starts: Vec<u8>,
    /// Corners again, as `x`, `y` and `z` in eights; the last block repeats its last corner.
    pub wide_corners: Vec<[[f32; 8]; 3]>,
    /// Unit normals of the planes the same way.
    pub wide_normals: Vec<[[f32; 8]; 3]>,
    /// Set for a box: half of its sides, centred on zero, with the faces in the order of
    /// [`Hull::cube`]. Everything about boxes can then be quicker.
    pub cube: Option<Vec3>,
    pub bounds: Aabb,
    pub volume: f32,
    pub centre: Vec3,
    /// About `centre`, for a density of one.
    pub inertia: Mat3,
    /// Radius of the largest ball around `centre` that fits.
    pub inner: f32,
}
