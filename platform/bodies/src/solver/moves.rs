//! What happens to bodies by themselves in a step: they are pulled down, slow down, spin and move.
//! Follows Box3D's `solver.c` (MIT, © Erin Catto).

use super::Weight;
use super::sym::Sym;
use crate::body::{Body, Kind, State, flag};
use crate::math::{Mat3, Vec3, outside, unit};
#[cfg(test)]
use crate::math::{Quat, turned};
use crate::step::Step;
#[cfg(test)]
use crate::tuning::MOST_SPEED;
use crate::tuning::MOST_TURN;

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

/// The body as the substeps need it.
pub fn begin(body: &Body, step: &Step) -> (State, Weight, Drive) {
    let dynamic = body.kind == Kind::Dynamic;
    let flags = body.flags & !flag::DYNAMIC | if dynamic { flag::DYNAMIC } else { 0 };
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
        drive.velocity = body.force * (h * mass) + step.gravity * (h * body.gravity_scale);
        drive.spin = inertia.times(body.torque) * h;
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
#[cfg(test)]
pub fn gyroscope(state: &mut State, turn: Quat, inertia: &Mat3, h: f32) {
    let turn = state.turn() * turn;
    let w = turn.conjugate().rotate_vec(state.spin);
    let i = Sym::of(inertia);
    let columns = [
        (Vec3::X, Vec3::new(i.xx, i.xy, i.xz)),
        (Vec3::Y, Vec3::new(i.xy, i.yy, i.yz)),
        (Vec3::Z, Vec3::new(i.xz, i.yz, i.zz)),
    ];
    let mut m = w;
    for _ in 0..2 {
        let l = i.times(m);
        let off = i.times(m - w) * 2.0 + m.cross(l) * h;
        // How `off` changes with each component of `m`.
        let [x, y, z] =
            columns.map(|(unit, column)| column * 2.0 + (unit.cross(l) + m.cross(column)) * h);
        m -= solve(&Mat3::from_cols(x, y, z), off);
    }
    state.spin = turn.rotate_vec(m * 2.0 - w);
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

/// Moves and turns for one substep.
#[cfg(test)]
pub fn advance(state: &mut State, step: &Step, most_spin: f32) {
    let locked = state.flags & flag::LOCKED;
    if locked != 0 {
        state.velocity = free(state.velocity, locked);
        state.spin = free(state.spin, locked >> 3);
    }
    state.velocity = at_most(state.velocity, MOST_SPEED);
    state.spin = at_most(state.spin, most_spin);
    state.moved += state.velocity * step.h;
    let q = turned(state.turn(), state.spin * step.h);
    state.turned = [q.x, q.y, q.z, q.w];
}

/// The fastest spin, which keeps the turn in a step below [`MOST_TURN`].
pub fn most_spin(step: &Step) -> f32 {
    MOST_TURN * step.per_h / step.substeps as f32
}

#[cfg(test)]
fn at_most(v: Vec3, most: f32) -> Vec3 {
    let sq = v.length_sq();
    if sq > most * most {
        v * (most / sq.sqrt())
    } else {
        v
    }
}

/// Puts the body where the substeps have brought it.
pub fn end(body: &mut Body, state: &State) {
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
    }
    body.force = Vec3::ZERO;
    body.torque = Vec3::ZERO;
}
