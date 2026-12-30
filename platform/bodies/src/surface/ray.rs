//! A ray against one triangle.

use crate::math::Vec3;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RayHit {
    /// How many times the way it went until it met the triangle.
    pub part: f32,
    /// Of length one, against the ray.
    pub normal: Vec3,
    pub triangle: u32,
    /// It came from the side that holds nothing.
    pub behind: bool,
}

impl RayHit {
    pub(super) fn new(part: f32, triangle: u32) -> Self {
        Self {
            part,
            normal: Vec3::ZERO,
            triangle,
            behind: false,
        }
    }
}

/// A ray that looks along the axis it is steepest to, after Woop, Benthin and Wald, "Watertight
/// Ray/Triangle Intersection" (JCGT 2013).
#[derive(Debug, Clone, Copy)]
pub(super) struct Ray {
    from: Vec3,
    /// The axis it mostly goes along last.
    axes: [usize; 3],
    /// How far it goes aside for each metre along that axis.
    aside: [f32; 2],
    way: f64,
}

impl Ray {
    #[inline]
    pub fn new(from: Vec3, way: Vec3) -> Self {
        let size = way.abs();
        let axes = if size.x >= size.y && size.x >= size.z {
            [1, 2, 0]
        } else if size.y >= size.z {
            [2, 0, 1]
        } else {
            [0, 1, 2]
        };
        let [x, y, z] = axes.map(|axis| way.to_array()[axis]);
        Self {
            from,
            axes,
            aside: [x / z, y / z],
            way: z.into(),
        }
    }

    /// Whether it meets the triangle before `most`, which then becomes where. A ray between two
    /// triangles always meets one of them: a corner lies at the same place for all that share it,
    /// and on which side of an edge the ray passes is exact.
    #[inline]
    pub fn closer(&self, most: &mut f32, corners: &[Vec3; 3]) -> bool {
        let [a, b, c] = corners.map(|p| {
            let p = (p - self.from).to_array();
            let [x, y, z] = self.axes.map(|axis| p[axis]);
            [x - self.aside[0] * z, y - self.aside[1] * z, z].map(f64::from)
        });
        let side = |p: [f64; 3], q: [f64; 3]| p[0] * q[1] - p[1] * q[0];
        let sides = [side(b, c), side(c, a), side(a, b)];
        let whole = sides[0] + sides[1] + sides[2];
        let front = sides.iter().all(|&s| s >= 0.0);
        if whole == 0.0 || !(front || sides.iter().all(|&s| s <= 0.0)) {
            return false;
        }
        let z = sides[0] * a[2] + sides[1] * b[2] + sides[2] * c[2];
        let part = (z / (whole * self.way)) as f32;
        let hit = part >= 0.0 && part <= *most;
        if hit {
            *most = part;
        }
        hit
    }
}
