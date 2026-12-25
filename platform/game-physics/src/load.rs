//! What a joint holds.
//!
//! Rapier's own numbers for that are those of its equations, which it makes independent of each
//! other first. A weight at the end of a shelf then only shows up as a force, not as the twist at
//! the wall. This goes the same way once more, to get back to newtons and newton metres.

use rapier3d::prelude::*;

/// One of the equations of a joint: how it pushes and turns the second body, for one unit.
#[derive(Clone, Copy)]
struct Row {
    push: Vector,
    turns: [Vector; 2],
    impulse: f32,
    /// It holds in both directions, so that others leave its part to it.
    firm: bool,
}

/// How a body answers to a push.
struct Body {
    centre: Vector,
    /// Per kilogram, along the axes of the world.
    light: Vector,
    inverse: AngularInertia,
}

impl Body {
    fn of(body: &RigidBody) -> Self {
        let properties = body.mass_properties();
        Self {
            centre: body.center_of_mass(),
            light: properties.effective_inv_mass,
            inverse: properties.effective_world_inv_inertia,
        }
    }
}

fn axis(i: usize) -> Vector {
    Vector::new(
        f32::from(u8::from(i == 0)),
        f32::from(u8::from(i == 1)),
        f32::from(u8::from(i == 2)),
    )
}

/// Newton seconds and newton metre seconds at the joint, as the second body feels them.
pub(crate) fn held(joint: &ImpulseJoint, first: &RigidBody, second: &RigidBody) -> [Vector; 2] {
    let data = &joint.data;
    let frame = *first.position() * data.local_frame1;
    let other = *second.position() * data.local_frame2;
    let point = other.translation;
    let bodies = [Body::of(first), Body::of(second)];
    let turn = frame.rotation.inverse() * other.rotation;
    let side = if turn.w < 0.0 { -1.0 } else { 1.0 };
    let (real, imaginary) = (turn.w * side, Vector::new(turn.x, turn.y, turn.z) * side);

    let pushes = |i: usize, impulse, firm| {
        let push = frame.rotation * axis(i);
        let turns = [0, 1].map(|b: usize| (point - bodies[b].centre).cross(push));
        Row {
            push,
            turns,
            impulse,
            firm,
        }
    };
    let turning = |about: Vector, impulse, firm| Row {
        push: Vector::ZERO,
        turns: [frame.rotation * about; 2],
        impulse,
        firm,
    };

    let has = |axes: JointAxesMask, i: usize| axes.bits() & (1 << i) != 0;
    let locked = data.locked_axes;
    let coupled = data.coupled_axes;
    // The order is Rapier's.
    let mut rows = Vec::with_capacity(8);
    let (along, about) = joint.impulses.split_at(3);
    for (i, &impulse) in about.iter().enumerate() {
        if has(locked, i + 3) {
            let about = (axis(i) * real + imaginary.cross(axis(i))) * 0.5;
            rows.push(turning(about, impulse, true));
        }
    }
    for (i, &impulse) in along.iter().enumerate() {
        if has(locked, i) {
            rows.push(pushes(i, impulse, true));
        }
    }
    for i in 0..3 {
        if has(data.limit_axes, i + 3) && !has(locked | coupled, i + 3) {
            rows.push(turning(axis(i), data.limits[i + 3].impulse, false));
        }
    }
    for i in 0..3 {
        if has(data.limit_axes, i) && !has(locked | coupled, i) {
            rows.push(pushes(i, data.limits[i].impulse, false));
        }
    }
    separate(&mut rows, &bodies);

    // What moves the joint by itself has its own equations.
    for i in 0..3 {
        if has(data.motor_axes, i + 3) && !has(locked | coupled, i + 3) {
            rows.push(turning(axis(i), data.motors[i + 3].impulse, false));
        }
        if has(data.motor_axes, i) && !has(locked | coupled, i) {
            rows.push(pushes(i, data.motors[i].impulse, false));
        }
    }
    // Ropes and springs pull along the line between their ends.
    if has(coupled, 0) {
        let way = (point - frame.translation).normalize_or_zero();
        let pull = data.limits[0].impulse + data.motors[0].impulse;
        rows.push(Row {
            push: way,
            turns: [0, 1].map(|b: usize| (point - bodies[b].centre).cross(way)),
            impulse: pull,
            firm: false,
        });
    }

    let mut push = Vector::ZERO;
    let mut twist = Vector::ZERO;
    for row in rows {
        push -= row.push * row.impulse;
        twist -= row.turns[1] * row.impulse;
    }
    [push, twist - (point - bodies[1].centre).cross(push)]
}

/// Takes out of each equation what those before it do already.
fn separate(rows: &mut [Row], bodies: &[Body; 2]) {
    let light = bodies[0].light + bodies[1].light;
    let both = |a: &Row, b: &Row| {
        let turns = |i: usize| a.turns[i].dot(bodies[i].inverse * b.turns[i]);
        a.push.dot(light * b.push) + turns(0) + turns(1)
    };
    for j in 0..rows.len() {
        let (done, rest) = rows.split_at_mut(j + 1);
        let Some(done) = done.last().filter(|row| row.firm) else {
            continue;
        };
        let own = both(done, done);
        if own == 0.0 {
            continue;
        }
        for row in rest {
            let share = both(row, done) / own;
            row.push -= done.push * share;
            for (turn, theirs) in row.turns.iter_mut().zip(done.turns) {
                *turn -= theirs * share;
            }
        }
    }
}

/// How hard a body is to turn about an axis through a point, in kg m². Infinite if nothing turns
/// it.
pub(crate) fn inertia(body: &RigidBody, point: Vector, axis: Vector) -> f32 {
    if !body.is_dynamic() {
        return f32::INFINITY;
    }
    let own = &body.mass_properties().local_mprops;
    let turn = body.position().rotation * own.principal_inertia_local_frame;
    let within = turn.inverse() * axis;
    let away = (*body.position() * own.local_com - point).cross(axis);
    let parts = own.principal_inertia() * within * within;
    parts.x + parts.y + parts.z + own.mass() * away.length_squared()
}
