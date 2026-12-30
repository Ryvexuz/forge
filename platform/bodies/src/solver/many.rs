//! What bodies do by themselves in a substep, for many of them at once. What is worked out is what
//! [`super::moves`] says for one body, which stays as the measure.

use super::moves::{free, most_spin};
use super::sym::Sym;
use super::wide::{LANES, Sym8};
use super::{Before, Drive};
use crate::body::{Body, State, flag};
use crate::math::Vec3;
use crate::simd::{Wide, Wide3, on_widest};
use crate::step::Step;
use crate::tuning::MOST_SPEED;

/// How a body lay and how hard it is to turn when the step began, for those that tumble.
#[derive(Debug, Clone, Copy, Default)]
#[repr(C, align(64))]
pub struct Tumble {
    /// `x`, `y`, `z`, `w`.
    turn: [f32; 4],
    inertia: Sym,
    spare: [f32; 6],
}

impl Tumble {
    pub fn of(body: &Body) -> Self {
        Self {
            turn: body.pose.turn.to_xyzw(),
            inertia: Sym::of(&body.local_inertia),
            spare: [0.0; 6],
        }
    }
}

type Row = [f32; LANES];

const _: () = assert!(size_of::<State>() == 2 * size_of::<Row>());
const _: () = assert!(size_of::<Drive>() == 2 * size_of::<Row>());
const _: () = assert!(size_of::<Before>() == size_of::<Row>());
const _: () = assert!(size_of::<Tumble>() == 2 * size_of::<Row>());

/// Halves of things made of sixteen numbers, or of eight.
#[inline(always)]
fn halves<T>(thing: *const T) -> [*const Row; 2] {
    let row: *const Row = thing.cast();
    [row, row.wrapping_add(1)]
}

/// Eight neighbours, of which the last ones may be missing: `none` stands for them.
#[inline(always)]
fn eight<T>(all: &[T], none: &T) -> [*const T; LANES] {
    std::array::from_fn(|i| std::ptr::from_ref(all.get(i).unwrap_or(none)))
}

on_widest! {
    /// Pulls bodies, slows them down and lets them tumble, and notes how they move then. With `on`
    /// it gives them back what contacts changed since that was noted last. The slices have the same
    /// length.
    pub fn drive(
        states: &mut [State],
        drives: &[Drive],
        tumbles: &[Tumble],
        before: &mut [Before],
        step: &Step,
        on: bool,
    ) = drive_wide;
}

#[inline(always)]
fn drive_wide<W: Wide>(
    states: &mut [State],
    drives: &[Drive],
    tumbles: &[Tumble],
    before: &mut [Before],
    step: &Step,
    on: bool,
) {
    let yes = f32::from_bits(u32::MAX);
    // A state begins with the velocity, the mass, the spin and the flags.
    let moves = W::from_array([yes, yes, yes, 0.0, yes, yes, yes, 0.0]);
    let stays = W::from_array([0.0, 0.0, 0.0, yes, 0.0, 0.0, 0.0, yes]);
    let on = W::all(if on { yes } else { 0.0 });
    let states = states.chunks_mut(LANES).zip(before.chunks_mut(LANES));
    let rest = drives.chunks(LANES).zip(tumbles.chunks(LANES));
    for ((states, before), (drives, tumbles)) in states.zip(rest) {
        let mut gained = [W::zero(); LANES];
        let mut tumbling = 0u8;
        for (i, ((state, drive), before)) in states.iter_mut().zip(drives).zip(&*before).enumerate()
        {
            tumbling |= u8::from(state.flags & flag::GYROSCOPIC != 0) << i;
            let row: *mut Row = std::ptr::from_mut(state).cast();
            let [gain, keep] = halves(drive);
            // SAFETY: all of them are as many numbers of four bytes as asserted above, and borrowed.
            unsafe {
                let now = W::from_array(*row);
                let way = now.and(moves);
                gained[i] = way.sub(W::from_array(*halves(before)[0])).and(on);
                let new = W::from_array(*gain).add(way.mul(W::from_array(*keep)));
                *row = new.and(moves).or(now.and(stays)).to_array();
            }
        }
        if tumbling != 0 {
            tumble::<W>(states, tumbles, tumbling, step.h);
        }
        for ((state, before), gained) in states.iter_mut().zip(before).zip(gained) {
            let row: *mut Row = std::ptr::from_mut(state).cast();
            let note: *mut Row = std::ptr::from_mut(before).cast();
            // SAFETY: as above.
            unsafe {
                let now = W::from_array(*row);
                let way = now.and(moves);
                *note = way.to_array();
                *row = way.add(gained).or(now.and(stays)).to_array();
            }
        }
    }
}

/// See [`super::moves::gyroscope`]. `which` has a bit for each that tumbles.
#[inline(always)]
fn tumble<W: Wide>(states: &mut [State], tumbles: &[Tumble], which: u8, h: f32) {
    let first = eight(states, &State::STILL);
    // SAFETY: a state is sixteen numbers of four bytes, and they are borrowed.
    let ([vx, vy, vz, mass, sx, sy, sz, flags], [_, _, _, _, tx, ty, tz, tw]) = unsafe {
        (
            W::read_columns(first.map(|s| halves(s)[0])),
            W::read_columns(first.map(|s| halves(s)[1])),
        )
    };
    let none = Tumble::default();
    let known = eight(tumbles, &none);
    // SAFETY: as above.
    let ([qx, qy, qz, qw, xx, xy, xz, yy], [yz, zz, ..]) = unsafe {
        (
            W::read_columns(known.map(|t| halves(t)[0])),
            W::read_columns(known.map(|t| halves(t)[1])),
        )
    };
    let i = Sym8 {
        xx,
        xy,
        xz,
        yy,
        yz,
        zz,
    };
    let turn = times((Wide3::new(tx, ty, tz), tw), (Wide3::new(qx, qy, qz), qw));
    let w = turn_by((turn.0 * W::all(-1.0), turn.1), Wide3::new(sx, sy, sz));
    let (h, two) = (W::all(h), W::all(2.0));
    // One step of Newton's is as exact as the numbers are for what turns less than this in a substep.
    let fast = W::all(1e-5).less(w.dot(w).mul(h.mul(h)));
    let mut m = w;
    for again in [false, true] {
        if again && fast.bits() == 0 {
            break;
        }
        let l = i.times(m);
        let off = i.times(m - w) * two + m.cross(l) * h;
        // How `off` changes with each component of `m`: unit × l + m × column.
        let zero = W::zero();
        let x = Wide3::new(i.xx, i.xy, i.xz);
        let y = Wide3::new(i.xy, i.yy, i.yz);
        let z = Wide3::new(i.xz, i.yz, i.zz);
        let units = [
            Wide3::new(zero, l.z.neg(), l.y),
            Wide3::new(l.z, zero, l.x.neg()),
            Wide3::new(l.y.neg(), l.x, zero),
        ];
        let mut columns = [x, y, z];
        for (c, unit) in columns.iter_mut().zip(units) {
            *c = *c * two + (unit + m.cross(*c)) * h;
        }
        let [a, b, c] = columns;
        let bc = b.cross(c);
        let det = a.dot(bc);
        let s = zero.less(det.abs()).pick(W::all(1.0).div(det), zero);
        let change = Wide3::new(off.dot(bc), a.dot(off.cross(c)), a.dot(b.cross(off)));
        // Each body goes by itself, whoever is in the same eight.
        let better = m - change * s;
        m = if again {
            Wide3::pick(fast, better, m)
        } else {
            better
        };
    }
    let spin = turn_by(turn, m * two - w);
    let columns = [vx, vy, vz, mass, spin.x, spin.y, spin.z, flags];
    let mut nobody = State::STILL;
    let nobody = std::ptr::from_mut(&mut nobody);
    let start = states.as_mut_ptr();
    let count = states.len();
    let rows = std::array::from_fn(|i| {
        if i < count {
            start.wrapping_add(i).cast()
        } else {
            nobody.cast()
        }
    });
    // SAFETY: the rows are those of `states`, borrowed for this alone, each once; `which` has no bit
    // for the others.
    unsafe { W::write_rows(columns, rows, which) };
    for (i, state) in states.iter_mut().enumerate() {
        if which >> i & 1 != 0 && state.flags & flag::LOCKED != 0 {
            state.spin = free(state.spin, (state.flags & flag::LOCKED) >> 3);
        }
    }
}

type Turn8<W> = (Wide3<W>, W);

/// First `b`, then `a`.
#[inline(always)]
fn times<W: Wide>(a: Turn8<W>, b: Turn8<W>) -> Turn8<W> {
    (
        b.0 * a.1 + a.0 * b.1 + a.0.cross(b.0),
        a.1.mul(b.1).sub(a.0.dot(b.0)),
    )
}

#[inline(always)]
fn turn_by<W: Wide>(turn: Turn8<W>, v: Wide3<W>) -> Wide3<W> {
    let t = turn.0.cross(v);
    let t = t + t;
    v + t * turn.1 + turn.0.cross(t)
}

on_widest! {
    /// Moves and turns bodies for one substep. What a limit or a locked axis takes from how they
    /// move is noted in `before`, as it was not taken by contacts.
    pub fn advance(states: &mut [State], before: &mut [Before], step: &Step) = advance_wide;
}

#[inline(always)]
fn advance_wide<W: Wide>(states: &mut [State], before: &mut [Before], step: &Step) {
    let (h, half) = (W::all(step.h), W::all(0.5));
    let most = [MOST_SPEED, most_spin(step)].map(W::all);
    for (states, before) in states.chunks_mut(LANES).zip(before.chunks_mut(LANES)) {
        for (state, before) in states.iter_mut().zip(&mut *before) {
            let locked = state.flags & flag::LOCKED;
            if locked != 0 {
                let (velocity, spin) = (state.velocity, state.spin);
                state.velocity = free(velocity, locked);
                state.spin = free(spin, locked >> 3);
                before.velocity += state.velocity - velocity;
                before.spin += state.spin - spin;
            }
        }
        let all = eight(states, &State::STILL);
        // SAFETY: a state is sixteen numbers of four bytes, and they are borrowed.
        let ([vx, vy, vz, mass, sx, sy, sz, flags], [mx, my, mz, spare, tx, ty, tz, tw]) = unsafe {
            (
                W::read_columns(all.map(|s| halves(s)[0])),
                W::read_columns(all.map(|s| halves(s)[1])),
            )
        };
        let (mut velocity, mut spin) = (Wide3::new(vx, vy, vz), Wide3::new(sx, sy, sz));
        let mut nobody = State::STILL;
        let nobody = std::ptr::from_mut(&mut nobody);
        let (start, count) = (states.as_mut_ptr(), states.len());
        let rows: [*mut Row; LANES] = std::array::from_fn(|i| {
            if i < count {
                start.wrapping_add(i).cast()
            } else {
                nobody.cast()
            }
        });
        let there = (u32::MAX >> (32 - count as u32)) as u8;

        let sq = [velocity.dot(velocity), spin.dot(spin)];
        let over = [0, 1].map(|i| most[i].mul(most[i]).less(sq[i]));
        if over[0].or(over[1]).bits() != 0 {
            let fits = |i: usize| over[i].pick(most[i].div(sq[i].sqrt()), W::all(1.0));
            let slower = (velocity * fits(0), spin * fits(1));
            // Nothing is added for those that are not too fast, not even a rounding, so that it does
            // not matter who is next to whom.
            let lost = (slower.0 - velocity, slower.1 - spin);
            (velocity, spin) = slower;
            let columns = [
                velocity.x, velocity.y, velocity.z, mass, spin.x, spin.y, spin.z, flags,
            ];
            // SAFETY: the rows are those of `states`, borrowed for this alone, each once; `there` has
            // no bit for the others.
            unsafe { W::write_rows(columns, rows, there) };
            let lost = [lost.0.x, lost.0.y, lost.0.z, lost.1.x, lost.1.y, lost.1.z];
            let lost = lost.map(W::to_array);
            for (i, before) in before.iter_mut().enumerate() {
                let [x, y, z, sx, sy, sz] = lost.map(|v| v[i]);
                before.velocity += Vec3::new(x, y, z);
                before.spin += Vec3::new(sx, sy, sz);
            }
        }

        let moved = Wide3::new(mx, my, mz) + velocity * h;
        // See `math::turned`.
        let by = (spin * h) * half;
        let turn = (Wide3::new(tx, ty, tz), tw);
        let change = times((by, W::zero()), turn);
        let (v, w) = (turn.0 + change.0, turn.1.add(change.1));
        let s = W::all(1.0).div(w.mul(w).add(v.dot(v)).sqrt());
        let (v, w) = (v * s, w.mul(s));
        let columns = [moved.x, moved.y, moved.z, spare, v.x, v.y, v.z, w];
        // SAFETY: as above; this is the second half of each.
        unsafe { W::write_rows(columns, rows.map(|row| row.wrapping_add(1)), there) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::joint::world_body;
    use crate::math::{Mat3, Quat, unit};
    use crate::simd::{With, run_with};
    use crate::solver::moves;

    /// Many at once end up where one after the other does, however many there are.
    #[test]
    fn many_do_what_one_does() {
        let step = Step::new(1.0 / 60.0, 4, Vec3::new(0.0, -10.0, 0.0));
        for count in [1usize, 7, 8, 21] {
            let bodies: Vec<Body> = (0..count)
                .map(|i| {
                    let x = i as f32;
                    let mut body = world_body();
                    body.kind = crate::body::Kind::Dynamic;
                    body.gravity_scale = 1.0;
                    body.velocity = Vec3::new(x, 1.0 - x, 2.0) * if i == 3 { 1e4 } else { 1.0 };
                    body.spin = Vec3::new(3.0 - x, x, 1.0) * if i == 5 { 100.0 } else { 1.0 };
                    body.pose.turn = unit(Quat::new(1.0, 0.1 * x, 0.5, -0.05 * x));
                    body.inverse_mass = 0.5;
                    body.local_inertia = Mat3::from_diagonal(Vec3::new(1.0, 2.0, 2.5));
                    body.linear_damping = 0.1 * x;
                    body.flags = if i % 4 == 2 { 0b10_0001 } else { 0 }
                        | if i % 3 == 0 { flag::GYROSCOPIC } else { 0 };
                    body
                })
                .collect();
            let begun: Vec<_> = bodies.iter().map(|b| moves::begin(b, &step)).collect();
            let start: Vec<State> = begun.iter().map(|b| b.0).collect();
            let drives: Vec<Drive> = begun.iter().map(|b| b.2).collect();
            let tumbles: Vec<Tumble> = bodies.iter().map(Tumble::of).collect();
            let push = Vec3::new(0.25, 0.5, -0.125);

            let mut one = start.clone();
            for substep in 0..4 {
                for ((state, drive), body) in one.iter_mut().zip(&drives).zip(&bodies) {
                    moves::drive(state, drive);
                    if state.flags & flag::GYROSCOPIC != 0 {
                        moves::gyroscope(state, body.pose.turn, &body.local_inertia, step.h);
                    }
                    // As if contacts pushed once more each time.
                    let locked = state.flags & flag::LOCKED;
                    let push = push * (substep + 1) as f32;
                    state.velocity += free(push, locked);
                    state.spin += free(push, locked >> 3);
                    moves::advance(state, &step, most_spin(&step));
                }
            }

            let run = |with: With| {
                run_with(with, || {
                    let mut many = start.clone();
                    let mut before = vec![Before::default(); count];
                    for substep in 0..4 {
                        let on = substep > 0;
                        drive(&mut many, &drives, &tumbles, &mut before, &step, on);
                        for state in &mut many {
                            let locked = state.flags & flag::LOCKED;
                            state.velocity += free(push, locked);
                            state.spin += free(push, locked >> 3);
                        }
                        advance(&mut many, &mut before, &step);
                    }
                    many
                })
            };
            let many = run(With::Widest);
            // Who is next to whom does not matter.
            let mut alone = start.clone();
            let mut before = vec![Before::default(); count];
            for substep in 0..4 {
                for i in 0..count {
                    let (one, note) = (i..i + 1, &mut before[i..=i]);
                    let state = &mut alone[one.clone()];
                    drive(
                        state,
                        &drives[one.clone()],
                        &tumbles[one],
                        note,
                        &step,
                        substep > 0,
                    );
                    let locked = state[0].flags & flag::LOCKED;
                    state[0].velocity += free(push, locked);
                    state[0].spin += free(push, locked >> 3);
                    advance(state, note, &step);
                }
            }
            assert_eq!(many, alone);
            assert_eq!(many, run(With::Less));
            assert_eq!(many, run(With::None));
            for (i, (a, b)) in one.iter().zip(&many).enumerate() {
                let near = |a: Vec3, b: Vec3| a.distance(b) <= 2e-5 * (1.0 + a.length());
                assert_eq!((a.inverse_mass, a.flags), (b.inverse_mass, b.flags));
                assert!(near(a.velocity, b.velocity), "{i} of {count}: {a:?} {b:?}");
                assert!(near(a.spin, b.spin), "{i} of {count}: {a:?} {b:?}");
                assert!(near(a.moved, b.moved), "{i} of {count}: {a:?} {b:?}");
                assert!(a.turn().dot(b.turn()) > 0.99999, "{i}: {a:?} {b:?}");
            }
        }
    }
}
