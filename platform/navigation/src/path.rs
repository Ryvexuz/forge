//! A found way, and measuring along it.

use foundation::vec::Vec3;

use crate::geom::closest_on_segment;
use crate::geom::flat;
use crate::tile::PolyRef;

/// A point on the surface and the polygon it is on.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NavPoint {
    pub poly: PolyRef,
    pub position: Vec3,
}

/// A link taken on the way.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Hop {
    pub link: u64,
    pub from: Vec3,
    pub to: Vec3,
}

/// One polygon of a way, and the link that led into it, if walking did not.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Step {
    pub poly: PolyRef,
    pub hop: Option<Hop>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PathPoint {
    pub position: Vec3,
    /// The link that leads from here to the next point.
    pub link: Option<u64>,
}

/// A way over the surface, as the shortest line through the polygons found.
#[derive(Debug, Clone, PartialEq)]
pub struct Path {
    /// The corners to walk through, from the start on, with more points where
    /// the ground between two corners is not straight.
    pub points: Vec<PathPoint>,
    /// False when the goal cannot be reached: the way then ends at the point
    /// found that is closest to it.
    pub complete: bool,
    pub corridor: Vec<Step>,
}

impl Path {
    pub fn start(&self) -> Vec3 {
        self.points.first().map_or(Vec3::ZERO, |p| p.position)
    }

    pub fn end(&self) -> Vec3 {
        self.points.last().map_or(Vec3::ZERO, |p| p.position)
    }

    /// Metres from the first point to the last, links included.
    pub fn length(&self) -> f32 {
        self.points
            .windows(2)
            .map(|pair| pair[0].position.distance(pair[1].position))
            .sum()
    }

    /// The point `distance` metres along the way; its ends beyond them.
    pub fn point_at(&self, distance: f32) -> Vec3 {
        let mut left = distance.max(0.0);
        for pair in self.points.windows(2) {
            let (a, b) = (pair[0].position, pair[1].position);
            let length = a.distance(b);
            if left <= length && length > 0.0 {
                return a.lerp(b, left / length);
            }
            left -= length;
        }
        self.end()
    }

    /// How many metres along the way the point of it lies that is closest to
    /// `point`.
    pub fn distance_to(&self, point: Vec3) -> f32 {
        let mut walked = 0.0;
        let mut best = (f32::MAX, 0.0);
        for pair in self.points.windows(2) {
            let (a, b) = (pair[0].position, pair[1].position);
            let length = a.distance(b);
            let t = closest_on_segment(flat(a), flat(b), flat(point));
            let away = a.lerp(b, t).distance(point);
            if away < best.0 {
                best = (away, walked + length * t);
            }
            walked += length;
        }
        best.1
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathError {
    /// No ground within reach of the start.
    StartOffMesh,
    /// No ground within reach of the goal.
    GoalOffMesh,
}

impl std::fmt::Display for PathError {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(match self {
            Self::StartOffMesh => "no walkable ground at the start",
            Self::GoalOffMesh => "no walkable ground at the goal",
        })
    }
}

impl std::error::Error for PathError {}

/// What a straight walk over the surface ran into.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Wall {
    pub point: Vec3,
    /// Flat, pointing back onto the surface.
    pub normal: Vec3,
    /// How far along from the start to the target, 0 to 1.
    pub fraction: f32,
}
