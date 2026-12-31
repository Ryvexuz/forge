//! What happens to bodies by themselves in a step: they are pulled down, slow down, spin and move.
//! Follows Box3D's `solver.c` (MIT, © Erin Catto).

use std::f32::consts::{PI, TAU};

use super::Weight;
use super::sym::Sym;
use crate::axle::{Axle, across};
use crate::body::{Body, Kind, State, flag};
use crate::math::{Mat3, Vec3, outside, unit};
use crate::math::{Quat, atan2, quat_between, turned};
use crate::step::Step;
use crate::tuning::{
    FAR_TURN, FAR_TURN_IN_HEAP, MOST_GIVEN, MOST_SPIN, MOST_TURN, ROLL_TURN, SIDES_BLUR,
};

/// What changes how fast a body is in every substep, the same in all of them. Rows like the first
/// half of a [`State`].
#[derive(Debug, Clone, Copy, Default)]
#[repr(C, align(64))]
pub struct Drive {
    /// Gained in a substep.
    pub velocity: Vec3,
    zero: f32,
    pub spin: Vec3,
    zero_too: f32,
    /// What a substep leaves of the velocity and the spin, zero along locked axes.
    pub keeps: Vec3,
    one: f32,
    pub spin_keeps: Vec3,
    one_too: f32,
}

/// The inertia without the axes that a body may not turn about.
pub fn free_to_turn(inverse: Mat3, flags: u32) -> Mat3 {
    let locked = flags & flag::LOCKED;
    if locked == 0 {
        return inverse;
    }
    let keep = free(Vec3::splat(1.0), locked >> 3);
    let [x, y, z] = inverse.cols.map(|column| free(column, locked >> 3));
    Mat3::from_cols(x * keep.x, y * keep.y, z * keep.z)
}

/// Zero along the locked axes, of which `locked` has the three bits.
#[inline]
pub fn free(v: Vec3, locked: u32) -> Vec3 {
    let keep = |v, axis: u32| if locked >> axis & 1 != 0 { 0.0 } else { v };
    Vec3::new(keep(v.x, 0), keep(v.y, 1), keep(v.z, 2))
}

/// The direction in the world of what a body is as good as round about in this step, zero for a ball.
fn axle(body: &Body, step: &Step) -> Option<Vec3> {
    let way = body.pose.turn.rotate_vec(body.axle.way()?);
    let blurs =
        !matches!(body.axle, Axle::Sides(_)) || way.dot(body.spin).abs() * step.dt > SIDES_BLUR;
    blurs.then_some(way)
}

/// The body as the substeps need it.
pub fn begin(body: &Body, step: &Step) -> (State, Weight, Drive) {
    let dynamic = body.kind == Kind::Dynamic;
    let mut flags = body.flags & !(flag::DYNAMIC | flag::ROUND | flag::ON_BALLS);
    if dynamic {
        flags |= flag::DYNAMIC;
    }
    if body.axle != Axle::None && axle(body, step).is_some() {
        flags |= flag::ROUND;
    }
    if body.axle == Axle::OnBalls {
        flags |= flag::ON_BALLS;
    }
    if !body.joints.is_empty() {
        flags |= flag::JOINTED;
    }
    let (mass, inertia) = if dynamic {
        let inertia = free_to_turn(body.inverse_inertia, flags);
        (body.inverse_mass, Sym::of(&inertia))
    } else {
        (0.0, Sym::default())
    };
    let state = State {
        velocity: body.velocity,
        inverse_mass: mass,
        spin: body.spin,
        flags,
        ..State::STILL
    };
    let h = step.h;
    let mut drive = Drive {
        keeps: Vec3::splat(1.0),
        spin_keeps: Vec3::splat(1.0),
        ..Drive::default()
    };
    if dynamic {
        // Differential equation v' = -c v, solved so that no damping is ever too much.
        drive.keeps = Vec3::splat(1.0 / (1.0 + h * body.linear_damping));
        drive.spin_keeps = Vec3::splat(1.0 / (1.0 + h * body.angular_damping));
        let force = at_most(body.force * (h * mass), MOST_GIVEN);
        drive.velocity = force + step.gravity * (h * body.gravity_scale);
        drive.spin = at_most(inertia.times(body.torque) * h, MOST_GIVEN);
        let locked = flags & flag::LOCKED;
        if locked != 0 {
            for v in [&mut drive.velocity, &mut drive.keeps] {
                *v = free(*v, locked);
            }
            for v in [&mut drive.spin, &mut drive.spin_keeps] {
                *v = free(*v, locked >> 3);
            }
        }
    }
    let weight = Weight {
        inverse_inertia: inertia,
        inverse_mass: mass,
        flags,
    };
    (state, weight, drive)
}

/// Pull and slow down for one substep.
#[cfg(test)]
pub fn drive(state: &mut State, drive: &Drive) {
    state.velocity = drive.velocity + state.velocity * drive.keeps;
    state.spin = drive.spin + state.spin * drive.spin_keeps;
}

/// What spinning does to itself when a body is longer one way than another: `I w' = -w × I w`, in the
/// space of the body.
///
/// It is solved with the spin halfway through the substep, `2 I (m - w) + h m × I m = 0`, which
/// leaves energy and momentum as they are, where Box3D's, with the spin at the end, loses some of
/// both. Two steps of Newton's are plenty for the little that a body turns in a substep.
///
/// `gained` is what contacts gave in the last substep. The body turned with that too, but what it does
/// to the rest of the spin was not known when that was worked out, so it is made up for here. Without
/// it a top that circles on its tip sinks: the pull on it is always a little behind.
#[cfg(test)]
pub fn gyroscope(state: &mut State, turn: Quat, inertia: &Mat3, gained: Vec3, h: f32) {
    let turn = state.turn() * turn;
    let w = turn.conjugate().rotate_vec(state.spin);
    let i = Sym::uneven(inertia);
    let alone = match state.flags & (flag::AFRESH | flag::JOINTED) {
        0 => w - turn.conjugate().rotate_vec(gained),
        // It turned before it got that, or a joint took it away again, which is not known here.
        _ => w,
    };
    let missed = (w.cross(i.times(w)) - alone.cross(i.times(alone))) * (0.5 * h);
    let columns = [
        (Vec3::X, Vec3::new(i.xx, i.xy, i.xz)),
        (Vec3::Y, Vec3::new(i.xy, i.yy, i.yz)),
        (Vec3::Z, Vec3::new(i.xz, i.yz, i.zz)),
    ];
    let mut m = w;
    for _ in 0..2 {
        let l = i.times(m);
        let off = i.times(m - w) * 2.0 + m.cross(l) * h + missed;
        // How `off` changes with each component of `m`.
        let [x, y, z] =
            columns.map(|(unit, column)| column * 2.0 + (unit.cross(l) + m.cross(column)) * h);
        m -= solve(&Mat3::from_cols(x, y, z), off);
    }
    // What is still missing must not add up to energy from nowhere.
    let new = m * 2.0 - w;
    let (had, has) = (w.dot(i.times(w)), new.dot(i.times(new)));
    let keeps = if has > 0.0 { (had / has).sqrt() } else { 1.0 };
    state.spin += turn.rotate_vec(new * keeps - w);
    let locked = state.flags & flag::LOCKED;
    if locked != 0 {
        state.spin = free(state.spin, locked >> 3);
    }
}

/// `x` with `m x = b`, or zero.
#[cfg(test)]
fn solve(m: &Mat3, b: Vec3) -> Vec3 {
    let [x, y, z] = m.cols;
    let yz = y.cross(z);
    let det = x.dot(yz);
    let s = if det == 0.0 { 0.0 } else { 1.0 / det };
    Vec3::new(b.dot(yz), x.dot(b.cross(z)), x.dot(y.cross(b))) * s
}

/// Moves and turns for one substep. `axle` is where that of the body was when the step began.
#[cfg(test)]
pub fn advance(state: &mut State, step: &Step, axle: Vec3, in_heap: bool) {
    let locked = state.flags & flag::LOCKED;
    if locked != 0 {
        state.velocity = free(state.velocity, locked);
        state.spin = free(state.spin, locked >> 3);
    }
    limit(state, step, axle);
    state.moved += state.velocity * step.h;
    let q = turned(state.turn(), less_than_a_turn(state.spin * step.h));
    state.turned = [q.x, q.y, q.z, q.w];
    state.flags |= turns(state, step, axle, || in_heap);
}

/// The fastest spin of what is not round.
pub fn most_spin(step: &Step) -> f32 {
    (MOST_TURN * step.per_h).min(MOST_SPIN)
}

/// [`flag::TURNS`] and [`flag::AFRESH`], if they are for how it moves now. `in_heap` tells
/// whether it touches something that others hold.
pub fn turns(state: &State, step: &Step, axle: Vec3, in_heap: impl FnOnce() -> bool) -> u32 {
    if state.flags & flag::DYNAMIC == 0 {
        return 0;
    }
    let (mut swing, mut rolls) = (state.spin, false);
    if state.flags & flag::ROUND != 0 {
        if axle == Vec3::ZERO {
            return 0;
        }
        swing = across(state.spin, state.turn().rotate_vec(axle));
        let most = ROLL_TURN / step.dt;
        rolls = (state.spin - swing).length_sq() > most * most;
    }
    let far = |turn: f32| swing.length_sq() > (turn * step.per_h) * (turn * step.per_h);
    // Joints push a limb as well, and give it energy if they do not know how it lies now.
    let jointed = state.flags & flag::JOINTED != 0;
    if far(FAR_TURN) && (jointed || far(FAR_TURN_IN_HEAP) || !in_heap()) {
        flag::TURNS | flag::AFRESH
    } else if rolls {
        flag::TURNS
    } else {
        0
    }
}

/// Works out how hard a body is to turn now, after a substep in which it turned far, and lets it go on
/// as it moved before contacts pushed it, `velocity` and `spin`: they push from the beginning, with
/// arms and inertia of now.
///
/// What they did belongs to how it lay before. Keeping it and taking away again what was too much, as
/// with everything else, would leave a speed that nobody gave it: thin sticks would jump off the floor
/// many times faster than they came. From nothing, each push of [`super::wide::hold`] can only take
/// energy.
///
/// The spin turns with the body, which was turned by the pushes too. Left where it was, what went
/// along a stick could come to go across it, where the same spin is a hundred times the energy.
pub fn renew(
    state: &mut State,
    weight: &mut Weight,
    [velocity, spin]: [&mut Vec3; 2],
    body: &Body,
    axle: Vec3,
    step: &Step,
) {
    let locked = state.flags & flag::LOCKED;
    let by = turned(Quat::IDENTITY, less_than_a_turn(state.spin * step.h));
    let with = by.rotate_vec(*spin);
    (state.velocity, state.spin) = (free(*velocity, locked), free(with, locked >> 3));
    limit(state, step, axle);
    (*velocity, *spin) = (state.velocity, state.spin);
    let inverse = outside(state.turn() * body.pose.turn, &body.local_inverse_inertia);
    weight.inverse_inertia = Sym::of(&free_to_turn(inverse, state.flags));
}

/// Slows down what is too fast. What is round may spin freely about its axle, which was `axle` when
/// the step began, but not turn that over faster than others turn.
pub fn limit(state: &mut State, step: &Step, axle: Vec3) {
    state.velocity = at_most(state.velocity, step.most_speed);
    let most = most_spin(step);
    state.spin = if state.flags & flag::ROUND == 0 {
        at_most(state.spin, most)
    } else if axle == Vec3::ZERO {
        at_most(state.spin, MOST_SPIN)
    } else {
        let axle = state.turn().rotate_vec(axle);
        let swing = across(state.spin, axle);
        at_most(state.spin - swing, MOST_SPIN) + at_most(swing, most)
    };
}

/// The same turn without the times that it goes all the way round, for more than half of one.
pub fn less_than_a_turn(by: Vec3) -> Vec3 {
    let angle = by.length();
    if angle <= PI {
        return by;
    }
    by * ((angle - TAU * (angle / TAU).round()) / angle)
}

/// `v`, or as much of it as `most` is long.
///
/// Joints that want opposite things of a body that can hardly move push it harder and harder against each other,
/// within a single step to beyond all numbers. Such a push says nothing any more, not even which way, so the
/// body stops. It would else take all that it touches along into places that are not a number.
pub fn at_most(v: Vec3, most: f32) -> Vec3 {
    let sq = v.length_sq();
    if sq <= most * most {
        v
    } else if sq.is_finite() {
        v * (most / sq.sqrt())
    } else {
        // Its square is too large, or it is itself.
        let largest = v.x.abs().max(v.y.abs()).max(v.z.abs());
        let whole = v.is_finite() && largest > 0.0;
        let way = if whole {
            v * (1.0 / largest)
        } else {
            Vec3::ZERO
        };
        way * (most / way.length().max(1.0))
    }
}

/// How often something went all the way round besides `turn`, about the same axis, if it spun by about
/// `guess` in all.
fn whole_turns(turn: Quat, guess: Vec3) -> i8 {
    // Up to here only the short way can be meant.
    const PLAIN: f32 = 2.0;
    if guess.length_sq() < PLAIN * PLAIN {
        return 0;
    }
    let (axis, angle) = short_way(turn, guess);
    ((guess.dot(axis) - angle) / TAU).round() as i8
}

/// The axis and the angle, at most half a turn, of a rotation. One by next to nothing goes about
/// `spin`.
pub fn short_way(turn: Quat, spin: Vec3) -> (Vec3, f32) {
    let v = Vec3::new(turn.x, turn.y, turn.z);
    let v = if turn.w < 0.0 { -v } else { v };
    let sin = v.length();
    if sin < 1e-3 {
        return (spin.try_normalize(1e-6).unwrap_or(Vec3::Y), 0.0);
    }
    (v * (1.0 / sin), 2.0 * atan2(sin, turn.w.abs()))
}

/// What a step did to the axle of something round, without how it spun about it.
pub fn swing(axle: Vec3, turn: Quat) -> Quat {
    if axle == Vec3::ZERO {
        Quat::IDENTITY
    } else {
        quat_between(axle, turn.rotate_vec(axle))
    }
}

/// Puts the body where the substeps have brought it.
pub fn end(body: &mut Body, state: &State, step: &Step) {
    let mean = (body.spin + state.spin) * (0.5 * step.dt);
    body.whole_turns = match body.axle.way() {
        None => whole_turns(state.turn(), mean),
        Some(way) => {
            let way = body.pose.turn.rotate_vec(way);
            whole_turns(swing(way, state.turn()), across(mean, way))
        }
    };
    body.velocity = state.velocity;
    body.spin = state.spin;
    body.last_centre = body.centre;
    body.last_turn = body.pose.turn;
    body.centre += state.moved;
    let turn = unit(state.turn() * body.pose.turn);
    body.pose.turn = turn;
    body.pose.at = body.centre - turn.rotate_vec(body.local_centre);
    if body.kind == Kind::Dynamic {
        body.inverse_inertia =
            free_to_turn(outside(turn, &body.local_inverse_inertia), state.flags);
        // The last pushes came after the last look at how fast it is.
        body.velocity = at_most(body.velocity, step.most_speed);
        body.spin = at_most(body.spin, MOST_SPIN);
    }
    body.force = Vec3::ZERO;
    body.torque = Vec3::ZERO;
}
