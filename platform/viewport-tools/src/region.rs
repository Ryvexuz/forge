//! Selecting with a rectangle dragged across the view.

use foundation::aabb::DAabb3;
use foundation::mat::DMat4;
use foundation::vec::DVec3;

use crate::view::View;

/// What a selection rectangle catches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Catch {
    /// Everything it touches.
    Touching,
    /// Only what lies wholly inside.
    Inside,
}

/// A rectangle between two corners, in pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Region {
    min: [f64; 2],
    max: [f64; 2],
}

impl Region {
    /// The upper left and the lower right corner.
    pub fn ends(&self) -> [[f64; 2]; 2] {
        [self.min, self.max]
    }

    pub fn new(from: [f64; 2], to: [f64; 2]) -> Self {
        Self {
            min: [from[0].min(to[0]), from[1].min(to[1])],
            max: [from[0].max(to[0]), from[1].max(to[1])],
        }
    }

    pub fn min(&self) -> [f64; 2] {
        self.min
    }

    pub fn max(&self) -> [f64; 2] {
        self.max
    }

    fn corners(&self) -> [[f64; 2]; 4] {
        let ([left, top], [right, bottom]) = (self.min, self.max);
        [[left, top], [right, top], [right, bottom], [left, bottom]]
    }

    /// Whether it catches an object whose box in its own space is `bounds`.
    /// An object partly behind the camera is never inside.
    pub fn catches(&self, view: &View, bounds: DAabb3, to_world: &DMat4, catch: Catch) -> bool {
        let corners: [DVec3; 8] = std::array::from_fn(|i| {
            let pick = |bit: usize, min: f64, max: f64| if i >> bit & 1 == 0 { min } else { max };
            to_world.transform_point(DVec3::new(
                pick(0, bounds.min.x, bounds.max.x),
                pick(1, bounds.min.y, bounds.max.y),
                pick(2, bounds.min.z, bounds.max.z),
            ))
        });
        let seen: Vec<[f64; 2]> = corners.iter().filter_map(|&c| view.project(c)).collect();
        if catch == Catch::Inside {
            return seen.len() == corners.len()
                && seen.iter().all(|p| {
                    (0..2).all(|axis| (self.min[axis]..=self.max[axis]).contains(&p[axis]))
                });
        }
        match seen.len() {
            0 => false,
            8 => overlap(&self.corners(), &seen),
            _ => self.reaches(view, &corners),
        }
    }

    /// For boxes that run past the camera: whether the box lies on the outer
    /// side of none of the four planes through the rectangle's edges. This may
    /// catch a little too much beside a large box, never too little.
    fn reaches(&self, view: &View, corners: &[DVec3; 8]) -> bool {
        let rays = self.corners().map(|corner| view.ray(corner));
        (0..4).all(|i| {
            let (from, to) = (rays[i], rays[(i + 1) % 4]);
            // Clockwise on screen, so the cross product points inwards.
            let inward = from.dir.cross(to.dir);
            corners
                .iter()
                .any(|&corner| (corner - from.origin).dot(inward) >= 0.0)
        })
    }
}

/// Whether two convex outlines overlap. If they do not, a line along an edge
/// of one of them separates them, and every edge joins two of its points.
fn overlap(a: &[[f64; 2]], b: &[[f64; 2]]) -> bool {
    let reach = |points: &[[f64; 2]], normal: [f64; 2]| {
        points
            .iter()
            .map(|p| p[0] * normal[0] + p[1] * normal[1])
            .fold([f64::INFINITY, f64::NEG_INFINITY], |[low, high], v| {
                [low.min(v), high.max(v)]
            })
    };
    let apart = |from: [f64; 2], to: [f64; 2]| {
        let normal = [from[1] - to[1], to[0] - from[0]];
        if normal == [0.0, 0.0] {
            return false;
        }
        let ([a_low, a_high], [b_low, b_high]) = (reach(a, normal), reach(b, normal));
        a_high < b_low || b_high < a_low
    };
    let clear = |points: &[[f64; 2]]| {
        (points.iter().enumerate())
            .any(|(i, &from)| points[i + 1..].iter().any(|&to| apart(from, to)))
    };
    // A rectangle without height still has its two axes.
    !(clear(a) || clear(b) || apart([0.0, 0.0], [1.0, 0.0]) || apart([0.0, 0.0], [0.0, 1.0]))
}
