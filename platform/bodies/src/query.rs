//! Questions to everything there is: what a ray or a moving shape meets, what is in a place, what is
//! closest.
//!
//! Who asks says which colliders count, with a function: `|_, collider| !collider.sensor` for all that
//! holds things. Of two that are met at the same moment, or are equally close, the one with the lower
//! number is given, so that the answer never depends on how the trees grew: not even its last bit, as
//! what stands may be looked for in one of two trees, and when the second is ready is up to the threads.
//!
//! A question with something in it that is not a number, or from farther away than anything can be
//! ([`crate::tuning::MOST_GIVEN`]), is answered with nothing. How far to look may be endless.

use threads::Pool;

use crate::body::Body;
use crate::broad::Broad;
use crate::cast::{Cast, Hit, Near};
use crate::collider::Collider;
use crate::distance::Apart;
use crate::eights::{Eights, PACKET, Packet};
use crate::math::{Aabb, Pose, Vec3, boxed, usable_vec};
use crate::shape::Shape;
use crate::shared::fetch_whole;
use crate::tree::Line;

/// Boxes are met this much earlier than what is in them, so that rounding hides nobody.
const EARLIER: f32 = 1e-4;

/// How far to ask when something was met at `now` already and `most` is the end: `slack` farther than that.
/// What meets at the same moment would else be turned away by rounding or not, depending on who
/// was asked first.
#[inline]
fn past(now: f32, most: f32, slack: f32) -> f32 {
    (now + now.abs() * (8.0 * f32::EPSILON) + slack).min(most)
}

/// Whether something can be asked from `from` along `way`.
#[inline]
fn can_go(from: Vec3, way: Vec3, most: f32) -> bool {
    usable_vec(from) && way.length_sq().is_finite() && !most.is_nan()
}

/// The box around a shape where it is asked for, if both can be reckoned with.
#[inline]
fn asked(shape: &Shape, pose: &Pose) -> Option<Aabb> {
    let area = boxed(shape.bounds(), pose);
    (usable_vec(area.min) && usable_vec(area.max)).then_some(area)
}

/// All colliders and where they are.
#[derive(Clone, Copy)]
pub struct Space<'a> {
    pub colliders: &'a [Collider],
    pub bodies: &'a [Body],
    pub broad: &'a Broad,
}

/// What was met, and where.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Found {
    pub collider: u32,
    pub hit: Hit,
}

/// One of many that are asked for together.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ray {
    pub from: Vec3,
    pub way: Vec3,
    /// How many times `way` it goes at most.
    pub most: f32,
    /// The answer.
    pub found: Option<Found>,
}

impl Ray {
    pub fn new(from: Vec3, way: Vec3, most: f32) -> Self {
        Self {
            from,
            way,
            most,
            found: None,
        }
    }

    /// The same, or one that meets nothing if this one cannot be asked.
    fn sound(&self) -> Self {
        if can_go(self.from, self.way, self.most) {
            *self
        } else {
            Self::new(Vec3::ZERO, Vec3::X, -1.0)
        }
    }

    fn line(&self) -> Line {
        Line::new(self.from, self.way, Vec3::splat(EARLIER))
    }
}

impl Space<'_> {
    fn pose(&self, collider: &Collider) -> &Pose {
        &self.bodies[collider.body as usize].pose
    }

    /// The first thing that a ray meets. See [`Shape::ray`] for one that begins inside of something.
    pub fn ray(
        &self,
        from: Vec3,
        way: Vec3,
        most: f32,
        wants: impl Fn(u32, &Collider) -> bool,
    ) -> Option<Found> {
        let ray = Ray::new(from, way, most).sound();
        self.first(&ray.line(), ray.most, |index, most| {
            self.ray_at(&ray, index, most, &wants)
        })
    }

    #[inline]
    fn ray_at(
        &self,
        ray: &Ray,
        index: u32,
        most: f32,
        wants: &impl Fn(u32, &Collider) -> bool,
    ) -> Option<Hit> {
        let collider = &self.colliders[index as usize];
        if !wants(index, collider) {
            return None;
        }
        let most = past(most, ray.most, 0.0);
        (collider.shape).ray_at(self.pose(collider), ray.from, ray.way, most)
    }

    /// Whether a ray meets anything at all, which is quicker than what it meets first.
    pub fn ray_meets(
        &self,
        from: Vec3,
        way: Vec3,
        most: f32,
        wants: impl Fn(u32, &Collider) -> bool,
    ) -> bool {
        if !can_go(from, way, most) {
            return false;
        }
        let line = Line::new(from, way, Vec3::splat(EARLIER));
        let mut meets = false;
        self.broad.along(&line, most, |index, most| {
            let collider = &self.colliders[index as usize];
            meets = wants(index, collider)
                && (collider.shape)
                    .ray_at(self.pose(collider), from, way, most)
                    .is_some();
            if meets { -1.0 } else { most }
        });
        meets
    }

    /// Everything that a ray meets, each collider once, in the order in which it comes to them.
    pub fn ray_all(
        &self,
        from: Vec3,
        way: Vec3,
        most: f32,
        wants: impl Fn(u32, &Collider) -> bool,
        found: &mut Vec<Found>,
    ) {
        found.clear();
        if !can_go(from, way, most) {
            return;
        }
        let line = Line::new(from, way, Vec3::splat(EARLIER));
        self.broad.along(&line, most, |index, most| {
            let collider = &self.colliders[index as usize];
            if wants(index, collider) {
                let hit = (collider.shape).ray_at(self.pose(collider), from, way, most);
                found.extend(hit.map(|hit| Found {
                    collider: index,
                    hit,
                }));
            }
            most
        });
        in_order(found);
    }

    /// [`Space::ray`] for each of them, in much less time than one by one, with the answers written into
    /// them.
    pub fn rays(
        &self,
        pool: &Pool,
        rays: &mut [Ray],
        wants: impl Fn(u32, &Collider) -> bool + Sync,
    ) {
        let eights = self.broad.eights(rays.len() as u32);
        let (packets, rest) = rays.as_chunks_mut::<PACKET>();
        pool.change(packets, 1, |rays| {
            if let Some(eights) = eights {
                self.packet(eights, rays, &wants);
            } else {
                for ray in rays {
                    ray.found = self.ray(ray.from, ray.way, ray.most, &wants);
                }
            }
        });
        for ray in rest {
            ray.found = self.ray(ray.from, ray.way, ray.most, &wants);
        }
    }

    /// While one of them waits for something out of memory, the others go on.
    fn packet(
        &self,
        eights: &Eights,
        given: &mut [Ray; PACKET],
        wants: &impl Fn(u32, &Collider) -> bool,
    ) {
        let rays = given.each_ref().map(Ray::sound);
        let lines = rays.each_ref().map(Ray::line);
        let mut firsts = rays.each_ref().map(|ray| First::new(ray.most));
        let mut packet = Packet::new(rays.each_ref().map(|ray| ray.most));
        loop {
            let (found, count) = packet.go(eights, &lines);
            let found = &found[..count];
            if found.is_empty() {
                break;
            }
            for &(_, index) in found {
                fetch_whole(&self.colliders[index as usize]);
            }
            for &(_, index) in found {
                let collider = &self.colliders[index as usize];
                fetch_whole(self.pose(collider));
                if let Shape::Hull(hull) = &collider.shape {
                    fetch_whole(&**hull);
                }
            }
            for &(ray, index) in found {
                let ray = usize::from(ray);
                let first = &mut firsts[ray];
                first.take(index, self.ray_at(&rays[ray], index, first.most, wants));
                packet.set_most(ray, first.most);
            }
        }
        for (i, first) in firsts.iter_mut().enumerate() {
            self.broad
                .along_moving(&lines[i], first.most, |index, most| {
                    first.take(index, self.ray_at(&rays[i], index, most, wants))
                });
            given[i].found = first.found;
        }
    }

    /// The first thing that a shape meets which begins at `pose` and moves without turning.
    pub fn cast(
        &self,
        mover: &Shape,
        pose: &Pose,
        cast: &Cast,
        wants: impl Fn(u32, &Collider) -> bool,
    ) -> Option<Found> {
        let line = line_of(mover, pose, cast)?;
        // As long as nothing goes anywhere the way has no length, and then only its end counts.
        let slack = EARLIER / cast.way.length();
        self.first(&line, cast.most, |index, most| {
            let most = past(most, cast.most, slack);
            self.cast_at(mover, pose, &Cast { most, ..*cast }, index, &wants)
        })
    }

    /// Everything that a shape meets on its way, each collider once, in the order in which it comes to
    /// them, as if none of them stopped it.
    pub fn cast_all(
        &self,
        mover: &Shape,
        pose: &Pose,
        cast: &Cast,
        wants: impl Fn(u32, &Collider) -> bool,
        found: &mut Vec<Found>,
    ) {
        found.clear();
        let Some(line) = line_of(mover, pose, cast) else {
            return;
        };
        self.broad.along(&line, cast.most, |index, most| {
            let hit = self.cast_at(mover, pose, cast, index, &wants);
            found.extend(hit.map(|hit| Found {
                collider: index,
                hit,
            }));
            most
        });
        in_order(found);
    }

    fn cast_at(
        &self,
        mover: &Shape,
        pose: &Pose,
        cast: &Cast,
        index: u32,
        wants: &impl Fn(u32, &Collider) -> bool,
    ) -> Option<Hit> {
        let collider = &self.colliders[index as usize];
        if !wants(index, collider) {
            return None;
        }
        let place = self.pose(collider);
        let way = place.way_in(cast.way);
        let hit = (collider.shape).cast(mover, &place.seen(pose), &Cast { way, ..*cast })?;
        Some(hit.out_of(place))
    }

    /// All colliders that a shape at `pose` touches or comes within `reach` of, in rising order.
    pub fn overlaps(
        &self,
        shape: &Shape,
        pose: &Pose,
        reach: f32,
        wants: impl Fn(u32, &Collider) -> bool,
        found: &mut Vec<u32>,
    ) {
        found.clear();
        let Some(area) = asked(shape, pose).filter(|_| !reach.is_nan()) else {
            return;
        };
        self.inside(&area.expand(reach + EARLIER), found, |index, collider| {
            wants(index, collider) && {
                let place = self.pose(collider);
                collider.shape.overlaps(shape, &place.seen(pose), reach)
            }
        });
    }

    /// All colliders whose boxes overlap `area`, in rising order. The boxes are as small as they can be
    /// for how the colliders stand now.
    pub fn in_box(
        &self,
        area: &Aabb,
        wants: impl Fn(u32, &Collider) -> bool,
        found: &mut Vec<u32>,
    ) {
        self.inside(area, found, |index, collider| {
            wants(index, collider)
                && boxed(collider.shape.bounds(), self.pose(collider)).overlaps(*area)
        });
    }

    fn inside(&self, area: &Aabb, found: &mut Vec<u32>, wants: impl Fn(u32, &Collider) -> bool) {
        found.clear();
        for tree in self.broad.trees() {
            tree.overlapping(area, |index| {
                if wants(index, &self.colliders[index as usize]) {
                    found.push(index);
                }
                true
            });
        }
        found.sort_unstable();
    }

    /// The closest point of anything, not farther away than `most`, and whose it is. Inside of something
    /// it is the nearest way out, and whatever is deepest around counts as closest.
    pub fn closest(
        &self,
        to: Vec3,
        most: f32,
        wants: impl Fn(u32, &Collider) -> bool,
    ) -> Option<(u32, Near)> {
        if !can_go(to, Vec3::ZERO, most) {
            return None;
        }
        let area = Aabb::new(to, to);
        self.nearest(
            &area,
            most,
            |near: &Near| near.gap,
            |index, most| {
                let collider = &self.colliders[index as usize];
                let place = self.pose(collider);
                let near = wants(index, collider)
                    .then(|| collider.shape.closest(place.point_in(to), most))??;
                Some(Near {
                    point: place.point(near.point),
                    normal: place.way(near.normal),
                    ..near
                })
            },
        )
    }

    /// What a shape at `pose` is closest to, not farther away than `most`. In the answer that is the first
    /// and the shape the second.
    pub fn closest_to(
        &self,
        shape: &Shape,
        pose: &Pose,
        most: f32,
        wants: impl Fn(u32, &Collider) -> bool,
    ) -> Option<(u32, Apart)> {
        let area = asked(shape, pose).filter(|_| !most.is_nan())?;
        self.nearest(
            &area,
            most,
            |apart: &Apart| apart.gap,
            |index, most| {
                let collider = &self.colliders[index as usize];
                let place = self.pose(collider);
                let apart = wants(index, collider)
                    .then(|| collider.shape.apart(shape, &place.seen(pose), most))??;
                Some(Apart {
                    gap: apart.gap,
                    normal: place.way(apart.normal),
                    a: place.point(apart.a),
                    b: place.point(apart.b),
                })
            },
        )
    }

    fn nearest<T: Copy>(
        &self,
        area: &Aabb,
        most: f32,
        gap: impl Fn(&T) -> f32,
        ask: impl Fn(u32, f32) -> Option<T>,
    ) -> Option<(u32, T)> {
        let mut best: Option<(u32, T)> = None;
        for tree in self.broad.trees() {
            // Whatever overlaps is asked, however deep the best is in something already.
            let reach = best.map_or(most, |best| gap(&best.1)).max(0.0) + EARLIER;
            tree.near(area, reach, |index, reach| {
                let limit = best.map_or(most, |best| gap(&best.1));
                let Some(found) = ask(index, past(limit, most, 0.0)) else {
                    return reach;
                };
                let better = best.is_none_or(|(other, best)| {
                    let (new, old) = (gap(&found), gap(&best));
                    new < old || new == old && index < other
                });
                if better {
                    best = Some((index, found));
                }
                gap(&found).max(0.0).min(limit.max(0.0)) + EARLIER
            });
        }
        best
    }

    fn first(
        &self,
        line: &Line,
        most: f32,
        ask: impl Fn(u32, f32) -> Option<Hit>,
    ) -> Option<Found> {
        let mut first = First::new(most);
        (self.broad).along(line, most, |index, most| {
            first.take(index, ask(index, most))
        });
        first.found
    }
}

/// The first thing on a way, as far as is known.
struct First {
    found: Option<Found>,
    /// How far it is still worth to look.
    most: f32,
}

impl First {
    fn new(most: f32) -> Self {
        Self { found: None, most }
    }

    /// Hears what one more gave, and answers how far to go on.
    #[inline]
    fn take(&mut self, collider: u32, hit: Option<Hit>) -> f32 {
        if let Some(hit) = hit {
            let better = self.found.is_none_or(|first| {
                let (new, old) = (hit.part, first.hit.part);
                new < old || new == old && collider < first.collider
            });
            if better {
                self.found = Some(Found { collider, hit });
            }
            self.most = self.most.min(hit.part);
        }
        self.most
    }
}

/// The line of the middle of a moving shape's box, which meets boxes that are larger by that box.
fn line_of(mover: &Shape, pose: &Pose, cast: &Cast) -> Option<Line> {
    let area = asked(mover, pose)?;
    if !can_go(area.center(), cast.way, cast.most) || !cast.gap.is_finite() {
        return None;
    }
    let reach = area.extents() + Vec3::splat(cast.gap + EARLIER);
    Some(Line::new(area.center(), cast.way, reach))
}

fn in_order(found: &mut [Found]) {
    found.sort_unstable_by(|a, b| {
        let first = a.hit.part.total_cmp(&b.hit.part);
        first.then(a.collider.cmp(&b.collider))
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::body::Kind;
    use crate::cast::tests::any;
    use crate::distance::tests::turn;
    use crate::surface::Height;
    use crate::sweep::tests::Scene;
    use crate::tree::tests::Dice;

    /// Every question, against asking each collider by itself.
    #[test]
    fn finds_what_asking_everybody_finds() {
        let mut dice = Dice::new(41);
        let mut scene = Scene::new();
        let heights: Vec<f32> = (0..144).map(|_| dice.range(-1.0, 1.0)).collect();
        let hills = Height::new(&heights, 12, Vec3::new(30.0, 1.0, 30.0)).expect("hills");
        scene.add(Kind::Static, Shape::Height(hills.into()), Pose::IDENTITY);
        for i in 0..300 {
            let kind = [Kind::Static, Kind::Kinematic, Kind::Dynamic][i % 3];
            let pose = Pose::new(dice.vec(12.0), turn(&mut dice));
            let shape = any(&mut dice);
            if i % 4 == 0 {
                // Another in the same place: both are met at the same moment.
                scene.add(kind, shape.clone(), pose);
            }
            let at = scene.add(kind, shape, pose);
            scene.colliders[at].sensor = i % 5 == 0;
        }
        let space = Space {
            colliders: &scene.colliders,
            bodies: &scene.bodies,
            broad: &scene.broad,
        };
        // Trees that grew another way ask in another order.
        let mut turned = Broad::new();
        for (i, c) in scene.colliders.iter().enumerate().rev() {
            turned.insert(scene.bodies[c.body as usize].kind, c.fat, i as u32);
        }
        let turned = Space {
            broad: &turned,
            ..space
        };
        let pose = |c: &Collider| space.bodies[c.body as usize].pose;
        let mut rays = Vec::new();
        for round in 0..400 {
            let sensors = round % 2 == 0;
            let wants = |_: u32, c: &Collider| sensors || !c.sensor;
            let everybody = || {
                let all = space.colliders.iter().enumerate();
                all.filter(|(i, c)| wants(*i as u32, c))
                    .map(|(i, c)| (i as u32, c))
            };
            let (from, way) = (dice.vec(14.0), dice.vec(1.0));
            let most = dice.range(0.0, 30.0);

            let mut expected: Vec<_> = everybody()
                .filter_map(|(collider, c)| {
                    let hit = c.shape.ray_at(&pose(c), from, way, most)?;
                    Some(Found { collider, hit })
                })
                .collect();
            in_order(&mut expected);
            let mut found = Vec::new();
            space.ray_all(from, way, most, wants, &mut found);
            assert_eq!(found, expected);
            let first = space.ray(from, way, most, wants);
            assert_eq!(first, expected.first().copied());
            assert_eq!(turned.ray(from, way, most, wants), first);
            assert_eq!(space.ray_meets(from, way, most, wants), first.is_some());
            if sensors {
                let mut ray = Ray::new(from, way, most);
                rays.push((ray, first));
                ray.found = first;
            }

            let (mover, start) = (any(&mut dice), Pose::new(from, turn(&mut dice)));
            let cast = Cast::new(way, most);
            let mut expected: Vec<_> = everybody()
                .filter_map(|(collider, c)| {
                    let place = pose(c);
                    let way = place.way_in(way);
                    let hit = c
                        .shape
                        .cast(&mover, &place.seen(&start), &Cast { way, ..cast })?;
                    Some(Found {
                        collider,
                        hit: hit.out_of(&place),
                    })
                })
                .collect();
            in_order(&mut expected);
            space.cast_all(&mover, &start, &cast, wants, &mut found);
            assert_eq!(found, expected);
            let first = space.cast(&mover, &start, &cast, wants);
            assert_eq!(first, expected.first().copied());
            assert_eq!(turned.cast(&mover, &start, &cast, wants), first);

            let mut found = Vec::new();
            let expected =
                everybody().filter(|(_, c)| c.shape.overlaps(&mover, &pose(c).seen(&start), 0.5));
            let expected: Vec<_> = expected.map(|(i, _)| i).collect();
            space.overlaps(&mover, &start, 0.5, wants, &mut found);
            assert_eq!(found, expected);

            let area = dice.area(10.0);
            let expected = everybody()
                .filter(|(_, c)| boxed(c.shape.bounds(), &pose(c)).overlaps(area))
                .map(|(i, _)| i);
            let expected: Vec<_> = expected.collect();
            space.in_box(&area, wants, &mut found);
            assert_eq!(found, expected);

            let gaps = everybody().filter_map(|(_, c)| {
                let near = c.shape.closest(pose(c).point_in(from), most)?;
                Some(near.gap)
            });
            let expected = gaps.min_by(f32::total_cmp);
            let found = space.closest(from, most, wants);
            assert_eq!(turned.closest(from, most, wants), found);
            assert_eq!(found.map(|(_, near)| near.gap), expected);
            if let Some((_, near)) = found {
                assert!((near.point.distance(from) - near.gap.abs()).abs() < 1e-5);
            }
            let gaps = everybody().filter_map(|(_, c)| {
                let apart = c.shape.apart(&mover, &pose(c).seen(&start), most)?;
                Some(apart.gap)
            });
            let expected = gaps.min_by(f32::total_cmp);
            let found = space.closest_to(&mover, &start, most, wants);
            assert_eq!(turned.closest_to(&mover, &start, most, wants), found);
            assert_eq!(found.is_some(), expected.is_some());
            if let (Some((_, apart)), Some(gap)) = (found, expected) {
                assert!((apart.gap - gap).abs() < 1e-5);
            }
        }
        for pool in [Pool::one(), Pool::new(6)] {
            let mut many: Vec<Ray> = rays.iter().map(|(ray, _)| *ray).collect();
            space.rays(&pool, &mut many, |_, _| true);
            for (ray, (_, expected)) in many.iter().zip(&rays) {
                assert_eq!(ray.found, *expected);
            }
        }
    }
}
