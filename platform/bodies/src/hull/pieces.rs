//! A convex solid with more corners than one hull may have, cut into several that fill it.
//!
//! All cuts go through the middle, so each piece reaches from there to its part of the outside, which
//! stays what it was. A shallow piece would come out at the back of a thin wall that it is a little in. As
//! colliders of one body the pieces are the solid; only where another body touches them can it matter
//! that there are several.

use foundation::vec::DVec3;

use super::build::build;
use super::{Hull, weigh};
use crate::math::Vec3;
use crate::shape::{Mass, ShapeError};
use crate::tuning::MOST_HULL;

/// What [`Hull::pieces`] makes of a solid.
#[derive(Debug, Clone, PartialEq)]
pub struct Pieces {
    pub hulls: Vec<Hull>,
    /// Of the whole, for a density of one. Give it to one of the pieces and nothing to the others.
    pub mass: Mass,
}

impl Hull {
    /// The hull of any points without leaving out corners: where [`Hull::of`] would, it is cut into
    /// pieces that have at most `most` corners, faces and edges each, 16 to [`MOST_HULL`]. One piece if
    /// it fits into one. Only a part that would get too thin by another cut stays whole and loses the
    /// corners that matter least, as in [`Hull::of`].
    pub fn pieces(points: &[Vec3], most: usize) -> Result<Pieces, ShapeError> {
        let most = most.clamp(16, MOST_HULL);
        let whole = Solid::of(points)?;
        if whole.edges.len() <= most {
            let hull = Self::with_at_most(points, most)?;
            let mass = Mass {
                mass: hull.volume,
                centre: hull.centre,
                inertia: hull.inertia,
            };
            return Ok(Pieces {
                hulls: vec![hull],
                mass,
            });
        }
        let faces = whole
            .faces
            .iter()
            .map(|f| f.iter().map(|&i| whole.corners[i]));
        let (mass, centre, inertia) = weigh(whole.corners[0], faces)?;
        let (mut hulls, mut waiting) = (Vec::new(), vec![(whole, None)]);
        // What is small enough is made at once, so that a cut that leaves something too thin is not taken.
        let sort = |solid: Solid| {
            let fits = solid.edges.len() <= most;
            let hull = fits.then(|| solid.hull());
            hull.transpose().map(|hull| (solid, hull))
        };
        while let Some((solid, hull)) = waiting.pop() {
            if let Some(hull) = hull {
                hulls.push(hull);
                continue;
            }
            let halves = solid.cuts(centre).into_iter().find_map(|way| {
                let [low, high] = solid.cut(centre, way);
                let half = |points: &[Vec3]| Solid::of(points).and_then(sort).ok();
                Some([half(&high)?, half(&low)?])
            });
            match halves {
                Some(halves) => waiting.extend(halves),
                None => hulls.push(Self::with_at_most(&solid.corners, most)?),
            }
        }
        let mass = Mass {
            mass,
            centre,
            inertia,
        };
        Ok(Pieces { hulls, mass })
    }
}

struct Solid {
    corners: Vec<Vec3>,
    /// The corners around each face.
    faces: Vec<Vec<usize>>,
    edges: Vec<[usize; 2]>,
}

impl Solid {
    /// With all corners, however many.
    fn of(points: &[Vec3]) -> Result<Self, ShapeError> {
        let (corners, faces) = build(points, usize::MAX, 0.0)?;
        let mut edges = Vec::new();
        for around in &faces {
            let next = around.iter().cycle().skip(1);
            // The face on the other side has it the other way round.
            edges.extend(
                around
                    .iter()
                    .zip(next)
                    .filter(|(a, b)| a < b)
                    .map(|(&a, &b)| [a, b]),
            );
        }
        Ok(Self {
            corners,
            faces,
            edges,
        })
    }

    fn hull(&self) -> Result<Hull, ShapeError> {
        let small = |around: &Vec<usize>| around.iter().map(|&i| i as u8).collect();
        let faces: Vec<_> = self.faces.iter().map(small).collect();
        Hull::from_faces(self.corners.clone(), &faces)
    }

    /// Which way planes through `centre` look that it can be cut with, best first: where the half with more
    /// edges has the fewest. None that would leave a half with as many as there are.
    fn cuts(&self, centre: Vec3) -> Vec<DVec3> {
        let away = |p: Vec3| DVec3::from(p - centre);
        let sum = self.corners.iter().fold(DVec3::ZERO, |m, &p| m + away(p));
        let size = self
            .corners
            .iter()
            .fold(0.0, |m: f64, &p| m.max(away(p).length()));
        // A piece that was cut before lies to one side. Then the planes stand along the way to it.
        let aside = sum.length() > 0.1 * size * self.corners.len() as f64;
        let ways: Vec<DVec3> = if aside {
            let out = sum.normalize();
            let least = [DVec3::X, DVec3::Y, DVec3::Z]
                .into_iter()
                .min_by(|a, b| a.dot(out).abs().total_cmp(&b.dot(out).abs()));
            let one = out.cross(least.unwrap_or(DVec3::X)).normalize();
            let other = out.cross(one);
            let ways = [
                [1.0, 0.0],
                [0.0, 1.0],
                [1.0, 1.0],
                [1.0, -1.0],
                [2.0, 1.0],
                [1.0, 2.0],
                [2.0, -1.0],
                [1.0, -2.0],
            ]
            .map(|[a, b]| one * a + other * b);
            // Half of the corners on each side.
            let halved = |way: DVec3| {
                let along = way.cross(out);
                let lean = |p: &Vec3| away(*p).dot(way) / away(*p).dot(out);
                let mut all: Vec<f64> = (self.corners.iter())
                    .filter(|p| away(**p).dot(out) > 0.1 * size)
                    .map(lean)
                    .collect();
                all.sort_by(f64::total_cmp);
                let lean = all.get(all.len() / 2)?;
                along.cross(out + way * *lean).try_normalize(1e-9)
            };
            ways.into_iter()
                .filter_map(|way| halved(way.normalize()))
                .collect()
        } else {
            vec![DVec3::X, DVec3::Y, DVec3::Z]
        };
        let mut found = Vec::new();
        for way in ways {
            let sides = self.sides(centre, way);
            let (mut low, mut high) = (0, 0);
            for [a, b] in self.edges.iter().map(|e| e.map(|i| sides[i])) {
                low += usize::from(a.min(b) < 0.0);
                high += usize::from(a.max(b) > 0.0);
            }
            // The cut makes a new edge on each face that it goes through.
            let through = |f: &&Vec<usize>| {
                f.iter().any(|&i| sides[i] < 0.0) && f.iter().any(|&i| sides[i] > 0.0)
            };
            let edges = low.max(high) + self.faces.iter().filter(through).count();
            if edges < self.edges.len() {
                found.push((edges, way));
            }
        }
        found.sort_by_key(|&(edges, _)| edges);
        found.into_iter().map(|(_, way)| way).collect()
    }

    /// How far each corner is in front of a plane through `centre`: zero if that is only rounding.
    fn sides(&self, centre: Vec3, way: DVec3) -> Vec<f64> {
        let far = self
            .corners
            .iter()
            .fold(centre.abs(), |m, p| m.max(p.abs()));
        let flat = 4.0 * f64::from(f32::EPSILON) * f64::from(far.x.max(far.y).max(far.z));
        let side = |&p: &Vec3| Some(DVec3::from(p - centre).dot(way)).filter(|d| d.abs() > flat);
        self.corners
            .iter()
            .map(|p| side(p).unwrap_or(0.0))
            .collect()
    }

    /// The corners of both halves.
    fn cut(&self, centre: Vec3, way: DVec3) -> [Vec<Vec3>; 2] {
        let sides = self.sides(centre, way);
        let mut new = Vec::new();
        for &[a, b] in &self.edges {
            if sides[a] * sides[b] < 0.0 {
                let [from, to] = [a, b].map(|i| DVec3::from(self.corners[i]));
                let part = sides[a] / (sides[a] - sides[b]);
                new.push(Vec3::from(from + (to - from) * part));
            }
        }
        [-1.0, 1.0].map(|front: f64| {
            let old = (0..self.corners.len()).filter(|&i| sides[i] * front >= 0.0);
            old.map(|i| self.corners[i])
                .chain(new.iter().copied())
                .collect()
        })
    }
}
