//! When two moving shapes meet, and stopping what would have passed through something in a step.
//!
//! After Box3D's `distance.c` (`b3TimeOfImpact`), `shape.c` and `solver.c` (MIT, © Erin Catto).

use foundation::quat::DQuat;
use foundation::vec::DVec3;

use crate::body::Body;
use crate::distance::{Cloud, Place, cores_wide, exact};
use crate::manifold::Cache;
use crate::math::{Pose, Quat, Vec3, unit};
use crate::simd::{Wide, on_widest};
use crate::tuning::SLOP;

/// How something moves during a step: its centre straight on and evenly, and turning about it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sweep {
    /// The centre as the body sees it.
    pub local_centre: Vec3,
    pub centres: [Vec3; 2],
    pub turns: [Quat; 2],
}

impl Sweep {
    /// Of something that stays where it is.
    pub fn still(pose: &Pose) -> Self {
        Self {
            local_centre: Vec3::ZERO,
            centres: [pose.at; 2],
            turns: [pose.turn; 2],
        }
    }

    /// Of what the last step did to a body.
    pub fn of(body: &Body) -> Self {
        Self {
            local_centre: body.local_centre,
            centres: [body.last_centre, body.centre],
            turns: [body.last_turn, body.pose.turn],
        }
    }

    /// Where it is at a part of the way from 0 to 1.
    pub fn at(&self, part: f32) -> Pose {
        let [p, q] = self.turns;
        let there = if dot(p, q) < 0.0 { -part } else { part };
        let mix = |p: f32, q: f32| p * (1.0 - part) + q * there;
        let turn = unit(Quat::new(
            mix(p.w, q.w),
            mix(p.x, q.x),
            mix(p.y, q.y),
            mix(p.z, q.z),
        ));
        let centre = self.centre(part);
        Pose::new(centre - turn.rotate_vec(self.local_centre), turn)
    }

    pub fn centre(&self, part: f32) -> Vec3 {
        self.centres[0] * (1.0 - part) + self.centres[1] * part
    }
}

fn dot(p: Quat, q: Quat) -> f32 {
    p.w * q.w + p.x * q.x + p.y * q.y + p.z * q.z
}

/// A [`Sweep`] for exact work.
#[derive(Clone, Copy)]
pub(crate) struct Path {
    local_centre: DVec3,
    centres: [DVec3; 2],
    turns: [DQuat; 2],
    still: bool,
    first: Place,
}

impl From<&Sweep> for Path {
    fn from(sweep: &Sweep) -> Self {
        let [p, q] = sweep.turns.map(exact);
        let same = p.w * q.w + p.x * q.x + p.y * q.y + p.z * q.z;
        let q = if same < 0.0 {
            DQuat::new(-q.w, -q.x, -q.y, -q.z)
        } else {
            q
        };
        let mut path = Self {
            local_centre: sweep.local_centre.into(),
            centres: sweep.centres.map(DVec3::from),
            turns: [p, q],
            still: p == q,
            first: Place {
                at: DVec3::ZERO,
                turn: p.to_mat3(),
            },
        };
        path.first.at = path.centres[0] - path.first.way(path.local_centre);
        path
    }
}

impl Path {
    #[inline]
    pub fn at(&self, part: f64) -> Place {
        let mut place = self.first;
        if !self.still {
            let [p, q] = self.turns;
            let mix = |p: f64, q: f64| p + (q - p) * part;
            let turn = DQuat::new(mix(p.w, q.w), mix(p.x, q.x), mix(p.y, q.y), mix(p.z, q.z));
            place.turn = turn.to_mat3();
        }
        let centre = self.centres[0] + (self.centres[1] - self.centres[0]) * part;
        place.at = centre - place.way(self.local_centre);
        place
    }
}

/// Where two shapes met.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Impact {
    /// The part of the way after which they touched. Zero if they did from the beginning.
    pub part: f32,
    /// Of length one, from the first to the second; zero if they began inside each other.
    pub normal: Vec3,
    /// In the world.
    pub point: Vec3,
}

/// The first moment, before `most` of the way, at which `b` comes as close to `a` as things rest on each
/// other. `None` if they never do.
///
/// A corner that dips in and out again within one step while it turns may be missed. What is on the other
/// side at the end is not.
pub fn time_of_impact(
    a: &Cloud,
    sweep_a: &Sweep,
    b: &Cloud,
    sweep_b: &Sweep,
    most: f32,
) -> Option<Impact> {
    let gap = f64::from(SLOP).max(f64::from(a.radius) + f64::from(b.radius));
    let slack = 0.25 * f64::from(SLOP);
    meet(
        a,
        &sweep_a.into(),
        b,
        &sweep_b.into(),
        most.into(),
        [gap, slack],
    )
}

on_widest! {
    /// [`time_of_impact`] that ends when the points of both are so far apart, give or take so much.
    fn meet(a: &Cloud<'_>, path_a: &Path, b: &Cloud<'_>, path_b: &Path, most: f64, gap: [f64; 2]) -> Option<Impact> = meet_wide;
}

const MOST_ROUNDS: usize = 25;
const MOST_CUTS: usize = 50;

#[inline(always)]
fn meet_wide<W: Wide>(
    a: &Cloud<'_>,
    path_a: &Path,
    b: &Cloud<'_>,
    path_b: &Path,
    most: f64,
    [gap, slack]: [f64; 2],
) -> Option<Impact> {
    let mut cache = Cache::Nothing;
    let mut now = 0.0;
    let mut round = 0;
    loop {
        round += 1;
        let (place_a, place_b) = (path_a.at(now), path_b.at(now));
        let near = cores_wide::<W>(a, b, &place_a.seen(&place_b), &mut cache, f64::INFINITY);
        // The point halfway between the surfaces.
        let impact = |part: f64| {
            let (ra, rb) = (f64::from(a.radius), f64::from(b.radius));
            let middle = (near.a + near.b + near.normal * (ra - rb)) * 0.5;
            Some(Impact {
                part: part as f32,
                normal: place_a.way(near.normal).into(),
                point: place_a.point(middle).into(),
            })
        };
        // If it takes too long, which happens to a capsule that turns around the corner of a triangle,
        // this is still a moment at which nothing has passed yet.
        if near.gap <= gap + slack || round == MOST_ROUNDS {
            return impact(now);
        }

        // Along this direction they are apart now. Until when?
        let between = Between::new(a, path_a, b, path_b, &cache, place_a.way(near.normal), now);
        let mut then = most;
        for _ in 0..a.count() + b.count() {
            let (at_end, ends) = between.least::<W>(then);
            if at_end > gap + slack {
                return None;
            }
            if at_end >= gap - slack {
                now = then;
                break;
            }
            let at_start = between.of(ends, now);
            if at_start <= gap + slack {
                return impact(now);
            }
            then = between.cut(ends, [now, then], [at_start, at_end], gap, slack);
        }
    }
}

/// A direction that parts two shapes, which may turn with one of them or both.
#[derive(Clone, Copy)]
enum Direction {
    Fixed(DVec3),
    /// Square to a face of the first or the second.
    OfA(DVec3),
    OfB(DVec3),
    /// Square to an edge of each.
    Edges(DVec3, DVec3),
}

/// How far two shapes are apart along a direction, from moment to moment.
struct Between<'a> {
    a: &'a Cloud<'a>,
    b: &'a Cloud<'a>,
    path_a: &'a Path,
    path_b: &'a Path,
    direction: Direction,
    /// A point on the face, if the direction is that of one: always the farthest of that shape.
    face: DVec3,
}

/// All that are different, in front; the rest are repetitions.
fn different(all: [u8; 3], count: usize) -> ([u8; 3], usize) {
    let (mut found, mut n) = ([all[0]; 3], 1);
    for &i in &all[1..count] {
        if !found[..n].contains(&i) {
            found[n] = i;
            n += 1;
        }
    }
    (found, n)
}

impl<'a> Between<'a> {
    /// Out of the corners that were closest at the moment `now`, when `normal` parted the two.
    #[inline(always)]
    fn new(
        a: &'a Cloud<'a>,
        path_a: &'a Path,
        b: &'a Cloud<'a>,
        path_b: &'a Path,
        cache: &Cache,
        normal: DVec3,
        now: f64,
    ) -> Self {
        let mut between = Self {
            a,
            b,
            path_a,
            path_b,
            direction: Direction::Fixed(normal),
            face: DVec3::ZERO,
        };
        let Cache::Simplex {
            count,
            a: ia,
            b: ib,
            ..
        } = *cache
        else {
            return between;
        };
        let count = usize::from(count).clamp(1, 3);
        let (ia, of_a) = different([ia[0], ia[1], ia[2]], count);
        let (ib, of_b) = different([ib[0], ib[1], ib[2]], count);
        let (place_a, place_b) = (path_a.at(now), path_b.at(now));
        if of_a == 3 || of_b == 3 {
            let (of, i, place) = if of_a == 3 {
                (a, ia, place_a)
            } else {
                (b, ib, place_b)
            };
            let [p, q, r] = i.map(|i| of.point(i));
            let up = (q - p).cross(r - p);
            let length = up.length();
            if length <= 1e-10 * (q - p).length() * (r - p).length() {
                return between;
            }
            // Always from the first to the second.
            let side = place.way(up).dot(normal);
            let up = up * (1f64.copysign(side) / length);
            between.face = (p + q + r) * (1.0 / 3.0);
            between.direction = if of_a == 3 {
                Direction::OfA(up)
            } else {
                Direction::OfB(up)
            };
        } else if of_a == 2 && of_b == 2 {
            let edge = |of: &Cloud, i: [u8; 3]| {
                let edge = of.point(i[1]) - of.point(i[0]);
                edge * (1.0 / edge.length())
            };
            let (edge_a, mut edge_b) = (edge(a, ia), edge(b, ib));
            let cross = |a: &Place, b: &Place, eb| a.way(edge_a).cross(b.way(eb));
            let across = cross(&place_a, &place_b, edge_b);
            // Edges side by side have no direction of their own.
            let least = if count == 2 { 0.05 } else { 0.005 };
            if across.length() < least {
                return between;
            }
            if across.dot(normal) < 0.0 {
                edge_b = -edge_b;
            }
            // They must not pass over each other until the end, where the direction would turn around.
            let end = cross(&path_a.at(1.0), &path_b.at(1.0), edge_b);
            if end.dot(normal) > 0.0 {
                between.direction = Direction::Edges(edge_a, edge_b);
            }
        }
        between
    }

    #[inline(always)]
    fn way(&self, a: &Place, b: &Place) -> DVec3 {
        match self.direction {
            Direction::Fixed(way) => way,
            Direction::OfA(way) => a.way(way),
            Direction::OfB(way) => b.way(way),
            Direction::Edges(ea, eb) => {
                let way = a.way(ea).cross(b.way(eb));
                way * (1.0 / way.length())
            }
        }
    }

    /// The least that any two of their points are apart at a moment, and which two.
    #[inline(always)]
    fn least<W: Wide>(&self, part: f64) -> (f64, [DVec3; 2]) {
        let (a, b) = (self.path_a.at(part), self.path_b.at(part));
        let way = self.way(&a, &b);
        let end_a = match self.direction {
            Direction::OfA(_) => self.face,
            _ => self.a.point(self.a.farthest::<W>(a.way_in(way))),
        };
        let end_b = match self.direction {
            Direction::OfB(_) => self.face,
            _ => self.b.point(self.b.farthest::<W>(b.way_in(-way))),
        };
        ((b.point(end_b) - a.point(end_a)).dot(way), [end_a, end_b])
    }

    /// How far these two points are apart at a moment.
    #[inline(always)]
    fn of(&self, [end_a, end_b]: [DVec3; 2], part: f64) -> f64 {
        let (a, b) = (self.path_a.at(part), self.path_b.at(part));
        (b.point(end_b) - a.point(end_a)).dot(self.way(&a, &b))
    }

    /// When the two points are `gap` apart, between a moment when they are farther and one when they are
    /// closer. By turns it guesses that they move evenly and takes the middle, so it always gets there.
    #[inline(always)]
    fn cut(
        &self,
        ends: [DVec3; 2],
        [mut before, mut after]: [f64; 2],
        [mut far, mut close]: [f64; 2],
        gap: f64,
        slack: f64,
    ) -> f64 {
        for i in 0..MOST_CUTS {
            let part = if i % 2 == 0 {
                before + (gap - far) * (after - before) / (close - far)
            } else {
                0.5 * (before + after)
            };
            let now = self.of(ends, part);
            if (now - gap).abs() <= slack {
                return part;
            }
            if now > gap {
                (before, far) = (part, now);
            } else {
                (after, close) = (part, now);
            }
        }
        before
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::distance::tests::{corners_only, turn};
    use crate::distance::{cores, distance};
    use crate::hull::Hull;
    use crate::tree::tests::Dice;

    #[test]
    fn straight_and_simple() {
        let cube = Hull::cube(Vec3::splat(0.5)).expect("a box");
        let (wall, ball) = (Cloud::hull(&cube), Cloud::ball(Vec3::ZERO, 0.25));
        let still = Sweep::still(&Pose::IDENTITY);
        let mut sweep = Sweep::still(&Pose::new(Vec3::X * 10.75, Quat::IDENTITY));
        sweep.centres[1] = Vec3::X * -9.25;
        let hit = time_of_impact(&wall, &still, &ball, &sweep, 1.0).expect("it goes through");
        assert!((hit.part - 0.5).abs() < 1e-4 && hit.normal.approx_eq(Vec3::X, 1e-6));
        assert!(hit.point.approx_eq(Vec3::X * 0.5, 2e-3));
        assert_eq!(time_of_impact(&wall, &still, &ball, &sweep, 0.49), None);
        // A box stops a hair before, as boxes rest that far apart.
        let hit = time_of_impact(&wall, &still, &wall, &sweep, 1.0).expect("it goes through");
        let gap = 9.75 - hit.part * 20.0;
        assert!((gap - SLOP).abs() <= 0.3 * SLOP, "{gap}");
        // The other way around it is the same moment.
        let back = time_of_impact(&ball, &sweep, &wall, &still, 1.0).expect("it goes through");
        assert!((back.part - 0.5).abs() < 1e-4 && back.normal.approx_eq(-Vec3::X, 1e-6));
        // Past it.
        sweep.centres = sweep.centres.map(|c| c + Vec3::Y * 0.76);
        assert_eq!(time_of_impact(&wall, &still, &ball, &sweep, 1.0), None);
        // Inside from the beginning.
        let hit = time_of_impact(&wall, &still, &ball, &still, 1.0).expect("one in the other");
        assert_eq!((hit.part, hit.normal), (0.0, Vec3::ZERO));
    }

    /// Any two that move and turn, looked at in a thousand moments.
    #[test]
    fn agrees_with_looking_at_every_moment() {
        let mut dice = Dice::new(21);
        let (mut met, mut missed, mut dips) = (0, 0, 0);
        for round in 0..1500 {
            let size = [1.0, 0.1][round % 2];
            let hulls = [1.0, size].map(|s| {
                let half = Vec3::splat(0.55 * s) + dice.vec(0.5 * s);
                if dice.below(2) == 0 {
                    Hull::cube(half).expect("a box")
                } else {
                    corners_only((0..10).map(|_| dice.vec(1.0) * half).collect())
                }
            });
            let clouds = [0, 1].map(|i| {
                let s = [1.0, size][i];
                match dice.below(5) {
                    0 => Cloud::ball(dice.vec(s), 0.5 * s),
                    1 => Cloud::line(dice.vec(s), dice.vec(s), 0.3 * s),
                    2 => Cloud::triangle([dice.vec(s), dice.vec(s), dice.vec(s)]),
                    _ => Cloud::hull(&hulls[i]),
                }
            });
            // Towards each other, most of them.
            let from = dice.vec(4.0);
            let ways = [[from, dice.vec(1.0)], [-from, dice.vec(1.0)]];
            let mut sweeps = ways.map(|centres| {
                let from = turn(&mut dice);
                let by = dice.vec(0.4);
                Sweep {
                    local_centre: dice.vec(0.3),
                    centres,
                    turns: [from, crate::math::turned(from, by)],
                }
            });
            if round % 5 == 0 {
                sweeps[0] = Sweep::still(&sweeps[0].at(0.0));
            }
            let [a, b] = clouds;
            let gap_at = |part: f64| {
                let (pa, pb) = (
                    Path::from(&sweeps[0]).at(part),
                    Path::from(&sweeps[1]).at(part),
                );
                cores(&a, &b, &pa.seen(&pb), &mut Cache::Nothing, f64::INFINITY).gap
            };
            let gap = f64::from(SLOP.max(a.radius + b.radius));
            let slop = f64::from(SLOP);
            let found = time_of_impact(&a, &sweeps[0], &b, &sweeps[1], 1.0);
            let until = found.map_or(1.0, |hit| f64::from(hit.part));
            let mut least = f64::INFINITY;
            for i in 0..1000 {
                least = least.min(gap_at(until * f64::from(i) / 1000.0));
            }
            match found {
                Some(hit) if hit.part == 0.0 => continue,
                Some(_) => {
                    met += 1;
                    let there = gap_at(until);
                    assert!(
                        (there - gap).abs() < 0.3 * slop,
                        "{round}: {there} for {gap}"
                    );
                }
                None => missed += 1,
            }
            // They were not closer before, but for a corner that dipped in while it turned.
            if least < gap - 0.3 * slop {
                dips += 1;
                assert!(gap - least < 0.05, "{round}: {least} for {gap}");
            }
        }
        assert!(met > 250 && missed > 250, "{met} met, {missed} did not");
        assert!(dips * 50 < met, "{dips} dips of {met}");
    }

    /// Far away from zero it is as exact as the numbers of the poses.
    #[test]
    fn far_from_the_middle_of_the_world() {
        let cube = Hull::cube(Vec3::splat(0.5)).expect("a box");
        let far = Vec3::new(8000.0, -500.0, 3000.0);
        let still = Sweep::still(&Pose::new(far, Quat::IDENTITY));
        let mut sweep = Sweep::still(&Pose::new(far + Vec3::Y * 2.0, Quat::IDENTITY));
        sweep.centres[1].y -= 16.0;
        let cloud = Cloud::hull(&cube);
        let hit = time_of_impact(&cloud, &still, &cloud, &sweep, 1.0).expect("it falls on it");
        let pose = Pose::new(sweep.at(hit.part).at - far, Quat::IDENTITY);
        let gap = distance(&cloud, &cloud, &pose, &mut Cache::Nothing).gap;
        assert!((gap - SLOP).abs() < 0.3 * SLOP + 1e-3, "{gap}");
        assert!(hit.normal.approx_eq(Vec3::Y, 1e-6));
    }
}
