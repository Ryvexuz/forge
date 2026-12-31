//! Where a convex shape touches a surface.
//!
//! Follows Box3D's `mesh_contact.c` (MIT, © Erin Catto): find the triangles that are near, let each
//! say where it touches, drop what only a triangle by itself would say, and join what lies in one
//! plane. Triangles that are near are known for as long as the shape stays about where it is.

use std::cell::RefCell;

use super::Surface;
use super::height::Height;
use super::patch::Patch;
use super::seams::{Ground, Seams, Verdict};
use super::triangle::{self, Between, Part, Spot, Touch, Triangle, Work, is_own_corner, level};
use crate::collider::Material;
use crate::contact::SurfaceContact;
use crate::distance::Cloud;
use crate::hull::Hull;
use crate::manifold::{Cache, LocalManifold, LocalPoint};
use crate::math::{Aabb, Pose, Quat, Vec3, boxed, square};
use crate::shape::Shape;
use crate::simd::{Wide, Wide3, on_widest};
use crate::tree::within;
use crate::tuning::{BOX_MARGIN, MOST_MANIFOLDS, POINTS, SLOP, SPECULATIVE, SURFACE_REST};

/// Cosine of the angle up to which two manifolds, and the triangles under them, count as one plane:
/// 0.2°. All of it gets the normal of one, so with more a body feels slopes that are not there.
const ONE_PLANE: f32 = 0.999_994;
/// The same if there would be too many otherwise: 5°.
const ABOUT_ONE_PLANE: f32 = 0.996;
/// Overlap from which on the triangle that has the better normal may no longer see the shape.
const DEEP: f32 = 2.0 * SLOP;

thread_local! {
    static MEMORY: RefCell<Memory> = RefCell::default();
}

/// Finds where `convex`, which stands at `pose` in the space of `surface`, touches it. `out` gets at
/// most [`MOST_MANIFOLDS`], in the space of the surface, with normals out of it.
///
/// Things rest [`SURFACE_REST`] above it, so `gap` is that much smaller than what is seen. `seen`
/// belongs to this pair and remembers what is near; only its `manifolds` are left to the caller.
pub fn collide(
    surface: &Surface,
    convex: &Shape,
    pose: &Pose,
    seen: &mut SurfaceContact,
    out: &mut Vec<LocalManifold>,
) {
    out.clear();
    seen.materials.clear();
    let size = convex.bounds().max - convex.bounds().min;
    MEMORY.with_borrow_mut(|memory| {
        memory.same = SAME.min(SAME_PART * size.x.max(size.y).max(size.z));
        if let Surface::Height(ground) = surface
            && touches_cells(ground, convex, pose, seen, memory)
        {
            // What is round has been looked at from where it is, but as the ground is turned.
            let turn = match convex {
                Shape::Hull(_) | Shape::Large(_) => pose.turn,
                _ => Quat::IDENTITY,
            };
            return join(memory, &Pose::new(pose.at, turn), surface, seen, out);
        }
        look_around(surface, convex, pose, seen, memory);
        if !seen.caches.is_empty() {
            touches(surface, convex, pose, seen, memory);
            join(memory, pose, surface, seen, out);
        }
    });
}

/// Leaves the best [`MOST_MANIFOLDS`] of what several calls of [`collide`] found, chosen as in one.
pub fn keep_the_best_of(found: &mut Vec<LocalManifold>) {
    if found.len() <= MOST_MANIFOLDS {
        return;
    }
    MEMORY.with_borrow_mut(|Memory { planes, .. }| {
        planes.clear();
        planes.extend(found.iter().map(|one| {
            let deepest = one.points().iter().min_by(|a, b| a.gap.total_cmp(&b.gap));
            OnePlane {
                normal: one.normal,
                front: one.normal,
                triangle: one.triangle,
                shared: false,
                // As far from the triangle, not from where things rest above it.
                least: deepest.map_or(f32::MAX, |p| p.gap + SURFACE_REST),
                at: deepest.map_or(Vec3::ZERO, |p| p.at),
                keep: true,
                away: 0.0,
            }
        }));
        keep_the_best(planes, &Pose::IDENTITY);
        let mut kept = planes.iter().map(|plane| plane.keep);
        found.retain(|_| kept.next() == Some(true));
    });
}

/// What the points of a contact rub on: the average of the materials under them. `all` are those of
/// the collider with the surface. `None` if it has no such list, or if no triangle names one.
pub fn material(seen: &SurfaceContact, all: &[Material]) -> Option<Material> {
    let last = all.len().checked_sub(1)?;
    if seen.materials.is_empty() {
        return None;
    }
    let mut sum = Material {
        friction: 0.0,
        bounce: 0.0,
        rolling: 0.0,
        belt: Vec3::ZERO,
    };
    let whole: f32 = seen.materials.iter().map(|(_, part)| part).sum();
    for &(number, part) in &seen.materials {
        let part = part / whole;
        let one = &all[usize::from(number).min(last)];
        sum.friction += part * one.friction;
        sum.bounce += part * one.bounce;
        sum.rolling += part * one.rolling;
        sum.belt += one.belt * part;
    }
    Some(sum)
}

/// How many triangles a contact has room for at least. Few things are near more.
const ROOM: usize = 32;

/// Lists that keep their memory, so that a steady step asks for none.
#[derive(Debug, Default)]
struct Memory {
    near: Vec<u32>,
    caches: Vec<(u32, Cache)>,
    left: Vec<Near>,
    triangles: Vec<Triangle>,
    work: Work,
    spots: Vec<Spot>,
    touches: Vec<Found>,
    planes: Vec<OnePlane>,
    flat: Vec<Flat>,
    /// See [`SAME`].
    same: f32,
}

/// A triangle whose box meets that of the shape.
#[derive(Debug, Clone, Copy)]
struct Near {
    /// Its place in the caches.
    place: u32,
    /// In the space of the surface and in that of the shape.
    there: [Vec3; 3],
    corners: [Vec3; 3],
}

/// A triangle that touches.
#[derive(Debug, Clone, Copy)]
struct Found {
    normal: Vec3,
    front: Vec3,
    /// See [`Touch::flat`].
    flat: bool,
    /// Whether it touches at an edge or a corner, which others also have.
    shared: bool,
    triangle: u32,
    /// Its corner that is highest along any direction is needed later.
    corners: [Vec3; 3],
    /// Its points among all.
    first: usize,
    count: usize,
    /// Which plane it went to.
    plane: usize,
}

impl Found {
    /// With the points from `first` to `end`.
    #[inline(always)]
    fn new(t: &Triangle, touch: &Touch, first: usize, end: usize) -> Self {
        Self {
            normal: touch.normal,
            front: t.plane.normal,
            flat: touch.flat,
            shared: matches!(touch.part, Part::Edge(_) | Part::Corner(_)),
            triangle: t.number,
            corners: t.corners,
            first,
            count: end - first,
            plane: 0,
        }
    }
}

/// Touching triangles that become one manifold.
#[derive(Debug, Clone, Copy)]
struct OnePlane {
    normal: Vec3,
    front: Vec3,
    triangle: u32,
    /// See [`Found::shared`].
    shared: bool,
    /// The gap of its deepest point, and where that is.
    least: f32,
    at: Vec3,
    keep: bool,
    /// How far that is from what is kept, squared.
    away: f32,
}

/// Whether a shape lies on what is this far from it, or nearly.
fn carries(gap: f32) -> bool {
    gap <= 1.5 * SLOP
}

/// How far ahead of a moving shape triangles are looked up, in parts of its longest side.
const AHEAD: f32 = 0.25;

/// Keeps `caches` up to date with the triangles around the shape.
fn look_around(
    surface: &Surface,
    convex: &Shape,
    pose: &Pose,
    seen: &mut SurfaceContact,
    memory: &mut Memory,
) {
    let bounds = boxed(convex.bounds(), pose);
    // As far as it may go until this is done again, and what it can feel from there.
    let mut around = bounds.expand(BOX_MARGIN);
    if let Some(before) = seen.around {
        if within(&bounds, &before) {
            return;
        }
        // It will go on as it came, but what is too far ahead costs more than it saves.
        let size = bounds.max - bounds.min;
        let most = AHEAD * size.x.max(size.y).max(size.z);
        let ahead = (bounds.min + bounds.max - before.min - before.max) * 0.5;
        let ahead = ahead.max(Vec3::splat(-most)).min(Vec3::splat(most));
        around.min += ahead.min(Vec3::ZERO);
        around.max += ahead.max(Vec3::ZERO);
    }
    seen.around = Some(around);
    memory.near.clear();
    surface.near(&around.expand(SPECULATIVE), &mut memory.near);
    // Both lists rise.
    memory.caches.clear();
    let mut old = seen.caches.iter().peekable();
    for &triangle in &memory.near {
        while old.next_if(|(t, _)| *t < triangle).is_some() {}
        let known = old.next_if(|(t, _)| *t == triangle);
        let cache = known.map_or(Cache::Nothing, |known| known.1);
        memory.caches.push((triangle, cache));
    }
    seen.caches.clear();
    // Room for most from the first: something that roams sees now more, now fewer.
    seen.caches.reserve(ROOM);
    seen.caches.extend_from_slice(&memory.caches);
}

on_widest! {
    fn touches(surface: &Surface<'_>, convex: &Shape, pose: &Pose, seen: &mut SurfaceContact, memory: &mut Memory)
        = touches_wide;
}

on_widest! {
    /// The same on ground from heights, without a list of all that is near. False if there are too many
    /// cells below the shape.
    fn touches_cells(ground: &Height, convex: &Shape, pose: &Pose, seen: &mut SurfaceContact, memory: &mut Memory) -> bool
        = touches_cells_wide;
}

#[inline(always)]
fn touches_cells_wide<W: Wide>(
    ground: &Height,
    convex: &Shape,
    pose: &Pose,
    seen: &mut SurfaceContact,
    memory: &mut Memory,
) -> bool {
    let more = Vec3::splat(SPECULATIVE);
    let (ends, radius) = match convex {
        Shape::Sphere(s) => ([pose.way(s.centre); 2], s.radius),
        Shape::Capsule(c) => ([pose.way(c.a), pose.way(c.b)], c.radius),
        _ => ([Vec3::ZERO; 2], 0.0),
    };
    let area = match convex {
        Shape::Hull(hull) => boxed(hull.bounds, pose).expand(SPECULATIVE),
        Shape::Large(hull) => boxed(hull.bounds, pose).expand(SPECULATIVE),
        _ => Aabb {
            min: pose.at + ends[0].min(ends[1]) - Vec3::splat(radius) - more,
            max: pose.at + ends[0].max(ends[1]) + Vec3::splat(radius) + more,
        },
    };
    memory.spots.clear();
    memory.touches.clear();
    let bounds = ground.bounds();
    if area.min.y > bounds.max.y || area.max.y < bounds.min.y {
        return true;
    }
    let turn = match convex {
        Shape::Hull(_) | Shape::Large(_) => Some(pose.turn.to_mat3().transpose()),
        _ => None,
    };
    let Some(patch) = Patch::new::<W>(ground, &area, pose.at, turn.as_ref()) else {
        return false;
    };
    let seams = Seams {
        ground: &patch,
        between: &Between::new(&Pose::IDENTITY),
    };
    let Memory {
        spots,
        touches,
        caches,
        triangles,
        work,
        same,
        ..
    } = memory;
    let mut tell =
        |t: &Triangle, touch: Option<Touch>, first: usize, spots: &mut Vec<Spot>| match touch {
            Some(touch) => touches.push(Found::new(t, &touch, first, spots.len())),
            None => spots.truncate(first),
        };
    match convex {
        Shape::Sphere(_) => patch.each_below::<W>(ends, radius + SPECULATIVE, |t| {
            let first = spots.len();
            let touch = ball_on(&t, &seams, ends[0], radius, spots);
            tell(&t, touch, first, spots);
        }),
        Shape::Capsule(_) => patch.each_below::<W>(ends, radius + SPECULATIVE, |mut t| {
            let first = spots.len();
            t.in_front = t.plane.distance((ends[0] + ends[1]) * 0.5 + seen.back) >= 0.0;
            let touch = capsule_on(&t, &seams, ends, radius, spots);
            tell(&t, touch, first, spots);
        }),
        Shape::Hull(_) | Shape::Large(_) => {
            // Which way kept it from each triangle is all that is remembered. Both lists rise.
            caches.clear();
            triangles.clear();
            let mut old = seen.caches.iter().peekable();
            let bounds = convex.bounds().expand(SPECULATIVE);
            patch.each_in::<W>(&bounds, |t| triangles.push(t));
            // In a loop of its own: within what `each_in` calls, wide instructions would each be a call.
            for t in triangles.iter() {
                while old.next_if(|(number, _)| *number < t.number).is_some() {}
                let known = old.next_if(|(number, _)| *number == t.number);
                let mut cache = known.map_or(Cache::Nothing, |known| known.1);
                let first = spots.len();
                let touch = match convex {
                    Shape::Hull(h) => hull_on::<W, _, _>(t, &seams, &**h, &mut cache, work, spots),
                    Shape::Large(h) => hull_on::<W, _, _>(t, &seams, &**h, &mut cache, work, spots),
                    _ => None,
                };
                tell(t, touch, first, spots);
                if cache != Cache::Nothing {
                    caches.push((t.number, cache));
                }
            }
            seen.around = None;
            seen.caches.clear();
            seen.caches.reserve(ROOM);
            seen.caches.extend_from_slice(caches);
        }
        Shape::Round(_) | Shape::Mesh { .. } | Shape::Height(_) => {}
    }
    drop_doubles(spots, touches, *same);
    match convex {
        Shape::Hull(hull) => drop_what_lies_lower(&**hull, spots, touches),
        Shape::Large(hull) => drop_what_lies_lower(&**hull, spots, touches),
        _ => {}
    }
    true
}

#[inline(always)]
fn touches_wide<W: Wide>(
    surface: &Surface<'_>,
    convex: &Shape,
    pose: &Pose,
    seen: &mut SurfaceContact,
    memory: &mut Memory,
) {
    let between = Between::new(pose);
    let seams = Seams {
        ground: *surface,
        between: &between,
    };
    in_reach::<W>(surface, convex.bounds(), &between, seen, &mut memory.left);
    memory.spots.clear();
    memory.touches.clear();
    let (work, spots) = (&mut memory.work, &mut memory.spots);
    let middle = match convex {
        Shape::Hull(h) if surface.has_backs() => Some(h.centre),
        Shape::Large(h) if surface.has_backs() => Some(h.centre),
        Shape::Capsule(c) => Some((c.a + c.b) * 0.5),
        _ => None,
    }
    .map(|middle| middle + pose.way_in(seen.back));
    for near in &memory.left {
        let place = near.place as usize;
        let number = seen.caches[place].0;
        let mut t = Triangle::new(&between, number, &near.there, near.corners);
        if let Some(middle) = middle {
            let above = t.plane.distance(middle);
            t.in_front = if !surface.has_backs() {
                above >= 0.0
            } else {
                match side_of(&mut seen.caches, place, above) {
                    Some(false) => continue,
                    known => known.is_some(),
                }
            };
        }
        let cache = &mut seen.caches[place].1;
        let first = spots.len();
        let touch = match convex {
            Shape::Sphere(s) => ball_on(&t, &seams, s.centre, s.radius, spots),
            Shape::Capsule(c) => capsule_on(&t, &seams, [c.a, c.b], c.radius, spots),
            Shape::Hull(h) => hull_on::<W, _, _>(&t, &seams, &**h, cache, work, spots),
            Shape::Large(h) => hull_on::<W, _, _>(&t, &seams, &**h, cache, work, spots),
            // Two surfaces never touch, and a hull stands in for what is round.
            Shape::Round(_) | Shape::Mesh { .. } | Shape::Height(_) => None,
        };
        let Some(touch) = touch else {
            spots.truncate(first);
            continue;
        };
        memory
            .touches
            .push(Found::new(&t, &touch, first, spots.len()));
    }
    drop_doubles(&memory.spots, &mut memory.touches, memory.same);
    match convex {
        Shape::Hull(hull) => drop_what_lies_lower(&**hull, &memory.spots, &mut memory.touches),
        Shape::Large(hull) => drop_what_lies_lower(&**hull, &memory.spots, &mut memory.touches),
        _ => {}
    }
}

/// Whether a hull is in front of a triangle that holds things on both sides, or behind it, with its middle
/// this far above. The two sides are neighbours in the list; `None` if only one is there.
///
/// It stays on its side until its middle is well on the other. With both at once a coin or a needle, whose
/// middle is never far from what it lies on, would be pushed from one to the other and get stuck between.
#[inline(always)]
fn side_of(caches: &mut [(u32, Cache)], place: usize, above: f32) -> Option<bool> {
    let is = |cache: &Cache| matches!(cache, Cache::Behind { .. });
    let number = caches[place].0;
    let other = if number & 1 == 0 {
        place + 1
    } else {
        place.wrapping_sub(1)
    };
    let other = caches.get(other).filter(|o| o.0 == number ^ 1)?;
    let (was, other) = (is(&caches[place].1), is(&other.1));
    let behind = if number & 1 != 0 {
        // The front has been asked just before.
        !other
    } else if was != other {
        above < if was { SLOP } else { -SLOP }
    } else {
        above < 0.0
    };
    if behind {
        caches[place].1 = Cache::Behind { gap: above };
    } else if was {
        caches[place].1 = Cache::Nothing;
    }
    Some(!behind)
}

/// Where a ball touches a triangle, if the triangles around it let it push that way.
#[inline(always)]
pub(super) fn ball_on<G: Ground>(
    t: &Triangle,
    seams: &Seams<'_, G>,
    centre: Vec3,
    radius: f32,
    spots: &mut Vec<Spot>,
) -> Option<Touch> {
    let first = spots.len();
    let touch = triangle::sphere(t, centre, radius, spots)?;
    let touch = straighten(t, touch, &mut spots[first..]);
    let (verdict, owner) = seams.judge(t, touch.part, touch.normal);
    // The neighbour does not see it if its middle is behind that one.
    let stays = |e: usize| {
        let deep = spots[first..].iter().any(|s| s.gap < -DEEP);
        let height = |n: Vec3| n.dot(centre - t.corners[e]);
        deep && seams.beyond(t, e).is_some_and(|n| height(n) < 0.0)
    };
    let keep = verdict == Verdict::Keep || (verdict == Verdict::Leave && owner.is_some_and(stays));
    keep.then_some(touch)
}

/// The same for a capsule.
#[inline(always)]
pub(super) fn capsule_on<G: Ground>(
    t: &Triangle,
    seams: &Seams<'_, G>,
    ends: [Vec3; 2],
    radius: f32,
    spots: &mut Vec<Spot>,
) -> Option<Touch> {
    let first = spots.len();
    let touch = triangle::capsule(t, ends, radius, spots)?;
    let touch = straighten(t, touch, &mut spots[first..]);
    let (verdict, _) = seams.judge(t, touch.part, touch.normal);
    match settle(verdict, &spots[first..]) {
        Verdict::Keep => return Some(touch),
        Verdict::Front => {
            spots.truncate(first);
            return triangle::capsule_on_front(t, ends, radius, spots);
        }
        Verdict::Leave | Verdict::Drop => {}
    }
    // Whoever has the edge does not know of an end that is over this triangle.
    spots.truncate(first);
    triangle::capsule_ends(t, ends, radius, spots)
}

/// What a hull of either kind says about one triangle.
pub(super) trait OnTriangle {
    /// Where it touches the triangle, see [`triangle::hull`].
    fn touch<W: Wide>(
        &self,
        t: &Triangle,
        cache: &mut Cache,
        work: &mut Work,
        spots: &mut Vec<Spot>,
    ) -> Option<Touch>;

    /// The part of it above the triangle, whatever way is the shortest.
    fn on_front<W: Wide>(
        &self,
        t: &Triangle,
        cache: &mut Cache,
        work: &mut Work,
        spots: &mut Vec<Spot>,
    ) -> Option<Touch>;

    fn cloud(&self) -> Cloud<'_>;

    /// How far up its lowest corner is.
    fn lowest_along(&self, up: Vec3) -> f32;
}

impl OnTriangle for Hull {
    #[inline(always)]
    fn touch<W: Wide>(
        &self,
        t: &Triangle,
        cache: &mut Cache,
        work: &mut Work,
        spots: &mut Vec<Spot>,
    ) -> Option<Touch> {
        triangle::hull::<W>(t, self, cache, work, spots)
    }

    #[inline(always)]
    fn on_front<W: Wide>(
        &self,
        t: &Triangle,
        cache: &mut Cache,
        work: &mut Work,
        spots: &mut Vec<Spot>,
    ) -> Option<Touch> {
        triangle::hull_on_front::<W>(t, self, cache, work, spots)
    }

    fn cloud(&self) -> Cloud<'_> {
        Cloud::hull(self)
    }

    fn lowest_along(&self, up: Vec3) -> f32 {
        self.corners[self.support(-up)].dot(up)
    }
}

/// The same for a hull.
#[inline(always)]
fn hull_on<W: Wide, G: Ground, H: OnTriangle>(
    t: &Triangle,
    seams: &Seams<'_, G>,
    h: &H,
    cache: &mut Cache,
    work: &mut Work,
    spots: &mut Vec<Spot>,
) -> Option<Touch> {
    let first = spots.len();
    let touch = h.touch::<W>(t, cache, work, spots);
    touch.and_then(|touch| {
        let touch = straighten(t, touch, &mut spots[first..]);
        let verdict = match touch.part {
            Part::HullFace => seams.judge_hull_face(t, touch.normal, &spots[first..]),
            part => seams.judge(t, part, touch.normal).0,
        };
        let verdict = settle(verdict, &spots[first..]);
        if verdict == Verdict::Keep && !touch.closer {
            return Some(touch);
        }
        let apart = spots[first..].iter().all(|s| s.gap > 0.0);
        let front = match verdict {
            Verdict::Keep => Some(touch),
            Verdict::Front => {
                spots.truncate(first);
                h.on_front::<W>(t, cache, work, spots)
            }
            Verdict::Leave | Verdict::Drop => {
                spots.truncate(first);
                None
            }
        };
        if !apart {
            return front;
        }
        // As long as they are apart the closest points know best, if the surface lets them, and if
        // anything can be closer than what has been found.
        let least = least(&spots[first..]);
        let known = front.map_or(touch.apart, |front| front.apart.max(touch.apart));
        if known >= least - 0.1 * SLOP {
            return front;
        }
        let count = spots.len();
        let nearest = triangle::hull_nearest(t, &h.cloud(), spots)
            .filter(|_| spots[count].gap < least - 0.1 * SLOP)
            .map(|n| straighten(t, n, &mut spots[count..]))
            .filter(|n| seams.judge(t, n.part, n.normal).0 == Verdict::Keep);
        if nearest.is_some() {
            spots.drain(first..count);
            return nearest;
        }
        spots.truncate(count);
        front
    })
}

fn least(spots: &[Spot]) -> f32 {
    spots.iter().fold(f32::MAX, |m, s| m.min(s.gap))
}

/// Gives a touch that is off by less than two degrees the normal of the triangle.
fn straighten(t: &Triangle, touch: Touch, spots: &mut [Spot]) -> Touch {
    if touch.part == Part::Front || !level(touch.normal, t.plane.normal) {
        return touch;
    }
    for spot in spots {
        spot.gap = t.plane.distance(spot.at);
    }
    Touch {
        normal: t.plane.normal,
        part: Part::Front,
        ..touch
    }
}

/// Deep inside, the triangle that has the better normal may be behind the shape and say nothing, so
/// then this one speaks for both.
fn settle(verdict: Verdict, spots: &[Spot]) -> Verdict {
    if verdict == Verdict::Leave && spots.iter().any(|s| s.gap < -DEEP) {
        Verdict::Front
    } else {
        verdict
    }
}

/// The triangles whose box meets that of the shape, in the space of the latter.
#[inline(always)]
fn in_reach<W: Wide>(
    surface: &Surface<'_>,
    bounds: Aabb,
    between: &Between,
    seen: &mut SurfaceContact,
    left: &mut Vec<Near>,
) {
    left.clear();
    let [x, y, z] = between.back.cols.map(Wide3::<W>::all);
    let at = Wide3::<W>::all(between.at);
    let more = Vec3::splat(SPECULATIVE);
    let (min, max) = (
        Wide3::<W>::all(bounds.min - more),
        Wide3::<W>::all(bounds.max + more),
    );
    for (block, eight) in seen.caches.chunks_mut(8).enumerate() {
        let mut lanes = [[[0.0; 8]; 3]; 3];
        let mut there = [[Vec3::ZERO; 3]; 8];
        for (i, (triangle, _)) in eight.iter().enumerate() {
            there[i] = surface.corners(*triangle);
            for (k, p) in there[i].iter().enumerate() {
                lanes[k][0][i] = p.x;
                lanes[k][1][i] = p.y;
                lanes[k][2][i] = p.z;
            }
        }
        let [a, b, c] = lanes.map(|p| {
            let [px, py, pz] = p.map(W::from_array);
            let p = Wide3::new(px, py, pz) - at;
            x * p.x + y * p.y + z * p.z
        });
        let meets = |a: W, b: W, c: W, min: W, max: W| {
            (a.min(b).min(c).at_most(max)).and(min.at_most(a.max(b).max(c)))
        };
        let hit = meets(a.x, b.x, c.x, min.x, max.x)
            .and(meets(a.y, b.y, c.y, min.y, max.y))
            .and(meets(a.z, b.z, c.z, min.z, max.z))
            .bits();
        let corners = [a, b, c].map(|p| [p.x.to_array(), p.y.to_array(), p.z.to_array()]);
        for (i, (_, cache)) in eight.iter_mut().enumerate() {
            if hit >> i & 1 == 0 {
                if matches!(cache, Cache::Axis { .. } | Cache::Behind { .. }) {
                    *cache = Cache::Nothing;
                }
                continue;
            }
            left.push(Near {
                place: (8 * block + i) as u32,
                there: there[i],
                corners: corners.map(|p| Vec3::new(p[0][i], p[1][i], p[2][i])),
            });
        }
    }
}

/// All triangles around a corner, and both at an edge, say the same if something touches it from the
/// front of all. One of them is enough. What only one of them says stays: ends of a capsule come after
/// the place that all have.
fn drop_doubles(spots: &[Spot], touches: &mut Vec<Found>, same: f32) {
    let mut kept = 0;
    for i in 0..touches.len() {
        let mut one = touches[i];
        let of = |f: &Found| &spots[f.first..][..f.count];
        let near = |a: &Spot, b: &Spot| (a.at - b.at).length_sq() < same * same;
        let has = |f: &Found, a: &Spot| of(f).iter().any(|b| near(a, b));
        let mut double = false;
        for other in touches[..kept].iter().filter(|_| one.shared) {
            if other.shared && other.normal.dot(one.normal) > ONE_PLANE {
                double |= of(&one).iter().all(|a| has(other, a));
                if !double && has(other, &of(&one)[0]) {
                    (one.first, one.count) = (one.first + 1, one.count - 1);
                }
            }
        }
        if !double {
            touches[kept] = one;
            kept += 1;
        }
    }
    touches.truncate(kept);
}

/// If the hull stands flat on a triangle, then others that lie lower than that and want to push it
/// in another direction are ones that it only seems to reach.
fn drop_what_lies_lower(hull: &impl OnTriangle, spots: &[Spot], touches: &mut Vec<Found>) {
    let Some(found) = touches.iter().find(|f| f.flat) else {
        return;
    };
    let up = found.front;
    let bottom = hull.lowest_along(up);
    let gap = least(&spots[found.first..][..found.count]);
    let bottom = bottom.min(bottom - gap + 0.25 * SLOP);
    touches.retain(|f| {
        let highest = f.corners.iter().fold(f32::MIN, |m, p| m.max(p.dot(up)));
        level(f.normal, up) || highest >= bottom
    });
}

/// Joins triangles in one plane to manifolds and picks the points that hold best.
fn join(
    memory: &mut Memory,
    pose: &Pose,
    surface: &Surface,
    seen: &mut SurfaceContact,
    out: &mut Vec<LocalManifold>,
) {
    let Memory {
        touches,
        planes,
        spots,
        flat,
        same,
        ..
    } = memory;
    sort_out(touches, spots, planes, ONE_PLANE);
    if planes.len() > MOST_MANIFOLDS {
        sort_out(touches, spots, planes, ABOUT_ONE_PLANE);
    }
    if planes.len() > MOST_MANIFOLDS {
        keep_the_best(planes, pose);
    }
    let one_material = !surface.has_materials();
    for (i, plane) in planes.iter().enumerate().filter(|(_, p)| p.keep) {
        let (u, v) = square(plane.front);
        flat.clear();
        let mut origin = None;
        for found in touches.iter().filter(|f| f.plane == i) {
            for spot in &spots[found.first..][..found.count] {
                let from = spot.at - *origin.get_or_insert(spot.at);
                flat.push(Flat {
                    x: from.dot(u),
                    y: from.dot(v),
                    spot: *spot,
                });
            }
        }
        reduce(flat, *same);
        let mut manifold = LocalManifold {
            normal: pose.way(plane.normal),
            count: flat.len(),
            triangle: plane.triangle,
            ..LocalManifold::default()
        };
        for (point, Flat { spot, .. }) in manifold.points.iter_mut().zip(flat.iter()) {
            let gap = spot.gap - SURFACE_REST;
            *point = LocalPoint {
                at: pose.point(spot.at - plane.normal * (0.5 * gap)),
                gap,
                feature: spot.feature,
            };
            if !one_material {
                surface.add_materials(spot.triangle, point.at, &mut seen.materials);
            }
        }
        out.push(manifold);
    }
}

/// Puts each touch into the first plane whose normal it has, but for an angle with this cosine.
fn sort_out(touches: &mut [Found], spots: &[Spot], planes: &mut Vec<OnePlane>, cos: f32) {
    planes.clear();
    for found in touches {
        let own = &spots[found.first..][..found.count];
        let deepest = own.iter().reduce(|a, b| if b.gap < a.gap { b } else { a });
        let (least, at) = deepest.map_or((f32::MAX, Vec3::ZERO), |s| (s.gap, s.at));
        // What touches at the same edge or corner lies in one plane however the triangles lean.
        let same = |p: &OnePlane| {
            p.normal.dot(found.normal) > cos
                && (p.front.dot(found.front) > cos || p.shared && found.shared)
        };
        found.plane = planes.iter().position(same).unwrap_or(planes.len());
        if let Some(plane) = planes.get_mut(found.plane) {
            if least < plane.least {
                (plane.least, plane.at, plane.triangle) = (least, at, found.triangle);
            }
        } else {
            planes.push(OnePlane {
                normal: found.normal,
                front: found.front,
                triangle: found.triangle,
                shared: found.shared,
                least,
                at,
                keep: true,
                away: 0.0,
            });
        }
    }
}

/// Of too many planes keeps the deepest in each of the eight directions of the surface, and then again
/// and again the one that is farthest from all of these: a long shape that falls over needs to be held
/// where it comes down, not only where it is in deepest. All of this first for those that it lies on:
/// without one of them it would sway to and fro for ever.
fn keep_the_best(planes: &mut [OnePlane], pose: &Pose) {
    for plane in planes.iter_mut() {
        (plane.keep, plane.away) = (false, f32::MAX);
    }
    let mut kept = 0;
    let mut keep = |planes: &mut [OnePlane], i: usize| {
        planes[i].keep = true;
        let at = planes[i].at;
        for plane in planes {
            plane.away = plane.away.min((plane.at - at).length_sq());
        }
        kept += 1;
        kept < MOST_MANIFOLDS
    };
    let mut held = [false; 8];
    for these in [true, false] {
        let mut best = [None; 8];
        for (i, plane) in planes.iter().enumerate() {
            let n = pose.way(plane.normal).to_array();
            let direction = (0..3).fold(0, |d, axis| d | usize::from(n[axis] > 0.0) << axis);
            if carries(plane.least) != these || held[direction] {
                continue;
            }
            match &mut best[direction] {
                Some((_, least)) if *least <= plane.least => {}
                best => *best = Some((i, plane.least)),
            }
        }
        for (held, best) in held.iter_mut().zip(best) {
            if let Some((i, _)) = best {
                *held = true;
                if !keep(planes, i) {
                    return;
                }
            }
        }
        loop {
            let left = (0..planes.len()).filter(|&i| !planes[i].keep);
            let left = left.filter(|&i| carries(planes[i].least) == these);
            let farthest = left.reduce(|a, b| {
                let (one, two) = (&planes[a], &planes[b]);
                let farther = better(two.away, two.least, (one.away, one.least), SAME * SAME);
                if farther { b } else { a }
            });
            let Some(farthest) = farthest else {
                break;
            };
            if !keep(planes, farthest) {
                return;
            }
        }
    }
}

/// A point in the plane of its manifold.
#[derive(Debug, Clone, Copy)]
struct Flat {
    x: f32,
    y: f32,
    spot: Spot,
}

/// More points than this are thinned out before pairs of them are compared.
const MANY: usize = 12;
/// Lengths and gaps that differ by less than this are the same, and then the lower or the earlier
/// one counts, so that the choice stays the same from step to step.
const SAME: f32 = 0.25 * SLOP;
/// The same as a part of the size of the shape, whichever is less: grains lie on facets that are no larger.
const SAME_PART: f32 = 0.02;
/// The points that are kept may be higher than the deepest by this much, a tenth of a millimetre: on what
/// lies flat numbers are off by less, and there the same points should stay.
const HIGHER: f32 = 0.02 * SLOP;

/// Whether one that scores `score` is better than the best so far, both with their gaps.
#[inline]
fn better(score: f32, gap: f32, best: (f32, f32), same: f32) -> bool {
    score > best.0 + same || (score >= best.0 - same && gap < best.1 - SLOP)
}

/// Keeps the up to [`POINTS`] points that hold best: the two farthest from each other, the one
/// farthest from the line between them, and the one farthest outside of these three.
fn reduce(points: &mut Vec<Flat>, same: f32) {
    let deepest = points.iter().copied();
    let deepest = deepest.reduce(|a, b| if b.spot.gap < a.spot.gap { b } else { a });
    if points.len() > MANY {
        drop_inner(points, same);
    }
    let count = most_useful(points, same);
    points.truncate(count);
    if let Some(deepest) = deepest {
        keep_deepest(points, deepest, same);
    }
    // Corners of the shape itself keep their place in the list while it slides from one triangle to
    // the next.
    points.sort_unstable_by_key(|p| (!is_own_corner(p.spot.feature), p.spot.feature));
}

/// Which of `count` has the highest score: whoever is ahead by less than `same` is not, and of these the
/// first counts unless another has a gap that is smaller by more than a slop. `None` if no score is above
/// `same`.
#[inline(always)]
fn best(
    count: usize,
    score: impl Fn(usize) -> f32,
    gap: impl Fn(usize) -> f32,
    same: f32,
) -> Option<usize> {
    // First the score alone, which needs no jumps, as hardly any two are the same.
    let most = (0..count).fold(0.0, |most, i| {
        let score = score(i);
        if score > most { score } else { most }
    });
    if most <= same {
        return None;
    }
    let (mut found, mut least) = (None, f32::MAX);
    for i in (0..count).filter(|&i| score(i) >= most - same) {
        let gap = gap(i);
        if found.is_none() || gap < least - SLOP {
            (found, least) = (Some(i), gap);
        }
    }
    found
}

/// More than this many are not all compared with each other.
const FEW: usize = 64;

/// Moves the points that hold best to the front and says how many.
fn most_useful(points: &mut [Flat], same: f32) -> usize {
    let count = points.len();
    if count < 2 {
        return count;
    }
    let square = |a: &Flat, b: &Flat| (a.x - b.x) * (a.x - b.x) + (a.y - b.y) * (a.y - b.y);
    let area = |a: &Flat, b: &Flat, p: &Flat| (b.x - a.x) * (p.y - a.y) - (b.y - a.y) * (p.x - a.x);
    let same = same * same;
    let mut pair = [0; 2];
    let most = if count <= FEW {
        let mut most = 0.0;
        for (i, a) in points.iter().enumerate() {
            for b in &points[i + 1..] {
                let score = square(a, b);
                most = if score > most { score } else { most };
            }
        }
        let mut least = f32::MAX;
        for (i, a) in points.iter().enumerate() {
            for (j, b) in points.iter().enumerate().skip(i + 1) {
                if square(a, b) >= most - same {
                    let gap = a.spot.gap + b.spot.gap;
                    if pair == [0; 2] || gap < least - SLOP {
                        (pair, least) = ([i, j], gap);
                    }
                }
            }
        }
        most
    } else {
        // From any point to the farthest and from there again.
        for _ in 0..2 {
            let from = pair[1];
            let far = |i: usize| square(&points[from], &points[i]);
            let to = best(count, far, |i| points[i].spot.gap, same);
            pair = [from, to.unwrap_or(from)];
        }
        pair.sort_unstable();
        square(&points[pair[0]], &points[pair[1]])
    };
    if most <= same {
        let deeper = |a: usize, b: usize| points[b].spot.gap < points[a].spot.gap;
        let deepest = (0..count).reduce(|a, b| if deeper(a, b) { b } else { a });
        points.swap(0, deepest.unwrap_or(0));
        return 1;
    }
    points.swap(0, pair[0]);
    points.swap(1, pair[1]);

    let (a, b) = (points[0], points[1]);
    let left = &points[2..];
    let wide = |i: usize| area(&a, &b, &left[i]).abs();
    let Some(third) = best(left.len(), wide, |i| left[i].spot.gap, same) else {
        return 2;
    };
    points.swap(2, 2 + third);
    let c = points[2];
    let sign = if area(&a, &b, &c) < 0.0 { -1.0 } else { 1.0 };
    let left = &points[3..];
    let outside = |i: usize| {
        let p = &left[i];
        let more = |a: f32, b: f32| if a > b { a } else { b };
        let sides = more(area(&b, &a, p) * sign, area(&c, &b, p) * sign);
        more(sides, area(&a, &c, p) * sign)
    };
    let Some(fourth) = best(left.len(), outside, |i| left[i].spot.gap, same) else {
        return 3;
    };
    points.swap(3, 3 + fourth);
    4
}

/// Takes out what lies within the eight points that are farthest in eight directions.
fn drop_inner(points: &mut Vec<Flat>, same: f32) {
    let along = |p: &Flat| {
        let (x, y) = (p.x, p.y);
        [x, x + y, y, y - x, -x, -x - y, -y, x - y]
    };
    let mut far = [(f32::MIN, 0); 8];
    for (i, p) in points.iter().enumerate() {
        for (far, along) in far.iter_mut().zip(along(p)) {
            if along > far.0 {
                *far = (along, i);
            }
        }
    }
    // Straight out of each side of the ring, and how far out the side is.
    let (mut nx, mut ny, mut side) = ([0.0; 8], [0.0; 8], [f32::MAX; 8]);
    for k in 0..8 {
        let (a, b) = (&points[far[k].1], &points[far[(k + 1) % 8].1]);
        let (x, y) = (b.y - a.y, a.x - b.x);
        let long = (x * x + y * y).sqrt();
        if long > 0.0 {
            (nx[k], ny[k]) = (x / long, y / long);
            side[k] = nx[k] * a.x + ny[k] * a.y;
        }
    }
    // Those of the ring stay, and what is outside of any side of it or close to one.
    let mut place = 0..;
    points.retain(|p| {
        let place = place.next();
        let mut out = [0.0; 8];
        for k in 0..8 {
            out[k] = nx[k] * p.x + ny[k] * p.y - side[k];
        }
        out.iter().fold(f32::MIN, |m, &o| m.max(o)) >= -same
            || far.iter().any(|&(_, i)| Some(i) == place)
    });
}

/// If all points that were kept are above the deepest one, it joins them, or takes the place of the one that
/// is missed least. Without it a body would sink in by as much as the others are higher.
fn keep_deepest(points: &mut Vec<Flat>, deepest: Flat, same: f32) {
    let least = points.iter().fold(f32::MAX, |m, p| m.min(p.spot.gap));
    if deepest.spot.gap >= least - HIGHER {
        return;
    }
    if points.len() < POINTS {
        points.push(deepest);
        return;
    }
    let area = |ring: &[Flat]| {
        let mut most = 0f32;
        for (i, a) in ring.iter().enumerate() {
            for (j, b) in ring.iter().enumerate().skip(i + 1) {
                for c in &ring[j + 1..] {
                    let area = (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x);
                    most = most.max(area.abs());
                }
            }
        }
        most
    };
    let (mut place, mut most) = (0, f32::MIN);
    for i in 0..points.len() {
        let old = std::mem::replace(&mut points[i], deepest);
        let area = area(points);
        points[i] = old;
        // Of those that are missed as little the highest goes, whatever their order.
        let as_well = area >= most - same * same && old.spot.gap > points[place].spot.gap;
        if area > most + same * same || as_well {
            (place, most) = (i, area);
        }
    }
    points[place] = deepest;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifold::Feature;

    /// What is kept of `count` points that all have the same gap.
    fn kept(count: usize, place: impl Fn(f32) -> (f32, f32)) -> Vec<Flat> {
        let flat = |i: usize| {
            let (x, y) = place(i as f32);
            let spot = Spot {
                at: Vec3::new(x, y, 0.0),
                gap: 0.01,
                feature: i as Feature,
                triangle: 0,
            };
            Flat { x, y, spot }
        };
        let mut points = (0..count).map(flat).collect();
        reduce(&mut points, SAME);
        points
    }

    /// However many there are, and wherever they lie, something is kept and it lies as far apart.
    #[test]
    fn points_that_hold_best_are_picked_from_any() {
        for count in [1, 2, 5, 13, 70] {
            assert_eq!(kept(count, |_| (0.3, 0.1)).len(), 1, "{count} in one place");
            let line = kept(count, |i| (i * 0.1, i * 0.05));
            assert_eq!(line.len(), count.min(2), "{count} on a line");
            let long = line.iter().fold(0f32, |m, p| m.max(p.x));
            assert_eq!(long, (count - 1) as f32 * 0.1, "{count} on a line");
        }
        // Rings within each other: four of the outermost, that span nearly a square in it.
        for count in [16, 64, 160] {
            let round = kept(count, |i| {
                let (sin, cos) = (i * std::f32::consts::TAU / 16.0).sin_cos();
                let radius = 1.0 / (1.0 + (i / 16.0).floor());
                (radius * cos, radius * sin)
            });
            assert_eq!(round.len(), 4, "{count} all around");
            for p in &round {
                assert!((p.x * p.x + p.y * p.y - 1.0).abs() < 1e-3, "{round:?}");
            }
            let middle = round.iter().fold((0.0, 0.0), |m, p| (m.0 + p.x, m.1 + p.y));
            assert!(middle.0.abs() + middle.1.abs() < 1.0, "{round:?}");
        }
    }
}
