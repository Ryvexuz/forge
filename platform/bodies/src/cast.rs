//! Questions to one shape: where a ray meets it, how far another shape can go before it touches, whether
//! the two overlap, and which of its points is closest.
//!
//! Rays follow Box3D's `hull.c`, moving shapes its `distance.c` (`b3ShapeCast`, MIT, © Erin Catto), but
//! end where the shapes touch to within a hundredth of a millimetre.
//!
//! Surfaces answer rays from both sides. To shapes that move and whose middle is behind a triangle, that
//! triangle is not there, as in contacts.

use foundation::vec::DVec3;

use crate::NONE;
use crate::collide;
use crate::distance::{Apart, Cloud, Cores, Ends, Place, cores};
use crate::hull::Plane;
use crate::manifold::{Cache, LocalManifold};
use crate::math::{Aabb, Pose, Vec3, boxed};
use crate::shape::{Capsule, Shape, Sphere};
use crate::surface::Surface;

/// Where a ray or a moving shape met a shape.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Hit {
    /// How many times the given way it went until then: metres, if that has a length of one.
    pub part: f32,
    pub point: Vec3,
    /// Of length one and out of the shape that was met. Zero for a ray that begins in it.
    pub normal: Vec3,
    /// Of a surface, or [`NONE`].
    pub triangle: u32,
    /// It is a surface and was met from the side that holds nothing.
    pub behind: bool,
}

impl Hit {
    fn new(part: f64, point: DVec3, normal: DVec3) -> Self {
        Self {
            part: part as f32,
            point: point.into(),
            normal: normal.into(),
            triangle: NONE,
            behind: false,
        }
    }

    /// The same seen from outside of `pose`.
    pub(crate) fn out_of(self, pose: &Pose) -> Self {
        Self {
            point: pose.point(self.point),
            normal: pose.way(self.normal),
            ..self
        }
    }
}

/// How a shape moves until it meets something.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Cast {
    pub way: Vec3,
    /// How many times `way` it goes at most.
    pub most: f32,
    /// It counts as met when this close already.
    pub gap: f32,
    /// What it touches at the beginning stops it only if it goes further into it.
    pub may_leave: bool,
}

impl Cast {
    pub fn new(way: Vec3, most: f32) -> Self {
        Self {
            way,
            most,
            gap: 0.0,
            may_leave: false,
        }
    }
}

/// Which point of a shape is closest to another.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Near {
    /// Negative inside, for shapes with volume.
    pub gap: f32,
    pub point: Vec3,
    /// Of length one, from the shape towards the other point; zero if that is right on it.
    pub normal: Vec3,
    pub triangle: u32,
}

impl Shape {
    /// Where the ray from `from` to `from + way * most` meets it first. One that begins inside meets it
    /// there, after no way at all and without a normal; surfaces have no inside.
    pub fn ray(&self, from: Vec3, way: Vec3, most: f32) -> Option<Hit> {
        let (start, along) = (DVec3::from(from), DVec3::from(way));
        let (part, normal) = match self {
            Self::Sphere(s) => ray_sphere(s, start, along)?,
            Self::Capsule(c) => ray_capsule(c, start, along)?,
            Self::Hull(h) => ray_planes(&h.planes, start, along)?,
            Self::Large(h) => ray_planes(&h.planes, start, along)?,
            Self::Round(r) => r.ray(start, along)?,
            Self::Mesh { .. } | Self::Height(_) => {
                let hit = Surface::of(self)?.ray(from, way, most)?;
                return Some(Hit {
                    part: hit.part,
                    point: from + way * hit.part,
                    normal: hit.normal,
                    triangle: hit.triangle,
                    behind: hit.behind,
                });
            }
        };
        (part <= f64::from(most)).then(|| Hit::new(part, start + along * part, normal))
    }

    /// [`Shape::ray`] for a shape that stands somewhere.
    pub fn ray_at(&self, pose: &Pose, from: Vec3, way: Vec3, most: f32) -> Option<Hit> {
        let hit = self.ray(pose.point_in(from), pose.way_in(way), most)?;
        Some(Hit {
            point: from + way * hit.part,
            ..hit.out_of(pose)
        })
    }

    /// How far `mover`, which begins at `pose` and does not turn, gets before it meets this shape. All of
    /// it, the hit too, is seen from this shape.
    pub fn cast(&self, mover: &Self, pose: &Pose, cast: &Cast) -> Option<Hit> {
        let moving = Cloud::of(mover)?;
        if let Some(own) = Cloud::of(self) {
            return go(&own, &moving, pose, cast, || self.deepest(mover, pose));
        }
        let surface = Surface::of(self)?;
        let begin = boxed(mover.bounds(), pose);
        // Without an end it goes nowhere still along an axis that it does not move along.
        let by = |way: f32| if way == 0.0 { 0.0 } else { way * cast.most };
        let by = Vec3::new(by(cast.way.x), by(cast.way.y), by(cast.way.z));
        let area = begin.union(Aabb::new(begin.min + by, begin.max + by));
        let middle = pose.point(mover.bounds().center());
        let mut first: Option<Hit> = None;
        let mut near = Vec::new();
        surface.each_triangle(
            &clipped(&surface, area.expand(cast.gap)),
            &mut near,
            |triangle, corners| {
                let up = (corners[1] - corners[0]).cross(corners[2] - corners[0]);
                if up.dot(middle - corners[0]) < 0.0 {
                    return;
                }
                let most = first.map_or(cast.most, |hit| hit.part);
                let cast = Cast { most, ..*cast };
                let own = Cloud::triangle(corners);
                let up = || up.try_normalize(0.0);
                if let Some(hit) = go(&own, &moving, pose, &cast, up)
                    && first.is_none_or(|first| hit.part < first.part)
                {
                    first = Some(Hit { triangle, ..hit });
                }
            },
        );
        first
    }

    /// Whether `other`, which stands at `pose` in this shape, touches it or comes within `reach`.
    pub fn overlaps(&self, other: &Self, pose: &Pose, reach: f32) -> bool {
        self.apart(other, pose, reach).is_some()
    }

    /// How far `other`, which stands at `pose` in this shape, is from it, if that is not more than
    /// `most`. See [`Apart`] for what overlap means there.
    pub fn apart(&self, other: &Self, pose: &Pose, most: f32) -> Option<Apart> {
        match (Cloud::of(self), Cloud::of(other)) {
            (Some(own), Some(other)) => within(&own, &other, &pose.into(), most),
            (None, Some(other_cloud)) => {
                let area = boxed(other.bounds(), pose).expand(most);
                let place = pose.into();
                let mut near = Vec::new();
                let mut best: Option<Apart> = None;
                let surface = Surface::of(self)?;
                surface.each_triangle(&clipped(&surface, area), &mut near, |_, corners| {
                    let most = best.map_or(most, |b| b.gap);
                    let found = within(&Cloud::triangle(corners), &other_cloud, &place, most);
                    if let Some(found) = found
                        && best.is_none_or(|best| found.gap < best.gap)
                    {
                        best = Some(found);
                    }
                });
                best
            }
            (Some(_), None) => {
                // The other way around, and back.
                let found = other.apart(self, &pose.seen(&Pose::IDENTITY), most)?;
                Some(Apart {
                    gap: found.gap,
                    normal: -pose.way(found.normal),
                    a: pose.point(found.b),
                    b: pose.point(found.a),
                })
            }
            // Two surfaces have no volume that could be in each other.
            (None, None) => None,
        }
    }

    /// Its point closest to `to`, if that is not farther away than `most`.
    pub fn closest(&self, to: Vec3, most: f32) -> Option<Near> {
        let near = match self {
            Self::Hull(hull) => inside(&hull.planes, to),
            Self::Large(hull) => inside(&hull.planes, to),
            _ => None,
        };
        if near.is_some() {
            return near;
        }
        let point = Self::Sphere(Sphere {
            centre: to,
            radius: 0.0,
        });
        let mut triangle = NONE;
        let near = if let Some(surface) = Surface::of(self) {
            let (mut best, mut near): (Option<Apart>, _) = (None, Vec::new());
            let area = clipped(&surface, Aabb::new(to, to).expand(most));
            let ball = Cloud::ball(to, 0.0);
            surface.each_triangle(&area, &mut near, |number, corners| {
                let most = best.map_or(most, |b| b.gap);
                let own = Cloud::triangle(corners);
                let found = within(&own, &ball, &(&Pose::IDENTITY).into(), most);
                if let Some(found) = found
                    && best.is_none_or(|best| found.gap < best.gap)
                {
                    (best, triangle) = (Some(found), number);
                }
            });
            best?
        } else {
            self.apart(&point, &Pose::IDENTITY, most)?
        };
        Some(Near {
            gap: near.gap,
            point: near.a,
            normal: near.normal,
            triangle,
        })
    }

    /// The way out of this shape for something that is deep in it.
    fn deepest(&self, other: &Self, pose: &Pose) -> Option<Vec3> {
        let mut found = LocalManifold::default();
        let normal = if self.rank() >= other.rank() {
            collide::convex(self, other, pose, &mut Cache::Nothing, &mut found);
            found.normal
        } else {
            let back = pose.seen(&Pose::IDENTITY);
            collide::convex(other, self, &back, &mut Cache::Nothing, &mut found);
            -pose.way(found.normal)
        };
        (found.count > 0).then_some(normal)
    }
}

/// What of a box can have triangles in it, so that it has an end if the box has none.
fn clipped(surface: &Surface, area: Aabb) -> Aabb {
    let all = surface.bounds().expand(1.0);
    Aabb::new(area.min.max(all.min), area.max.min(all.max))
}

fn within(a: &Cloud, b: &Cloud, place: &Place, most: f32) -> Option<Apart> {
    let radii = f64::from(a.radius) + f64::from(b.radius);
    let found = cores(a, b, place, &mut Ends::default(), f64::from(most) + radii);
    let gap = found.gap - radii;
    (gap <= f64::from(most)).then(|| Apart::of(&found, a, b))
}

/// Closer than this to where it should be is good enough, in metres.
const CLOSE: f64 = 1e-5;
const MOST_ROUNDS: usize = 64;

/// Goes on by as much as the gap allows, looks again, and so on. `deepest` says which way is out if they
/// begin so deep in each other that the closest points do not.
fn go(
    own: &Cloud,
    moving: &Cloud,
    pose: &Pose,
    cast: &Cast,
    deepest: impl Fn() -> Option<Vec3>,
) -> Option<Hit> {
    let begin = Place::from(pose);
    let (way, most) = (DVec3::from(cast.way), f64::from(cast.most));
    let (own_radius, radius) = (f64::from(own.radius), f64::from(moving.radius));
    let target = own_radius + radius + f64::from(cast.gap);
    let mut ends = Ends::default();
    let mut place = begin;
    let mut part = 0.0;
    let mut last: Option<Cores> = None;
    for round in 0..MOST_ROUNDS {
        // Farther than it can go in what is left, it cannot meet it.
        let reach = target + CLOSE + way.length() * (most - part);
        let now = cores(own, moving, &place, &mut ends, reach);
        if now.gap > reach {
            return None;
        }
        let closing = -way.dot(now.normal);
        if now.gap <= target + CLOSE {
            if round > 0 {
                let normal = if now.gap > 0.0 {
                    now.normal
                } else {
                    last?.normal
                };
                let point = now.a + normal * own_radius;
                return Some(Hit::new(part, point, normal));
            }
            let normal = if now.gap > 0.0 {
                now.normal
            } else {
                deepest().map_or(DVec3::ZERO, DVec3::from)
            };
            if cast.may_leave && way.dot(normal) >= 0.0 && normal != DVec3::ZERO {
                return None;
            }
            // Halfway between the two surfaces, or in the middle of what they share.
            let point = (now.a + now.b + normal * (own_radius - radius)) * 0.5;
            return Some(Hit::new(0.0, point, normal));
        }
        if closing <= 0.0 {
            return None;
        }
        part += (now.gap - target) / closing;
        if part > most {
            return None;
        }
        place.at = begin.at + way * part;
        last = Some(now);
    }
    // It creeps along something round and is nearly there.
    let last = last?;
    let point = last.a + last.normal * own_radius;
    Some(Hit::new(part, point, last.normal))
}

fn ray_sphere(s: &Sphere, from: DVec3, way: DVec3) -> Option<(f64, DVec3)> {
    ray_ball(s.centre.into(), s.radius.into(), from, way)
}

fn ray_ball(centre: DVec3, radius: f64, from: DVec3, way: DVec3) -> Option<(f64, DVec3)> {
    let out = from - centre;
    let beyond = out.dot(out) - radius * radius;
    if beyond <= 0.0 {
        return Some((0.0, DVec3::ZERO));
    }
    let (square, along) = (way.dot(way), out.dot(way));
    if along >= 0.0 {
        return None;
    }
    // The point of the ray nearest to the centre, for keeping digits when it comes from far away.
    let nearest = out - way * (along / square);
    let inside = radius * radius - nearest.dot(nearest);
    if inside < 0.0 {
        return None;
    }
    let part = (-along - (inside * square).sqrt()) / square;
    let normal = (out + way * part) * (1.0 / radius);
    Some((part.max(0.0), normal))
}

fn ray_capsule(c: &Capsule, from: DVec3, way: DVec3) -> Option<(f64, DVec3)> {
    let (a, b, radius) = (DVec3::from(c.a), DVec3::from(c.b), f64::from(c.radius));
    let (axis, out) = (b - a, from - a);
    let square = axis.dot(axis);
    let mut best = ray_ball(a, radius, from, way);
    let mut take = |other: Option<(f64, DVec3)>| {
        if let Some(other) = other
            && best.is_none_or(|best| other.0 < best.0)
        {
            best = Some(other);
        }
    };
    take(ray_ball(b, radius, from, way));
    if square > 0.0 {
        // What of both is square to the axis: a circle and a line.
        let flat = |v: DVec3| v - axis * (v.dot(axis) / square);
        let (flat_out, flat_way) = (flat(out), flat(way));
        if let Some((part, normal)) = ray_ball(DVec3::ZERO, radius, flat_out, flat_way) {
            let along = (out + way * part).dot(axis);
            if (0.0..=square).contains(&along) {
                take(Some((part, normal)));
            }
        }
    }
    best
}

/// Where a line enters a convex shape with these faces, and through which.
pub(crate) fn ray_planes(planes: &[Plane], from: DVec3, way: DVec3) -> Option<(f64, DVec3)> {
    let (mut enter, mut leave) = (0.0, f64::INFINITY);
    let mut face = DVec3::ZERO;
    for plane in planes {
        let normal = DVec3::from(plane.normal);
        let left = f64::from(plane.offset) - normal.dot(from);
        let speed = normal.dot(way);
        if speed < 0.0 {
            // From outside of this face to behind it.
            if left < enter * speed {
                enter = left / speed;
                face = normal;
            }
        } else if speed > 0.0 {
            leave = f64::min(leave, left / speed);
        } else if left < 0.0 {
            return None;
        }
        if leave < enter {
            return None;
        }
    }
    Some((enter, face))
}

/// The way out of a hull for a point in it: through the nearest face.
fn inside(planes: &[Plane], to: Vec3) -> Option<Near> {
    let mut best = (f32::NEG_INFINITY, Vec3::ZERO);
    for plane in planes {
        let gap = plane.distance(to);
        if gap > 0.0 {
            return None;
        }
        if gap > best.0 {
            best = (gap, plane.normal);
        }
    }
    let (gap, normal) = best;
    Some(Near {
        gap,
        point: to - normal * gap,
        normal,
        triangle: NONE,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::distance::tests::turn;
    use crate::hull::Hull;
    use crate::surface::{Height, Mesh};
    use crate::tree::tests::Dice;

    pub fn any(dice: &mut Dice) -> Shape {
        match dice.below(4) {
            0 => Shape::Sphere(Sphere {
                centre: dice.vec(0.3),
                radius: dice.range(0.05, 1.0),
            }),
            1 => Shape::Capsule(Capsule {
                a: dice.vec(1.0),
                b: dice.vec(1.0),
                radius: dice.range(0.05, 0.5),
            }),
            _ => {
                let half = Vec3::splat(0.55) + dice.vec(0.5);
                Shape::Hull(Hull::cube(half).expect("a box").into())
            }
        }
    }

    fn gap(a: &Shape, b: &Shape, pose: &Pose) -> f32 {
        a.apart(b, pose, f32::INFINITY).expect("both are solid").gap
    }

    fn dot(at: Vec3) -> Shape {
        Shape::Sphere(Sphere {
            centre: at,
            radius: 0.0,
        })
    }

    /// Where a ray ends it is on the surface, and nowhere before; one that misses is never inside.
    #[test]
    fn rays_end_on_the_surface() {
        let mut dice = Dice::new(31);
        let (mut hits, mut misses) = (0, 0);
        for round in 0..3000 {
            let shape = any(&mut dice);
            let from = dice.vec(4.0);
            let way = dice.vec(0.8) - from;
            let gap_at = |part: f32| gap(&shape, &dot(from + way * part), &Pose::IDENTITY);
            let hit = shape.ray(from, way, 2.0);
            if gap_at(0.0) < -1e-6 || gap_at(0.0) == 0.0 && hit.is_some_and(|h| h.part == 0.0) {
                let hit = hit.expect("it begins inside");
                assert_eq!((hit.part, hit.normal), (0.0, Vec3::ZERO), "{round}");
                continue;
            }
            let until = hit.map_or(2.0, |hit| hit.part);
            for i in 0..100 {
                assert!(gap_at(until * i as f32 * 0.01) > -1e-5, "{round}");
            }
            let Some(hit) = hit else {
                misses += 1;
                continue;
            };
            hits += 1;
            assert!(gap_at(hit.part).abs() < 1e-5, "{round}: {hit:?}");
            assert!((hit.normal.length() - 1.0).abs() < 1e-5 && hit.normal.dot(way) <= 0.0);
            // A little out along the normal it is that far away.
            let out = gap(&shape, &dot(hit.point + hit.normal * 0.01), &Pose::IDENTITY);
            assert!((out - 0.01).abs() < 1e-4, "{round}: {out}");
            // It is met just as well when it ends there, and not when it ends before.
            assert!(shape.ray(from, way, hit.part + 1e-5).is_some());
            assert!(shape.ray(from, way, hit.part - 1e-5).is_none());
        }
        assert!(hits > 1000 && misses > 300, "{hits} hits, {misses} misses");
    }

    #[test]
    fn a_ray_from_two_kilometres_away() {
        let ball = Shape::Sphere(Sphere {
            centre: Vec3::ZERO,
            radius: 0.1,
        });
        for (aside, meets) in [(0.0999, true), (0.1001, false)] {
            let from = Vec3::new(-2000.0, aside, 0.0);
            assert_eq!(ball.ray(from, Vec3::X, 3000.0).is_some(), meets);
        }
    }

    /// Where a moving shape stops it just touches, and nowhere before.
    #[test]
    fn moving_shapes_stop_where_they_touch() {
        let mut dice = Dice::new(32);
        let (mut hits, mut misses) = (0, 0);
        for round in 0..2000 {
            let (own, mover) = (any(&mut dice), any(&mut dice));
            let pose = Pose::new(dice.vec(5.0), turn(&mut dice));
            let mut cast = Cast::new(dice.vec(1.5) - pose.at, 2.0);
            cast.gap = [0.0, 0.05][round % 2];
            let at = |part: f32| Pose::new(pose.at + cast.way * part, pose.turn);
            let begins = gap(&own, &mover, &pose);
            let hit = own.cast(&mover, &pose, &cast);
            if begins <= cast.gap {
                assert_eq!(hit.expect("they touch").part, 0.0);
                continue;
            }
            let until = hit.map_or(2.0, |hit| hit.part);
            for i in 0..100 {
                let gap = gap(&own, &mover, &at(until * i as f32 * 0.01));
                assert!(gap > cast.gap - 2e-5, "{round}: {gap}");
            }
            let Some(hit) = hit else {
                misses += 1;
                continue;
            };
            hits += 1;
            let there = gap(&own, &mover, &at(hit.part));
            assert!((there - cast.gap).abs() < 3e-5, "{round}: {there}");
            assert!(hit.normal.dot(cast.way) <= 0.0);
            let on = own.closest(hit.point, 1.0).expect("it is near").gap;
            assert!(on.abs() < 3e-5, "{round}: the point is {on} off");
        }
        assert!(hits > 800 && misses > 200, "{hits} hits, {misses} misses");
    }

    /// Who begins in something is told which way is out, and may go that way if asked.
    #[test]
    fn out_of_what_it_begins_in() {
        let cube = |half| Shape::Hull(Hull::cube(half).expect("a box").into());
        let (own, mover) = (cube(Vec3::splat(1.0)), cube(Vec3::splat(0.25)));
        let ball = Shape::Sphere(Sphere {
            centre: Vec3::ZERO,
            radius: 0.25,
        });
        let pose = Pose::new(Vec3::new(0.1, 1.1, 0.0), crate::math::Quat::IDENTITY);
        for mover in [mover, ball] {
            for (way, stops) in [(Vec3::Y, false), (-Vec3::Y, true)] {
                let mut cast = Cast::new(way, 5.0);
                let hit = own.cast(&mover, &pose, &cast).expect("it begins in it");
                assert_eq!(hit.part, 0.0);
                assert!(hit.normal.approx_eq(Vec3::Y, 1e-5), "{hit:?}");
                cast.may_leave = true;
                assert_eq!(own.cast(&mover, &pose, &cast).is_some(), stops);
            }
        }
    }

    /// Every triangle by itself gives the same as all of them together.
    #[test]
    fn surfaces_answer_like_their_triangles() {
        let mut dice = Dice::new(33);
        let heights: Vec<f32> = (0..64).map(|_| dice.range(-0.4, 0.4)).collect();
        let hills = Height::new(&heights, 8, Vec3::new(7.0, 1.0, 7.0)).expect("hills");
        let corners: Vec<Vec3> = (0..60).map(|_| dice.vec(3.0)).collect();
        let triangles: Vec<[u32; 3]> = (0..20).map(|i| [3 * i, 3 * i + 1, 3 * i + 2]).collect();
        let loose = Mesh::new(&corners, &triangles).expect("some triangles");
        let scale = Vec3::new(1.0, 0.7, 1.2);
        let mesh = Shape::Mesh {
            mesh: loose.into(),
            scale,
        };
        let (mut hits, mut near_ones) = (0, 0);
        for shape in [Shape::Height(hills.into()), mesh] {
            let surface = Surface::of(&shape).expect("a surface");
            let all: Vec<_> = (0..surface.triangles())
                .map(|t| surface.corners(t))
                .collect();
            for round in 0..400 {
                let mover = any(&mut dice);
                let pose = Pose::new(dice.vec(4.0) + Vec3::Y * 3.0, turn(&mut dice));
                let cast = Cast::new(dice.vec(2.0) - pose.at, 1.5);
                let moving = Cloud::of(&mover).expect("it is solid");
                let middle = pose.point(mover.bounds().center());
                let single = |corners: &[Vec3; 3]| {
                    let up = (corners[1] - corners[0]).cross(corners[2] - corners[0]);
                    let front = up.dot(middle - corners[0]) >= 0.0;
                    let own = Cloud::triangle(*corners);
                    let hit = front.then(|| go(&own, &moving, &pose, &cast, || None));
                    hit.flatten().map(|hit| hit.part)
                };
                let expected = all.iter().filter_map(single).fold(f32::INFINITY, f32::min);
                let found = shape.cast(&mover, &pose, &cast);
                let part = found.map_or(f32::INFINITY, |hit| hit.part);
                hits += usize::from(found.is_some());
                assert!(
                    part == expected || (part - expected).abs() < 1e-5,
                    "{round}"
                );

                let gaps = all.iter().map(|corners| {
                    let own = Cloud::triangle(*corners);
                    let found = within(&own, &moving, &(&pose).into(), f32::INFINITY);
                    found.expect("there is no end").gap
                });
                let expected = gaps.fold(f32::INFINITY, f32::min);
                let found = shape.apart(&mover, &pose, 1.0);
                near_ones += usize::from(found.is_some());
                assert_eq!(found.is_some(), expected <= 1.0, "{round}");
                assert_eq!(shape.overlaps(&mover, &pose, 0.0), expected <= 0.0);
                if let Some(found) = found {
                    assert!((found.gap - expected).abs() < 1e-5, "{round}");
                    let back = mover.apart(&shape, &pose.seen(&Pose::IDENTITY), 1.0);
                    let back = back.expect("it is as near from there");
                    assert!((back.gap - expected).abs() < 1e-5, "{round}");
                    assert!(
                        pose.way(back.normal).approx_eq(-found.normal, 1e-3),
                        "{round}"
                    );
                }
            }
        }
        assert!(hits > 200 && near_ones > 200, "{hits} {near_ones}");
    }

    #[test]
    fn without_an_end() {
        let heights = [0.0; 9];
        let flat = Height::new(&heights, 3, Vec3::new(8.0, 1.0, 8.0)).expect("flat ground");
        let cube = Shape::Hull(Hull::cube(Vec3::splat(0.5)).expect("a box").into());
        let pose = Pose::new(Vec3::new(1.0, 100.5, 1.5), crate::math::Quat::IDENTITY);
        for ground in [Shape::Height(flat.into()), cube.clone()] {
            let pose = match ground {
                Shape::Height(_) => pose,
                _ => Pose::new(Vec3::Y * 101.0, pose.turn),
            };
            let hit = ground.cast(&cube, &pose, &Cast::new(-Vec3::Y, f32::INFINITY));
            assert!((hit.expect("it falls on it").part - 100.0).abs() < 1e-4);
            let hit = ground.ray(pose.at, -Vec3::Y, f32::INFINITY);
            assert!((hit.expect("it is below").part - 100.5).abs() < 1e-4);
            assert_eq!(
                ground.cast(&cube, &pose, &Cast::new(Vec3::Y, f32::INFINITY)),
                None
            );
        }
    }

    #[test]
    fn the_closest_point_of_a_shape() {
        let cube = Shape::Hull(Hull::cube(Vec3::new(1.0, 2.0, 3.0)).expect("a box").into());
        let near = cube
            .closest(Vec3::new(3.0, 0.5, 0.0), 5.0)
            .expect("it is near");
        assert_eq!((near.gap, near.point), (2.0, Vec3::new(1.0, 0.5, 0.0)));
        assert_eq!(cube.closest(Vec3::X * 3.0, 1.9), None);
        let near = cube
            .closest(Vec3::new(0.25, 0.5, 0.0), 5.0)
            .expect("it is in it");
        assert_eq!((near.gap, near.point), (-0.75, Vec3::new(1.0, 0.5, 0.0)));
        assert_eq!(near.normal, Vec3::X);
    }
}
