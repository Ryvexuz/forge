//! Brings one contact up to date: from where its bodies are to points in the world, with what the
//! last step pushed there.
//!
//! Follows Box3D's `b3UpdateContact` and `b3CollideTask` (MIT, © Erin Catto).

use crate::body::{Body, Kind, flag as body_flag};
use crate::collide::convex;
use crate::collider::Collider;
use crate::contact::{Contact, flag};
use crate::manifold::{LocalManifold, Manifold, Point};
use crate::math::{Mat3, Pose, Quat, Vec3};
use crate::shape::Shape;
use crate::tuning::{RECYCLE_DISTANCE, RECYCLE_TURN, SPECULATIVE};

/// Finds the points of `contact` for where its bodies are now, or keeps those it has if the two
/// hardly moved against each other. `colliders` and `bodies` are those that it names, in its order.
///
/// Sets [`flag::TOUCHING`], [`flag::BEGAN`], [`flag::ENDED`], [`flag::RECYCLED`] and, if the boxes
/// of the two no longer overlap, [`flag::APART`]. It reads and writes nothing else, so any number of
/// contacts can be done at once.
pub fn refresh(contact: &mut Contact, colliders: [&Collider; 2], bodies: [&Body; 2]) {
    let was_touching = contact.is_touching();
    contact.flags &= !(flag::BEGAN | flag::ENDED | flag::APART | flag::RECYCLED);

    if !colliders[0].fat.overlaps(colliders[1].fat) {
        contact.flags &= !(flag::TOUCHING | flag::KNOWN);
        contact.flags |= flag::APART | if was_touching { flag::ENDED } else { 0 };
        clear(contact);
        return;
    }
    let poses = bodies.map(|b| b.pose);
    let b_in_a = poses[0].seen(&poses[1]);
    if contact.flags & flag::KNOWN != 0 && hardly_moved(contact, &b_in_a, bodies) {
        contact.flags |= flag::RECYCLED;
        follow(contact, bodies);
        return;
    }

    contact.then = b_in_a;
    contact.turns = poses.map(|p| p.turn);
    contact.flags |= flag::KNOWN;
    let shapes = colliders.map(|c| &c.shape);
    let mut found = LocalManifold::default();
    convex(
        shapes[0],
        shapes[1],
        &b_in_a,
        &mut contact.cache,
        &mut found,
    );
    let least = found.points().iter().fold(f32::MAX, |m, p| m.min(p.gap));
    contact.manifold = if found.count > 0 {
        let old = std::mem::take(&mut contact.manifold);
        in_world(&found, bodies, std::slice::from_ref(&old))
    } else {
        Manifold::default()
    };
    // A sensor tells of what is in it, not of what is about to be.
    let touching = if contact.flags & flag::SENSOR != 0 {
        least <= 0.0
    } else {
        found.count > 0
    };
    if touching {
        rub(contact, colliders, bodies);
        contact.flags |= flag::TOUCHING;
    } else {
        contact.flags &= !flag::TOUCHING;
    }
    if touching != was_touching {
        contact.flags |= if touching { flag::BEGAN } else { flag::ENDED };
    }
}

fn clear(contact: &mut Contact) {
    contact.manifold.count = 0;
    if let Some(surface) = &mut contact.surface {
        surface.manifolds.clear();
    }
}

/// Whether nothing of the two can have moved farther against the other than what the points they
/// have allow for.
fn hardly_moved(contact: &Contact, b_in_a: &Pose, bodies: [&Body; 2]) -> bool {
    if (bodies[0].flags | bodies[1].flags) & body_flag::FAST != 0
        || contact.flags & flag::SENSOR != 0
    {
        return false;
    }
    let most = if contact.is_touching() {
        RECYCLE_DISTANCE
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
    moved + angle * reach(bodies[0]).max(reach(bodies[1])) < most
}

fn dot(a: Quat, b: Quat) -> f32 {
    a.w * b.w + a.x * b.x + a.y * b.y + a.z * b.z
}

/// The points stay where they are on both bodies, and only how far apart they are is new. That is
/// what the solver does within a step too, so a pile that has come to rest gets no news to react to.
fn follow(contact: &mut Contact, bodies: [&Body; 2]) {
    if contact.manifolds().is_empty() {
        return;
    }
    let turns: [Mat3; 2] =
        [0, 1].map(|i| (bodies[i].pose.turn * contact.turns[i].conjugate()).to_mat3());
    let centres = bodies[1].centre - bodies[0].centre;
    for manifold in contact.manifolds_mut() {
        let normal = manifold.normal;
        for p in manifold.points_mut() {
            let apart = centres + (turns[1].mul_vec3(p.b) - turns[0].mul_vec3(p.a));
            p.gap = p.base + apart.dot(normal);
        }
    }
}

/// Turns points in the space of the first body into those of the world, and gives them the impulses
/// that `old` ones had at the same place.
pub(crate) fn in_world(found: &LocalManifold, bodies: [&Body; 2], old: &[Manifold]) -> Manifold {
    let pose = &bodies[0].pose;
    let turn = pose.turn.to_mat3();
    let normal = turn.mul_vec3(found.normal);
    let mut out = Manifold {
        normal,
        count: found.count as u32,
        triangle: found.triangle,
        ..Manifold::default()
    };
    // Differences first, so that nothing is lost far from the middle of the world.
    let from_centre = pose.at - bodies[0].centre;
    let centres = bodies[0].centre - bodies[1].centre;
    for (p, new) in out.points.iter_mut().zip(found.points()) {
        let a = turn.mul_vec3(new.at) + from_centre;
        *p = Point {
            a,
            b: a + centres,
            gap: new.gap,
            base: new.gap,
            feature: new.feature,
            ..Point::default()
        };
    }
    let Some(old) = old
        .iter()
        .find(|m| m.count > 0 && m.triangle == found.triangle)
    else {
        return out;
    };
    // Rubbing goes on unless it is another side that touches.
    if old.normal.dot(normal) > 0.9 {
        out.friction = old.friction;
        out.twist = old.twist;
        out.rolling = old.rolling;
        inherit(&mut out, old);
    }
    out
}

/// Each new point takes the impulse of the old one with its feature, and if there is none, of the
/// nearest one that is left: where edges lie exactly on each other rounding decides which of them a
/// corner belongs to.
fn inherit(new: &mut Manifold, old: &Manifold) {
    let mut left = old.points;
    let left = &mut left[..old.count as usize];
    let mut lost = 0u32;
    for (i, p) in new.points_mut().iter_mut().enumerate() {
        match left
            .iter_mut()
            .find(|o| o.push >= 0.0 && o.feature == p.feature)
        {
            Some(o) => {
                p.push = o.push;
                o.push = -1.0;
            }
            None => lost |= 1 << i,
        }
    }
    if lost == 0 {
        return;
    }
    for (i, p) in new.points_mut().iter_mut().enumerate() {
        if lost >> i & 1 == 0 {
            continue;
        }
        let mut nearest = None;
        let mut least = SPECULATIVE * SPECULATIVE;
        for (j, o) in left.iter().enumerate() {
            // A point that slides stays near on one of the two.
            let far = (o.a - p.a).length_sq().min((o.b - p.b).length_sq());
            if o.push >= 0.0 && far < least {
                (nearest, least) = (Some(j), far);
            }
        }
        if let Some(j) = nearest {
            p.push = left[j].push;
            left[j].push = -1.0;
        }
    }
}

/// What the materials of the two say, which may have changed since the last step.
fn rub(contact: &mut Contact, colliders: [&Collider; 2], bodies: [&Body; 2]) {
    let [a, b] = colliders.map(|c| &c.material);
    contact.friction = 0.5 * (a.friction + b.friction);
    contact.bounce = 0.5 * (a.bounce + b.bounce);
    let rolling = a.rolling.max(b.rolling);
    contact.rolling = if rolling > 0.0 {
        let radius = |c: &Collider| match &c.shape {
            Shape::Sphere(s) => s.radius,
            Shape::Capsule(s) => s.radius,
            // They roll little by themselves.
            Shape::Hull(h) => 0.25 * h.inner,
            #[allow(unreachable_patterns)]
            _ => 0.0,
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
mod tests;
