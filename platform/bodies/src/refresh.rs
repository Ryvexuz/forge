//! Brings one contact up to date: from where its bodies are to points in the world, with what the
//! last step pushed there.
//!
//! Follows Box3D's `b3UpdateContact` and `b3CollideTask` (MIT, © Erin Catto).

use std::cell::RefCell;

use crate::axle::Axle;
use crate::body::{Body, Kind, flag as body_flag};
use crate::collide::{convex, rolling};
use crate::collider::Collider;
use crate::contact::{Contact, SurfaceContact, flag};
use crate::hull::LEAST_THICKNESS;
use crate::manifold::{Cache, LocalManifold, LocalPoint, Manifold, Point};
use crate::math::{Mat3, Pose, Quat, Vec3, quat_between, turned};
use crate::shape::Shape;
use crate::surface::{self, Surface};
use crate::sweep::middle_of;
use crate::tuning::{
    POINTS, RECYCLE_DISTANCE, RECYCLE_SLOW, RECYCLE_TURN, SPECULATIVE, SURFACE_REST,
};

/// What rolls and runs past others faster than this, in metres per second, are looked at anew
/// in each step. Slower ones are about to fall asleep.
const ROLLS: f32 = 0.07;
/// How many steps ahead they are looked at; see [`Soon`]. Less for what is pressed hard, which
/// would swing past where it should be, and farther each time.
const AHEAD: f32 = 2.0;
/// Pressed harder than this, about seven times what a thing weighs, it is stuck and does not roll. Deep
/// in each other the way out of two rims turns much with little, and looked at anew they would shake.
const STUCK: f32 = 0.1;
/// What turns farther in a step, in radians, touches with other corners at its end. It is the turn from which on
/// points are not kept either, see [`RECYCLE_TURN`].
const TIPS: f32 = 0.175;
/// Deeper than this, in metres, and deeper than they could have come in a step, two were put into each other…
const LEAST_PLACED: f32 = 0.01;
/// …and leave each other by this part of what is left in a second, but at least so fast, in metres per second.
const PLACED_RATE: f32 = 2.0;
const PLACED_SPEED: f32 = 0.2;
/// Which triangles touch changes all the time, so an old manifold is known by where it points.
const SAME_WAY: f32 = 0.995;

/// Finds the points of `contact` for where its bodies are now, or keeps those it has if the two
/// hardly moved against each other. `colliders` and `bodies` are those that it names, in its order.
///
/// Sets [`flag::TOUCHING`], [`flag::BEGAN`], [`flag::ENDED`], [`flag::RECYCLED`] and, if the boxes
/// of the two no longer overlap, [`flag::APART`]. For that a body with a new box has to have
/// [`body_flag::NEW_BOX`]. It reads and writes nothing else, so any number of
/// contacts can be done at once.
pub fn refresh(contact: &mut Contact, colliders: [&Collider; 2], bodies: [&Body; 2], dt: f32) {
    let was_touching = contact.is_touching();
    let known = contact.flags;
    let old = known & !(flag::BEGAN | flag::ENDED | flag::APART | flag::RECYCLED);

    // They overlap for as long as nobody gives one of them another box.
    if (bodies[0].flags | bodies[1].flags) & body_flag::NEW_BOX != 0
        && !colliders[0].fat.overlaps(colliders[1].fat)
    {
        contact.flags = old & !(flag::TOUCHING | flag::KNOWN);
        contact.flags |= flag::APART | if was_touching { flag::ENDED } else { 0 };
        clear(contact);
        return;
    }
    let poses = bodies.map(|b| b.pose);
    let b_in_a = poses[0].seen(&poses[1]);
    // Most contacts are kept, and those should need no more memory than they must: two lines of the
    // contact and one of each body. What is written here has to be fetched by whoever solves it.
    let rocks = if old & flag::KNOWN == 0 {
        // The solver knows where a ball touches as its body leans, and with points from later it would
        // stop swinging too soon.
        (0..2).any(|i| colliders[i].shape.rocks() && bodies[i].axle != Axle::OnBalls)
    } else {
        old & flag::ROCKS != 0
    };
    let old = old & !flag::ROCKS | if rocks { flag::ROCKS } else { 0 };
    // Where a limb goes is up to its joints as well.
    let free = || bodies.iter().all(|b| b.joints.is_empty());
    let tips = tips(bodies, dt);
    let rocks = rocks && free() && !tips;
    let pressed = if rocks {
        pressed(contact, bodies, dt)
    } else {
        0.0
    };
    let rolls = if rocks {
        pressed < STUCK
    } else {
        leans(bodies) && free()
    } && speed(bodies) > ROLLS;
    if old & flag::KNOWN != 0
        && contact.placed == 0.0
        && !rolls
        && hardly_moved(contact, &b_in_a, bodies, dt)
    {
        if known != old | flag::RECYCLED {
            contact.flags = old | flag::RECYCLED;
        }
        return;
    }

    contact.flags = old & !flag::AHEAD;
    contact.then = b_in_a;
    contact.turns = poses.map(|p| p.turn);
    contact.flags |= flag::KNOWN;
    let shapes = colliders.map(|c| &c.shape);
    let surface = Surface::of(shapes[0]);
    let (soon, b_in_a) = if rocks && contact.is_solid() {
        contact.flags |= flag::AHEAD;
        let soon = Soon::after(AHEAD * dt / (1.0 + 20.0 * pressed), bodies);
        let b_in_a = soon.poses[0].seen(&soon.poses[1]);
        (soon, b_in_a)
    } else {
        (Soon::now(bodies), b_in_a)
    };
    let (count, least) = match surface {
        Some(surface) => on_surface(contact, &surface, shapes[1], &b_in_a, &soon),
        None => between(contact, shapes, &b_in_a, &soon),
    };
    if contact.is_solid() && tips {
        add_what_comes(contact, shapes, bodies, dt);
    }
    // A sensor tells of what is in it, not of what is about to be.
    let touching = if contact.flags & flag::SENSOR != 0 {
        least <= 0.0
    } else {
        count > 0
    };
    if touching {
        rub(contact, colliders, bodies);
        contact.flags |= flag::TOUCHING;
    } else {
        contact.flags &= !flag::TOUCHING;
    }
    if touching != was_touching {
        contact.flags |= if touching { flag::BEGAN } else { flag::ENDED };
        contact.placed = if touching && contact.is_solid() && free() {
            let deep = -least - came(bodies);
            if deep > LEAST_PLACED { deep } else { 0.0 }
        } else {
            0.0
        };
    }
    if contact.placed > 0.0 {
        leave_gently(contact, -least, dt);
    }
}

/// How far any place of one can have come towards the other in the last step.
fn came(bodies: [&Body; 2]) -> f32 {
    let [a, b] = bodies.map(|b| {
        let turn = b.pose.turn * b.last_turn.conjugate();
        let turned = 2.0 * Vec3::new(turn.x, turn.y, turn.z).length() * b.outer;
        (b.centre - b.last_centre, turned)
    });
    (b.0 - a.0).length() + a.1 + b.1
}

/// Two that were put into each other are not driven apart like what sinks in, or whatever is jammed between
/// walls would be shot out. They get no deeper, and leave each other slowly.
///
/// Not what has joints: a cape in which limbs appear as somebody falls has to get out from between them.
fn leave_gently(contact: &mut Contact, deep: f32, dt: f32) {
    let placed = contact.placed;
    let less = (placed * PLACED_RATE).max(PLACED_SPEED) * dt;
    contact.placed = (placed.min(deep) - less).max(0.0);
    let placed = contact.placed;
    for manifold in contact.manifolds_mut() {
        for (point, base) in manifold.points.iter_mut().zip(&mut manifold.bases) {
            point.gap += placed;
            *base += placed;
        }
    }
}

/// Finds the points of two convex shapes. Returns how many there are and the smallest gap.
fn between(contact: &mut Contact, shapes: [&Shape; 2], b_in_a: &Pose, soon: &Soon) -> (usize, f32) {
    let mut found = LocalManifold::default();
    convex(shapes[0], shapes[1], b_in_a, &mut contact.cache, &mut found);
    contact.manifold = if found.count > 0 {
        in_world(&found, soon, Some(&contact.manifold))
    } else {
        Manifold::default()
    };
    (found.count, least_gap(&found))
}

/// Whether one of them is small, not round, and tips over by so much in a step that it ends on other corners than
/// it began.
fn tips(bodies: [&Body; 2], dt: f32) -> bool {
    let kind = body_flag::SMALL | body_flag::HAS_AXLE;
    let far = TIPS / dt;
    let tips = |b: &Body| b.flags & kind == body_flag::SMALL && b.spin.length_sq() > far * far;
    bodies.into_iter().any(tips)
}

/// Adds the places that will touch when the step is over. A grain of a few millimetres rolls over several corners
/// within one, and would sink in until the next step tells of the next one, again and again.
fn add_what_comes(contact: &mut Contact, shapes: [&Shape; 2], bodies: [&Body; 2], dt: f32) {
    thread_local! {
        static LATER: RefCell<(SurfaceContact, Vec<LocalManifold>)> = RefCell::default();
    }
    let soon = Soon::after(dt, bodies);
    let b_in_a = soon.poses[0].seen(&soon.poses[1]);
    LATER.with_borrow_mut(|(seen, found)| {
        found.clear();
        if let Some(surface) = Surface::of(shapes[0]) {
            seen.clear();
            on_triangles(
                &surface,
                shapes[1],
                &contact.then,
                &b_in_a,
                &soon,
                seen,
                found,
            );
        } else {
            let mut one = LocalManifold::default();
            convex(shapes[0], shapes[1], &b_in_a, &mut Cache::Nothing, &mut one);
            found.push(one);
        }
        for later in found.iter() {
            let normal = soon.poses[0].way(later.normal);
            let alike = |m: &&mut Manifold| m.count > 0 && m.normal.dot(normal) > SAME_WAY;
            if let Some(now) = contact.manifolds_mut().iter_mut().find(alike) {
                for point in later.points() {
                    add_later(now, point, &soon, bodies);
                }
            }
        }
    });
}

/// Adds a point of later to those of now, or puts it in the place of the highest. Its place on each body is taken
/// back to where that is now.
fn add_later(now: &mut Manifold, point: &LocalPoint, soon: &Soon, bodies: [&Body; 2]) {
    let count = now.count as usize;
    if now.features[..count].contains(&point.feature) {
        return;
    }
    let at = soon.poses[0].way(point.at) + (soon.poses[0].at - soon.centres[0]);
    let half = now.normal * (0.5 * point.gap);
    let back = |i: usize, arm: Vec3| soon.turns[i].transpose().mul_vec3(arm);
    let first = back(0, at - half);
    let apart = soon.centres[1] - soon.centres[0];
    let second = back(1, at + half - apart) + (bodies[1].centre - bodies[0].centre);
    let gap = (second - first).dot(now.normal);
    // The arm counts for the one that turns.
    let whirls = |b: &Body| b.spin.length_sq() * b.outer;
    let a = if whirls(bodies[1]) > whirls(bodies[0]) {
        second - now.normal * (0.5 * gap)
    } else {
        first + now.normal * (0.5 * gap)
    };
    let place = if count < POINTS {
        now.count += 1;
        count
    } else {
        let higher = |m: usize, i: usize| {
            if now.points[i].gap > now.points[m].gap {
                i
            } else {
                m
            }
        };
        (1..count).fold(0, higher)
    };
    now.points[place] = Point { a, gap };
    (now.bases[place], now.features[place]) = (gap, point.feature);
    (now.pushes.last[place], now.pushes.total[place]) = (0.0, 0.0);
}

fn least_gap(found: &LocalManifold) -> f32 {
    found.points().iter().fold(f32::MAX, |m, p| m.min(p.gap))
}

/// Where a shape touches a surface once it is where `b_in_a` puts it. In this step it was where `then` does.
fn on_triangles(
    surface: &Surface,
    shape: &Shape,
    then: &Pose,
    b_in_a: &Pose,
    soon: &Soon,
    seen: &mut SurfaceContact,
    found: &mut Vec<LocalManifold>,
) {
    let middle = middle_of(shape);
    seen.back = then.point(middle) - b_in_a.point(middle);
    match shape {
        Shape::Round(round) => {
            rolling::on_surface(surface, round, b_in_a, soon.poses[0].turn, seen, found);
        }
        _ => surface::collide(surface, shape, b_in_a, seen, found),
    }
}

/// The same for a surface and a convex shape. How many manifolds there are is counted here.
fn on_surface(
    contact: &mut Contact,
    surface: &Surface,
    shape: &Shape,
    b_in_a: &Pose,
    soon: &Soon,
) -> (usize, f32) {
    thread_local! {
        static LISTS: RefCell<(Vec<LocalManifold>, Vec<Manifold>)> = RefCell::default();
    }
    let seen = contact.surface.get_or_insert_default();
    LISTS.with_borrow_mut(|(found, old)| {
        on_triangles(surface, shape, &contact.then, b_in_a, soon, seen, found);
        old.clear();
        old.extend_from_slice(&seen.manifolds);
        seen.manifolds.clear();
        // Things rest above a surface, and a sensor asks for what one sees.
        let mut least = f32::MAX;
        for one in found.iter() {
            least = least.min(least_gap(one) + SURFACE_REST);
            let normal = soon.poses[0].way(one.normal);
            let mut like = None;
            let mut most = SAME_WAY;
            for (i, old) in old.iter().enumerate() {
                let cos = old.normal.dot(normal);
                if cos > most {
                    (like, most) = (Some(i), cos);
                }
            }
            let like = like.map(|i| old.swap_remove(i));
            seen.manifolds.push(in_world(one, soon, like.as_ref()));
        }
        (found.len(), least)
    })
}

fn clear(contact: &mut Contact) {
    contact.manifold.count = 0;
    if let Some(surface) = &mut contact.surface {
        surface.manifolds.clear();
    }
}

/// Whether nothing of the two can have moved farther against the other than what the points they
/// have allow for.
///
/// Only how the two go against each other counts. Once nothing that was fast kept its points, as in Box3D: a
/// tower on a fast wagon fell over then, and bricks that a blow drove together lost their grip on each other.
fn hardly_moved(contact: &Contact, b_in_a: &Pose, bodies: [&Body; 2], dt: f32) -> bool {
    if contact.flags & flag::SENSOR != 0 {
        return false;
    }
    let slow = |b: &Body| b.kind != Kind::Dynamic || b.flags & body_flag::SLOW != 0;
    let most = if contact.is_touching() {
        if bodies.into_iter().all(slow) {
            RECYCLE_SLOW
        } else {
            RECYCLE_DISTANCE
        }
    } else {
        // It has no points, and where some would be may be this near.
        SPECULATIVE
    };
    let moved = b_in_a.at.distance(contact.then.at);
    let turned = |i: usize| {
        let cos = dot(bodies[i].pose.turn, contact.turns[i]);
        cos * cos
    };
    if moved >= most || turned(0).min(turned(1)) <= RECYCLE_TURN {
        return false;
    }
    // Twice the sine of half the angle is about the angle, and the farthest point turns with it.
    let turn = contact.then.turn.conjugate() * b_in_a.turn;
    let angle = 2.0 * (turn.x * turn.x + turn.y * turn.y + turn.z * turn.z).sqrt();
    let reach = |b: &Body| match b.kind {
        Kind::Static => 0.0,
        _ => b.outer,
    };
    let reach = reach(bodies[0]).max(reach(bodies[1]));
    let moved = moved + angle * reach;
    if moved >= most || (bodies[0].flags | bodies[1].flags) & body_flag::FAST == 0 {
        return moved < most;
    }
    // Where a limb goes is up to its joints as well, so those of what has any are looked for anew.
    if bodies.iter().any(|b| !b.joints.is_empty()) {
        return false;
    }
    // What goes far for its size within a step comes down on other corners than those it has.
    let [a, b] = bodies;
    let runs = b.velocity - a.velocity - a.spin.cross(b.centre - a.centre);
    let next = (runs.length() + (b.spin - a.spin).length() * reach) * dt;
    let inner = |b: &Body| match b.kind {
        Kind::Dynamic => b.inner,
        _ => f32::MAX,
    };
    moved.max(next) <= 0.5 * inner(a).min(inner(b))
}

fn dot(a: Quat, b: Quat) -> f32 {
    a.w * b.w + a.x * b.x + a.y * b.y + a.z * b.z
}

/// The new gaps of a contact with [`flag::RECYCLED`]. The points stay where they are on both bodies, and only
/// how far apart they are is new. That is what the solver does within a step too, so a pile that has come
/// to rest gets no news to react to.
///
/// With several threads the solver does this as it reads the points. Done twice it changes nothing.
/// As Box3D's `b3PrepareRecycledContact` (MIT, © Erin Catto).
pub(crate) fn follow(contact: &mut Contact, bodies: [&Body; 2]) {
    if contact.manifolds().is_empty() {
        return;
    }
    let back = [0, 1].map(|i| {
        let turn = bodies[i].pose.turn * contact.turns[i].conjugate();
        takes(bodies[i], contact.turns[i], turn).conjugate()
    });
    let centres = bodies[1].centre - bodies[0].centre;
    for manifold in contact.manifolds_mut() {
        let Manifold {
            normal,
            between,
            bases,
            ..
        } = *manifold;
        // Turning the normal back once is as good as turning every point on.
        let [one, two] = back.map(|back| back.rotate_vec(normal));
        let (common, other) = (centres.dot(normal) + between.dot(two), two - one);
        for (p, base) in manifold.points_mut().iter_mut().zip(bases) {
            p.gap = base + (common + p.a.dot(other));
        }
    }
}

/// How far the push of the last step would turn the lighter one within a step, in radians, if it all
/// went into turning it. About 0.015 for something that lies on the ground.
fn pressed(contact: &Contact, bodies: [&Body; 2], dt: f32) -> f32 {
    let pushes = contact.manifolds().iter().flat_map(|m| m.pushes.total);
    let push: f32 = pushes.sum();
    // The inertia of most things is about that of their mass at 0.6 of their size.
    let [a, b] = bodies.map(|b| b.inverse_mass / (0.4 * b.outer.max(LEAST_THICKNESS)));
    push * a.max(b) * dt
}

/// Whether one of them touches with a ball, and has its weight not in the middle of that. As it leans, its
/// weight goes to the side of where it touches. With points from some steps ago the ground pushes it back
/// too late, and it swings higher and higher however short the steps are.
fn leans(bodies: [&Body; 2]) -> bool {
    bodies.iter().any(|b| b.flags & body_flag::LEANS != 0)
}

/// The fastest that any place of one can run past the other.
fn speed(bodies: [&Body; 2]) -> f32 {
    let [a, b] = bodies.map(|b| match b.kind {
        Kind::Static => 0.0,
        _ => b.spin.length() * b.outer,
    });
    (bodies[1].velocity - bodies[0].velocity).length() + a + b
}

/// What `turn` does to the places where a body touches that was turned like `was` before. What is round
/// touches right below its axle however it turns about that, so for it only what turns the axle counts.
fn takes(body: &Body, was: Quat, turn: Quat) -> Quat {
    if body.kind != Kind::Static && body.flags & body_flag::HAS_AXLE == 0 {
        return turn;
    }
    match (body.kind, body.axle) {
        (Kind::Static, _) | (_, Axle::Ball) => Quat::IDENTITY,
        (_, Axle::Round(_) | Axle::Balls(_)) => {
            let axle = was.rotate_vec(body.axle.way().unwrap_or(Vec3::Y));
            quat_between(axle, turn.rotate_vec(axle))
        }
        _ => turn,
    }
}

/// Where the two of a contact are when their points are looked for.
///
/// For barrels and capsules that are round about their weight that is a little later. The solver keeps the normal and the levers for a whole
/// step, but where a round thing touches runs on as it rolls. With those from the beginning a barrel
/// that rocks between two others sinks into them a little in each step, is pushed out again for
/// nothing and swings higher and higher. With those from the middle its swing stays the same, and with
/// later ones it dies down, the sooner the later they are. Rolling straight on is right with all.
struct Soon {
    poses: [Pose; 2],
    centres: [Vec3; 2],
    /// What their turning until then does, and how much farther the second centre is from the first.
    turns: [Mat3; 2],
    apart: Vec3,
}

impl Soon {
    fn now(bodies: [&Body; 2]) -> Self {
        Self {
            poses: bodies.map(|b| b.pose),
            centres: bodies.map(|b| b.centre),
            turns: [Mat3::IDENTITY; 2],
            apart: Vec3::ZERO,
        }
    }

    /// In `seconds`, or sooner if they are so fast that they might be in each other by then. The first
    /// one only turns, and the second goes on as seen from there.
    fn after(seconds: f32, bodies: [&Body; 2]) -> Self {
        const FARTHEST: f32 = 2.0 * SPECULATIVE;
        // Something small would be through the ground by then.
        let size = |b: &Body| match b.kind {
            Kind::Static => f32::MAX,
            _ => b.outer,
        };
        let most = FARTHEST.min(size(bodies[0])).min(size(bodies[1]));
        let seconds = seconds.min(most / speed(bodies).max(1e-6));
        let apart = (bodies[1].velocity - bodies[0].velocity) * seconds;
        let centres = [bodies[0].centre, bodies[1].centre + apart];
        let turns = bodies.map(|b| turned(Quat::IDENTITY, b.spin * seconds));
        let poses = [0, 1].map(|i| {
            let turn = turns[i] * bodies[i].pose.turn;
            Pose::new(centres[i] - turn.rotate_vec(bodies[i].local_centre), turn)
        });
        Self {
            poses,
            centres,
            turns: [0, 1].map(|i| takes(bodies[i], bodies[i].pose.turn, turns[i]).to_mat3()),
            apart,
        }
    }

    /// How much farther apart `a` and `b` get until then, two places from the centres.
    fn parts(&self, a: Vec3, b: Vec3) -> Vec3 {
        let turns = (self.turns[1].mul_vec3(b) - b) - (self.turns[0].mul_vec3(a) - a);
        self.apart + turns
    }
}

/// Turns points in the space of the first body into those of the world, and gives them the impulses
/// that `old`, if there is one, had at the same place.
fn in_world(found: &LocalManifold, soon: &Soon, old: Option<&Manifold>) -> Manifold {
    let turn = soon.poses[0].turn.to_mat3();
    let normal = turn.mul_vec3(found.normal);
    let mut out = Manifold {
        normal,
        between: soon.centres[0] - soon.centres[1],
        count: found.count as u32,
        triangle: found.triangle,
        ..Manifold::default()
    };
    // Differences first, so that nothing is lost far from the middle of the world.
    let from_centre = soon.poses[0].at - soon.centres[0];
    for (i, new) in found.points().iter().enumerate() {
        let a = turn.mul_vec3(new.at) + from_centre;
        // The gap of now is what leads to the one found.
        let gap = new.gap - soon.parts(a, a + out.between).dot(normal);
        out.points[i] = Point { a, gap };
        out.bases[i] = gap + soon.apart.dot(normal);
        out.features[i] = new.feature;
    }
    // Rubbing goes on unless it is another side that touches.
    if let Some(old) = old
        && old.count > 0
        && old.normal.dot(normal) > 0.9
    {
        out.pushes.friction = old.pushes.friction;
        out.pushes.twist = old.pushes.twist;
        out.pushes.rolling = old.pushes.rolling;
        inherit(&mut out, old);
    }
    out
}

/// Each new point takes the impulse of the old one with its feature, and if there is none, of the
/// nearest one that is left: where edges lie exactly on each other rounding decides which of them a
/// corner belongs to.
fn inherit(new: &mut Manifold, old: &Manifold) {
    // What is given away is less than nothing from then on.
    let mut left = old.pushes.last;
    let left = &mut left[..old.count as usize];
    let mut lost = 0u32;
    for i in 0..new.count as usize {
        let feature = new.features[i];
        match (0..left.len()).find(|&j| left[j] >= 0.0 && old.features[j] == feature) {
            Some(j) => new.pushes.last[i] = std::mem::replace(&mut left[j], -1.0),
            None => lost |= 1 << i,
        }
    }
    if lost == 0 {
        return;
    }
    for i in (0..new.count as usize).filter(|i| lost >> i & 1 != 0) {
        let mut nearest = None;
        let mut least = SPECULATIVE * SPECULATIVE;
        for (j, &push) in left.iter().enumerate() {
            // A point that slides stays near on one of the two.
            let on_first = (old.points[j].a - new.points[i].a).length_sq();
            let far = on_first.min((old.from_second(j) - new.from_second(i)).length_sq());
            if push >= 0.0 && far < least {
                (nearest, least) = (Some(j), far);
            }
        }
        if let Some(j) = nearest {
            new.pushes.last[i] = std::mem::replace(&mut left[j], -1.0);
        }
    }
}

/// What the materials of the two say, which may have changed since the last step.
fn rub(contact: &mut Contact, colliders: [&Collider; 2], bodies: [&Body; 2]) {
    let [mut a, b] = colliders.map(|c| c.material);
    if let Some(seen) = &contact.surface {
        a = surface::material(seen, &colliders[0].materials).unwrap_or(a);
    }
    contact.friction = 0.5 * (a.friction + b.friction);
    contact.bounce = 0.5 * (a.bounce + b.bounce);
    let rolling = a.rolling.max(b.rolling);
    contact.rolling = if rolling > 0.0 {
        let radius = |c: &Collider| match &c.shape {
            Shape::Sphere(s) => s.radius,
            Shape::Capsule(s) => s.radius,
            Shape::Round(r) => r.bottom.max(r.top),
            // They roll little by themselves.
            Shape::Hull(h) => 0.25 * h.inner,
            Shape::Large(h) => 0.25 * h.inner,
            Shape::Mesh { .. } | Shape::Height(_) => 0.0,
        };
        rolling * radius(colliders[0]).max(radius(colliders[1]))
    } else {
        0.0
    };
    contact.belt = if a.belt == Vec3::ZERO && b.belt == Vec3::ZERO {
        Vec3::ZERO
    } else {
        bodies[0].pose.way(a.belt) - bodies[1].pose.way(b.belt)
    };
}

#[cfg(test)]
pub(crate) mod tests;
