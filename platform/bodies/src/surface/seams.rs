//! Which way a surface may push where triangles meet.
//!
//! Between two triangles that lie flat side by side, or in a valley, nothing can touch the edge. If
//! a triangle alone is looked at, it seems to stick out there, and a wheel that rolls over it gets a
//! kick from nowhere. So a normal that is not the triangle's own counts only if the surface around
//! the edge or the corner leaves room for it.
//!
//! Follows the rules of Box3D's `mesh_contact.c` (MIT, © Erin Catto). What is beyond an edge comes
//! from [`Surface::beyond`] and is exact under any scale.

use super::triangle::{Between, Part, Spot, Triangle, level};
use crate::math::Vec3;
use crate::tuning::SLOP;

/// Sine of one degree: a normal may lean over by this much more.
pub const LEAN: f32 = 0.0175;
/// More triangles than this around a corner are not looked at.
const MOST_AROUND: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// The normal is right.
    Keep,
    /// The triangle on the other side has the right one.
    Leave,
    /// Only the triangle's own normal is right.
    Front,
    /// It points past the end of the surface.
    Drop,
}

/// What is on the other side of an edge.
enum Next {
    Nothing,
    /// A triangle with this normal that has the corner too.
    Same(Vec3),
    /// One that has the corner within its edge, and along that edge.
    Wide(Vec3, Vec3),
}

/// Triangles that know who is beside them.
pub trait Ground: Copy {
    /// Against the clock seen from the front.
    fn corners(&self, triangle: u32) -> [Vec3; 3];
    /// Of length one, out of the front.
    fn normal(&self, triangle: u32) -> Vec3;
    /// See [`super::Surface::beyond`].
    fn beyond(&self, triangle: u32, edge: usize) -> Option<(u32, usize)>;
}

/// A surface as a convex shape next to it sees it.
#[derive(Debug, Clone, Copy)]
pub struct Seams<'a, G> {
    pub ground: G,
    pub between: &'a Between,
}

impl<G: Ground> Seams<'_, G> {
    /// The normal of the triangle beyond an edge.
    pub fn beyond(&self, t: &Triangle, edge: usize) -> Option<Vec3> {
        let (other, _) = self.ground.beyond(t.here, edge)?;
        Some(self.between.back.mul_vec3(self.ground.normal(other)))
    }

    /// Along the triangle beyond an edge and away from the edge; where the surface ends straight
    /// down, as if there were a wall. With whether it ends.
    fn onward(&self, t: &Triangle, edge: usize) -> (Vec3, bool) {
        match self.beyond(t, edge) {
            Some(normal) => (t.edge(edge).normalize().cross(normal), false),
            None => (-t.plane.normal, true),
        }
    }

    /// Goes from triangle to triangle around a corner, once around or to both ends of the surface.
    /// `each` gets a triangle and its corners, the number of the corner in it, the edge that is crossed next and what
    /// is there. Stops and returns false as soon as `each` does.
    fn around(
        &self,
        t: &Triangle,
        corner: usize,
        mut each: impl FnMut(u32, &[Vec3; 3], usize, usize, Next) -> bool,
    ) -> bool {
        for step in [0, 2] {
            let (mut at, mut k) = (t.here, corner);
            for _ in 0..MOST_AROUND {
                let p = self.ground.corners(at);
                let edge = (k + step) % 3;
                let Some((next, over_there)) = self.ground.beyond(at, edge) else {
                    if !each(at, &p, k, edge, Next::Nothing) {
                        return false;
                    }
                    break;
                };
                let q = self.ground.corners(next);
                // The same edge runs the other way over there.
                let there = (over_there + 1 + step) % 3;
                let ends_here = q[there] != p[k];
                let what = if ends_here {
                    Next::Wide(
                        self.ground.normal(next),
                        q[(over_there + 1) % 3] - q[over_there],
                    )
                } else {
                    Next::Same(self.ground.normal(next))
                };
                if !each(at, &p, k, edge, what) {
                    return false;
                }
                if next == t.here {
                    return true;
                }
                if ends_here {
                    break;
                }
                (at, k) = (next, there);
            }
        }
        true
    }

    /// Whether a normal is among those that a corner alone can have: none of the edges from it
    /// leans towards the normal.
    fn corner_lets(&self, t: &Triangle, corner: usize, way: Vec3) -> bool {
        let way = self.between.turn.mul_vec3(way);
        self.around(t, corner, |at, p, k, _, next| {
            let edges = [p[(k + 1) % 3] - p[k], p[(k + 2) % 3] - p[k]];
            let leans = |e: Vec3| way.dot(e) > LEAN * e.length();
            let here = !edges.into_iter().any(leans);
            here && match next {
                Next::Nothing => way.dot(self.ground.normal(at)) >= -LEAN,
                Next::Same(_) => true,
                Next::Wide(_, along) => !leans(along) && !leans(-along),
            }
        })
    }

    /// Whether the surface sticks out at a corner, without any valley that leads to it.
    fn is_peak(&self, t: &Triangle, corner: usize) -> bool {
        let mut bends = false;
        let no_valley = self.around(t, corner, |at, p, _, edge, next| {
            let (Next::Same(other) | Next::Wide(other, _)) = next else {
                bends = true;
                return true;
            };
            let along = (p[(edge + 1) % 3] - p[edge]).normalize();
            let rises = along.cross(other).dot(self.ground.normal(at));
            bends |= rises < -LEAN;
            rises <= LEAN
        });
        no_valley && bends
    }

    /// Whether what is closest to a point far out along the normal is the corner.
    fn in_front_of_corner(t: &Triangle, corner: usize, normal: Vec3) -> bool {
        normal.dot(t.edge(corner)) <= 0.0 && normal.dot(t.edge((corner + 2) % 3)) >= 0.0
    }

    /// For the normal of an edge or a corner. Also returns the edge whose other side has a better
    /// claim to it.
    pub fn judge(&self, t: &Triangle, part: Part, normal: Vec3) -> (Verdict, Option<usize>) {
        let (edges, corner) = match part {
            Part::Edge(e) => ([e, e], None),
            Part::Corner(c) => ([c, (c + 2) % 3], Some(c)),
            _ => return (Verdict::Keep, None),
        };
        let edges = &edges[..1 + usize::from(corner.is_some())];
        let (mut fits, mut convex, mut owner) = (true, false, None);
        for &e in edges {
            let (onward, ends) = self.onward(t, e);
            let leans = normal.dot(onward) > LEAN;
            if leans && !ends && owner.is_none() {
                owner = Some(e);
            }
            fits &= !leans;
            convex |= t.plane.normal.dot(onward) < -LEAN;
        }
        let Some(corner) = corner else {
            let verdict = match (fits, convex, owner) {
                (true, ..) => Verdict::Keep,
                (_, true, None) => Verdict::Drop,
                (_, true, _) => Verdict::Leave,
                _ => Verdict::Front,
            };
            return (verdict, owner);
        };
        let ahead = Self::in_front_of_corner(t, corner, normal);
        let verdict = if (fits || ahead) && self.corner_lets(t, corner, normal) {
            Verdict::Keep
        } else if fits {
            if ahead {
                Verdict::Leave
            } else {
                Verdict::Front
            }
        } else if convex {
            if owner.is_none() {
                Verdict::Drop
            } else {
                Verdict::Leave
            }
        } else {
            Verdict::Front
        };
        (verdict, owner)
    }

    /// For the normal of a face of the hull. It counts if the deepest points lie on an edge or a
    /// corner of the triangle that lets it.
    pub fn judge_hull_face(&self, t: &Triangle, normal: Vec3, spots: &[Spot]) -> Verdict {
        if level(normal, t.plane.normal) {
            return Verdict::Keep;
        }
        let least = spots.iter().fold(f32::MAX, |m, s| m.min(s.gap));
        let (mut corners, mut edges, mut on_front) = (0u32, 0u32, false);
        for spot in spots.iter().filter(|s| s.gap <= least + SLOP) {
            // On the triangle instead of on the hull.
            let at = spot.at - normal * spot.gap;
            match on_which(t, at) {
                Part::Corner(c) => corners |= 1 << c,
                Part::Edge(e) => edges |= 1 << e,
                _ => on_front = true,
            }
        }
        if least < 0.0 {
            for corner in (0..3).filter(|c| corners >> c & 1 != 0) {
                if Self::in_front_of_corner(t, corner, normal)
                    && self.is_peak(t, corner)
                    && self.corner_lets(t, corner, normal)
                {
                    return Verdict::Keep;
                }
            }
        }
        if on_front {
            return Verdict::Front;
        }
        let part = if edges == 0 && corners.count_ones() == 1 {
            Part::Corner(corners.trailing_zeros() as usize)
        } else {
            let only = |e: usize| {
                let ends = 1 << e | 1 << ((e + 1) % 3);
                edges & !(1 << e) == 0 && corners & !ends == 0
            };
            match (0..3).find(|&e| only(e)) {
                Some(edge) => Part::Edge(edge),
                None => return Verdict::Front,
            }
        };
        let (sides, one) = match part {
            Part::Corner(c) => ([c, (c + 2) % 3], false),
            Part::Edge(e) => ([e, e], true),
            _ => return Verdict::Front,
        };
        for e in sides {
            let along = t.edge(e).normalize();
            // An edge pushes outwards and square to itself.
            if normal.dot(t.plane.normal.cross(along)) > LEAN
                || (one && normal.dot(along).abs() > LEAN)
            {
                return Verdict::Front;
            }
        }
        match self.judge(t, part, normal).0 {
            Verdict::Keep => Verdict::Keep,
            // If everyone left it to someone else, nothing would hold.
            _ => Verdict::Front,
        }
    }
}

/// Whether a point in the plane of a triangle is at one of its corners or edges, or within.
fn on_which(t: &Triangle, at: Vec3) -> Part {
    let mut near = [0; 3];
    let mut count = 0;
    for e in 0..3 {
        let inward = t.plane.normal.cross(t.edge(e)).normalize();
        if inward.dot(at - t.corners[e]) <= SLOP {
            near[count] = e;
            count += 1;
        }
    }
    match count {
        1 => {
            let (e, next) = (near[0], (near[0] + 1) % 3);
            if at.distance(t.corners[e]) <= SLOP {
                Part::Corner(e)
            } else if at.distance(t.corners[next]) <= SLOP {
                Part::Corner(next)
            } else {
                Part::Edge(e)
            }
        }
        // The corner that both have.
        2 if near == [0, 2, 0] => Part::Corner(0),
        2 => Part::Corner(near[1]),
        // A very small triangle is near everywhere.
        _ => Part::Front,
    }
}
