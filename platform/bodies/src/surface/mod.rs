//! Surfaces: triangles without volume that things rest on, slide over and are held back by.
//!
//! A [`Mesh`] is any triangles, a [`Height`] is ground whose heights lie on a grid. Both answer the
//! same questions through [`Surface`]: which triangles are in a box, where a triangle's corners are,
//! and which way the surface goes on beyond an edge. The last one is what keeps things from tripping
//! over edges that no body can touch.
//!
//! Only the front of a triangle holds things, the side from which its corners go against the clock.

mod build;
mod collide;
mod height;
mod large;
mod mesh;
mod patch;
mod ray;
mod seams;
#[cfg(test)]
pub(crate) mod tests;
#[cfg(test)]
mod touch_tests;
mod triangle;

pub use collide::{collide, keep_the_best_of, material};
pub use height::Height;
pub use mesh::Mesh;
pub use ray::RayHit;
pub(crate) use triangle::level;

use crate::math::{Aabb, Vec3};
use crate::shape::Shape;

/// Either kind, as it lies in the space of its shape.
#[derive(Debug, Clone, Copy)]
pub enum Surface<'a> {
    /// With the scale it has.
    Mesh(&'a Mesh, Vec3),
    Height(&'a Height),
}

impl<'a> Surface<'a> {
    /// `None` if the shape has volume.
    #[inline]
    pub fn of(shape: &'a Shape) -> Option<Self> {
        match shape {
            Shape::Mesh { mesh, scale } => Some(Self::Mesh(mesh, *scale)),
            Shape::Height(height) => Some(Self::Height(height)),
            _ => None,
        }
    }

    pub fn bounds(&self) -> Aabb {
        match self {
            Self::Mesh(mesh, scale) => scaled(mesh.bounds(), *scale),
            Self::Height(height) => height.bounds(),
        }
    }

    /// The numbers of triangles are below this. A height field also counts its holes.
    pub fn triangles(&self) -> u32 {
        match self {
            Self::Mesh(mesh, _) => mesh.triangles(),
            Self::Height(height) => height.triangles(),
        }
    }

    /// The corners of a triangle, against the clock seen from its front.
    #[inline]
    pub fn corners(&self, triangle: u32) -> [Vec3; 3] {
        match self {
            Self::Mesh(mesh, scale) => {
                let [a, b, c] = mesh.corners(triangle).map(|p| p * *scale);
                if turns(*scale) { [a, c, b] } else { [a, b, c] }
            }
            Self::Height(height) => height.corners(triangle),
        }
    }

    /// The triangle beyond the edge from corner `edge` to the one after it, and the number that this
    /// edge has over there. `None` where the surface ends.
    #[inline]
    pub fn beyond(&self, triangle: u32, edge: usize) -> Option<(u32, usize)> {
        match self {
            Self::Mesh(mesh, scale) if turns(*scale) => {
                // Its corners are read as 0, 2, 1, so its edges are 2, 1, 0.
                let (other, there) = mesh.beyond(triangle, 2 - edge)?;
                Some((other, 2 - there))
            }
            Self::Mesh(mesh, _) => mesh.beyond(triangle, edge),
            Self::Height(height) => height.beyond(triangle, edge),
        }
    }

    /// Adds to `sum` which of the collider's materials there are at a place on a triangle, and how
    /// much of each: one in all.
    pub fn add_materials(&self, triangle: u32, at: Vec3, sum: &mut Vec<(u16, f32)>) {
        let found = match self {
            Self::Mesh(mesh, _) => [(mesh.material(triangle), 0.25); 4],
            Self::Height(height) => height.materials(triangle, at),
        };
        for (number, part) in found.into_iter().filter(|(_, part)| *part > 0.0) {
            add_material(sum, number, part);
        }
    }

    /// Whether any of them is not of the first material.
    pub fn has_materials(&self) -> bool {
        match self {
            Self::Mesh(mesh, _) => mesh.has_materials(),
            Self::Height(height) => height.has_materials(),
        }
    }

    /// Whether triangles hold things on both sides. Then number `2 i + 1` is the back of `2 i`.
    pub(crate) fn has_backs(&self) -> bool {
        matches!(self, Self::Mesh(mesh, _) if mesh.both)
    }

    /// Adds the numbers of the triangles that may touch the box, in rising order.
    pub fn near(&self, area: &Aabb, out: &mut Vec<u32>) {
        match self {
            Self::Mesh(mesh, scale) => mesh.near(&scaled(*area, one_over(*scale)), out),
            Self::Height(height) => height.near(area, out),
        }
    }

    /// Calls `each` with the number and the corners of the triangles that may touch the box.
    /// `found` is only there to keep its memory for the next call.
    pub fn each_triangle(
        &self,
        area: &Aabb,
        found: &mut Vec<u32>,
        mut each: impl FnMut(u32, [Vec3; 3]),
    ) {
        if let Self::Height(height) = self {
            return height.each_triangle(area, each);
        }
        found.clear();
        self.near(area, found);
        for &triangle in found.iter() {
            each(triangle, self.corners(triangle));
        }
    }

    /// The first place on the way from `from` to `from + way * most` where it meets a triangle,
    /// from either side.
    pub fn ray(&self, from: Vec3, way: Vec3, most: f32) -> Option<RayHit> {
        let mut hit = match self {
            Self::Mesh(mesh, scale) => {
                // A part of the way is the same part of it under any scale.
                let per = one_over(*scale);
                mesh.ray(from * per, way * per, most)?
            }
            Self::Height(height) => height.ray(from, way, most)?,
        };
        let normal = normal(&self.corners(hit.triangle));
        hit.behind = normal.dot(way) > 0.0;
        hit.normal = if hit.behind { -normal } else { normal };
        Some(hit)
    }
}

impl seams::Ground for Surface<'_> {
    #[inline]
    fn corners(&self, triangle: u32) -> [Vec3; 3] {
        self.corners(triangle)
    }

    #[inline]
    fn normal(&self, triangle: u32) -> Vec3 {
        normal(&self.corners(triangle))
    }

    #[inline]
    fn beyond(&self, triangle: u32, edge: usize) -> Option<(u32, usize)> {
        self.beyond(triangle, edge)
    }
}

/// Whether a scale turns front to back, so that corners are read the other way around.
#[inline]
fn turns(scale: Vec3) -> bool {
    (scale.x < 0.0) ^ (scale.y < 0.0) ^ (scale.z < 0.0)
}

#[inline]
fn one_over(v: Vec3) -> Vec3 {
    Vec3::new(1.0 / v.x, 1.0 / v.y, 1.0 / v.z)
}

#[inline]
fn scaled(area: Aabb, scale: Vec3) -> Aabb {
    let (a, b) = (area.min * scale, area.max * scale);
    Aabb {
        min: a.min(b),
        max: a.max(b),
    }
}

/// Of length one, out of the front.
#[inline]
pub(crate) fn normal(corners: &[Vec3; 3]) -> Vec3 {
    triangle::exact_normal(corners).into()
}

/// Adds so much of a material to a list of them.
pub fn add_material(sum: &mut Vec<(u16, f32)>, number: u16, part: f32) {
    match sum.iter_mut().find(|(known, _)| *known == number) {
        Some((_, parts)) => *parts += part,
        None => sum.push((number, part)),
    }
}
