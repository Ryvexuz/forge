//! Eight-at-once Ball, Hinge, and SwingTwist joints in the solver.
//!
//! Joints of the same kind within a colour are grouped into full eights whenever the constraint
//! graph changes (not on every step). Leftover joints (< 8), joints with drives/muscles/locks not
//! covered by the wide form, other joint kinds, and the overflow colour stay one at a time.

use std::ops::Range;

use super::{Before, HIT, Weight};
use crate::NONE;
use crate::body::{Body, State, flag};
use crate::graph::{Graph, OVERFLOW};
use crate::joint::wide::{BallWide8, HingeWide8, QuatW, SwingTwistWide8};
use crate::joint::{Joint, world_body};
use crate::math::{Mat3, Quat, Vec3};
use crate::shared::Shared;
use crate::simd::{Wide, Wide3, on_widest};
use crate::step::Step;

const _: () = assert!(size_of::<State>() == 64);

/// Resolved state slots and dynamic-write bitmask for one 8-wide joint pack.
#[derive(Debug, Clone, Copy, Default)]
struct Meta {
    places: [[u32; 8]; 2],
    /// Bit `i` is set iff body `side` of lane `i` is dynamic (so safe to scatter back to).
    pushed: [u8; 2],
}

/// Wide packs and scalar leftovers of one colour.
#[derive(Debug, Default)]
struct Colour {
    ball_ids: Vec<[u32; 8]>,
    hinge_ids: Vec<[u32; 8]>,
    swing_twist_ids: Vec<[u32; 8]>,
    scalar: Vec<u32>,
    balls: Vec<BallWide8>,
    ball_meta: Vec<Meta>,
    hinges: Vec<HingeWide8>,
    hinge_meta: Vec<Meta>,
    swing_twists: Vec<SwingTwistWide8>,
    swing_twist_meta: Vec<Meta>,
}

impl Colour {
    fn clear(&mut self) {
        self.ball_ids.clear();
        self.hinge_ids.clear();
        self.swing_twist_ids.clear();
        self.scalar.clear();
    }

    fn resize_blocks(&mut self) {
        self.balls
            .resize_with(self.ball_ids.len(), BallWide8::default);
        self.ball_meta.resize(self.ball_ids.len(), Meta::default());
        self.hinges
            .resize_with(self.hinge_ids.len(), HingeWide8::default);
        self.hinge_meta
            .resize(self.hinge_ids.len(), Meta::default());
        self.swing_twists
            .resize_with(self.swing_twist_ids.len(), SwingTwistWide8::default);
        self.swing_twist_meta
            .resize(self.swing_twist_ids.len(), Meta::default());
    }

    fn wide_len(&self) -> usize {
        self.ball_ids.len() + self.hinge_ids.len() + self.swing_twist_ids.len()
    }

    fn work(&mut self) -> Work<'_> {
        Work {
            scalar: &self.scalar,
            ball_ids: &self.ball_ids,
            hinge_ids: &self.hinge_ids,
            swing_twist_ids: &self.swing_twist_ids,
            balls: Shared::new(&mut self.balls),
            ball_meta: Shared::new(&mut self.ball_meta),
            hinges: Shared::new(&mut self.hinges),
            hinge_meta: Shared::new(&mut self.hinge_meta),
            swing_twists: Shared::new(&mut self.swing_twists),
            swing_twist_meta: Shared::new(&mut self.swing_twist_meta),
        }
    }
}

/// Cached joint groupings across all non-overflow colours, kept in `solver::Scratch`.
#[derive(Debug, Default)]
pub(super) struct Store {
    version: u64,
    colours: Vec<Colour>,
    tmp_ball: Vec<u32>,
    tmp_hinge: Vec<u32>,
    tmp_swing_twist: Vec<u32>,
}

/// Shared view of one colour's wide and scalar joints during a step.
#[derive(Clone, Copy, Default)]
pub(super) struct Work<'a> {
    pub(super) scalar: &'a [u32],
    ball_ids: &'a [[u32; 8]],
    hinge_ids: &'a [[u32; 8]],
    swing_twist_ids: &'a [[u32; 8]],
    balls: Shared<'a, BallWide8>,
    ball_meta: Shared<'a, Meta>,
    hinges: Shared<'a, HingeWide8>,
    hinge_meta: Shared<'a, Meta>,
    swing_twists: Shared<'a, SwingTwistWide8>,
    swing_twist_meta: Shared<'a, Meta>,
}

impl Store {
    /// Re-groups joints into eights per colour only when the graph's joint version changed.
    pub(super) fn sync(&mut self, graph: &Graph, joints: &[Joint], bodies: &[Body]) {
        let version = graph.joints_version();
        if self.version == version && self.colours.len() == OVERFLOW {
            return;
        }
        self.version = version;
        self.colours.resize_with(OVERFLOW, Colour::default);
        let world = world_body();
        for (c_idx, colour) in graph.colours()[..OVERFLOW].iter().enumerate() {
            let dst = &mut self.colours[c_idx];
            dst.clear();
            self.tmp_ball.clear();
            self.tmp_hinge.clear();
            self.tmp_swing_twist.clear();
            for &j_idx in &colour.joints {
                let joint = &joints[j_idx as usize];
                let a = if joint.bodies[0] == NONE {
                    &world
                } else {
                    &bodies[joint.bodies[0] as usize]
                };
                let b = if joint.bodies[1] == NONE {
                    &world
                } else {
                    &bodies[joint.bodies[1] as usize]
                };
                if BallWide8::eligible(joint, a, b) {
                    self.tmp_ball.push(j_idx);
                } else if HingeWide8::eligible(joint, a, b) {
                    self.tmp_hinge.push(j_idx);
                } else if SwingTwistWide8::eligible(joint, a, b) {
                    self.tmp_swing_twist.push(j_idx);
                } else {
                    dst.scalar.push(j_idx);
                }
            }
            pack_eights(&self.tmp_ball, &mut dst.ball_ids, &mut dst.scalar);
            pack_eights(&self.tmp_hinge, &mut dst.hinge_ids, &mut dst.scalar);
            pack_eights(
                &self.tmp_swing_twist,
                &mut dst.swing_twist_ids,
                &mut dst.scalar,
            );
            dst.resize_blocks();
        }
    }

    pub(super) fn scalar_len(&self, colour: usize) -> usize {
        self.colours[colour].scalar.len()
    }

    pub(super) fn wide_len(&self, colour: usize) -> usize {
        self.colours[colour].wide_len()
    }

    pub(super) fn works(&mut self) -> [Work<'_>; OVERFLOW] {
        let mut iter = self.colours.iter_mut();
        std::array::from_fn(|_| iter.next().map_or(Work::default(), Colour::work))
    }
}

fn pack_eights(list: &[u32], packs: &mut Vec<[u32; 8]>, leftovers: &mut Vec<u32>) {
    let (chunks, rem) = list.as_chunks::<8>();
    packs.extend_from_slice(chunks);
    leftovers.extend_from_slice(rem);
}

#[inline(always)]
fn split_range(work: &Work<'_>, range: Range<usize>) -> (Range<usize>, Range<usize>, Range<usize>) {
    let n0 = work.ball_ids.len();
    let n1 = n0 + work.hinge_ids.len();
    let n2 = n1 + work.swing_twist_ids.len();
    let b = range.start.min(n0)..range.end.min(n0);
    let h = range.start.clamp(n0, n1) - n0..range.end.clamp(n0, n1) - n0;
    let s = range.start.clamp(n1, n2) - n1..range.end.clamp(n1, n2) - n1;
    (b, h, s)
}

#[inline(always)]
fn resolve_meta(ids: &[u32; 8], joints: &[Joint], places: &[u32], states: &[State]) -> Meta {
    let still = (states.len() - 1) as u32;
    let mut meta = Meta {
        places: [[still; 8]; 2],
        pushed: [0; 2],
    };
    for (lane, &idx) in ids.iter().enumerate() {
        let j = &joints[idx as usize];
        for side in 0..2 {
            let body = j.bodies[side];
            let place = if body == NONE {
                still
            } else {
                let p = places[body as usize];
                if p == NONE { still } else { p }
            };
            meta.places[side][lane] = place;
            if place < still && (states[place as usize].flags & flag::DYNAMIC != 0) {
                meta.pushed[side] |= 1 << lane;
            }
        }
    }
    meta
}

/// Prepares the wide joint packs in `range` from the step's bodies and joints.
///
/// # Safety
/// Nobody else writes to the packs in `range`, and nobody writes to `bodies`, `joints`, `places`,
/// or `states`.
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn prepare(
    work: Work<'_>,
    range: Range<usize>,
    joints: &[Joint],
    bodies: &[Body],
    world: &Body,
    places: &[u32],
    states: &[State],
    step: &Step,
) {
    let (balls, hinges, swings) = split_range(&work, range);
    for i in balls {
        let ids = &work.ball_ids[i];
        // SAFETY: caller guarantees exclusive access to pack `i`.
        unsafe {
            work.balls
                .get_mut(i)
                .prepare_from_ids(ids, joints, bodies, world, step);
            *work.ball_meta.get_mut(i) = resolve_meta(ids, joints, places, states);
        }
    }
    for i in hinges {
        let ids = &work.hinge_ids[i];
        // SAFETY: caller guarantees exclusive access to pack `i`.
        unsafe {
            work.hinges
                .get_mut(i)
                .prepare_from_ids(ids, joints, bodies, world, step);
            *work.hinge_meta.get_mut(i) = resolve_meta(ids, joints, places, states);
        }
    }
    for i in swings {
        let ids = &work.swing_twist_ids[i];
        // SAFETY: caller guarantees exclusive access to pack `i`.
        unsafe {
            work.swing_twists
                .get_mut(i)
                .prepare_from_ids(ids, joints, bodies, world, step);
            *work.swing_twist_meta.get_mut(i) = resolve_meta(ids, joints, places, states);
        }
    }
}

/// Writes accumulated impulses and axes from the wide joint packs in `range` back to `joints`.
///
/// # Safety
/// Nobody else accesses the joints referenced by packs in `range`.
pub(super) unsafe fn store(work: Work<'_>, range: Range<usize>, joints: Shared<'_, Joint>) {
    let (balls, hinges, swings) = split_range(&work, range);
    for i in balls {
        let ids = &work.ball_ids[i];
        // SAFETY: each joint appears in at most one pack in one colour.
        let b = unsafe { work.balls.get(i) };
        for (lane, &idx) in ids.iter().enumerate() {
            // SAFETY: as above.
            let joint = unsafe { joints.get_mut(idx as usize) };
            b.store_lane(lane, joint);
        }
    }
    for i in hinges {
        let ids = &work.hinge_ids[i];
        // SAFETY: each joint appears in at most one pack in one colour.
        let h = unsafe { work.hinges.get(i) };
        for (lane, &idx) in ids.iter().enumerate() {
            // SAFETY: as above.
            let joint = unsafe { joints.get_mut(idx as usize) };
            h.store_lane(lane, joint);
        }
    }
    for i in swings {
        let ids = &work.swing_twist_ids[i];
        // SAFETY: each joint appears in at most one pack in one colour.
        let s = unsafe { work.swing_twists.get(i) };
        for (lane, &idx) in ids.iter().enumerate() {
            // SAFETY: as above.
            let joint = unsafe { joints.get_mut(idx as usize) };
            s.store_lane(lane, joint);
        }
    }
}

#[inline(always)]
unsafe fn gather_vw<W: Wide>(states: Shared<'_, State>, places: &[u32; 8]) -> (Wide3<W>, Wide3<W>) {
    // SAFETY: `places` are valid indices into `states`; nobody writes to them in another thread.
    let cols = unsafe {
        W::turn([
            W::from_array(*(states.get(places[0] as usize) as *const State as *const [f32; 8])),
            W::from_array(*(states.get(places[1] as usize) as *const State as *const [f32; 8])),
            W::from_array(*(states.get(places[2] as usize) as *const State as *const [f32; 8])),
            W::from_array(*(states.get(places[3] as usize) as *const State as *const [f32; 8])),
            W::from_array(*(states.get(places[4] as usize) as *const State as *const [f32; 8])),
            W::from_array(*(states.get(places[5] as usize) as *const State as *const [f32; 8])),
            W::from_array(*(states.get(places[6] as usize) as *const State as *const [f32; 8])),
            W::from_array(*(states.get(places[7] as usize) as *const State as *const [f32; 8])),
        ])
    };
    (
        Wide3::new(cols[0], cols[1], cols[2]),
        Wide3::new(cols[4], cols[5], cols[6]),
    )
}

#[inline(always)]
unsafe fn gather_pose<W: Wide>(
    states: Shared<'_, State>,
    places: &[u32; 8],
) -> (Wide3<W>, QuatW<W>) {
    // SAFETY: `places` are valid indices into `states`; second 32-byte half is `moved` + `turned`.
    let cols = unsafe {
        W::turn([
            W::from_array(
                *(states.get(places[0] as usize) as *const State as *const [f32; 8]).add(1),
            ),
            W::from_array(
                *(states.get(places[1] as usize) as *const State as *const [f32; 8]).add(1),
            ),
            W::from_array(
                *(states.get(places[2] as usize) as *const State as *const [f32; 8]).add(1),
            ),
            W::from_array(
                *(states.get(places[3] as usize) as *const State as *const [f32; 8]).add(1),
            ),
            W::from_array(
                *(states.get(places[4] as usize) as *const State as *const [f32; 8]).add(1),
            ),
            W::from_array(
                *(states.get(places[5] as usize) as *const State as *const [f32; 8]).add(1),
            ),
            W::from_array(
                *(states.get(places[6] as usize) as *const State as *const [f32; 8]).add(1),
            ),
            W::from_array(
                *(states.get(places[7] as usize) as *const State as *const [f32; 8]).add(1),
            ),
        ])
    };
    (
        Wide3::new(cols[0], cols[1], cols[2]),
        QuatW {
            x: cols[4],
            y: cols[5],
            z: cols[6],
            w: cols[7],
        },
    )
}

#[inline(always)]
unsafe fn scatter_vw_before<W: Wide>(
    states: Shared<'_, State>,
    before: Shared<'_, Before>,
    places: &[u32; 8],
    pushed: u8,
    v: Wide3<W>,
    w: Wide3<W>,
) {
    if pushed == 0 {
        return;
    }
    let vx = v.x.to_array();
    let vy = v.y.to_array();
    let vz = v.z.to_array();
    let wx = w.x.to_array();
    let wy = w.y.to_array();
    let wz = w.z.to_array();
    for i in 0..8 {
        if pushed & (1 << i) != 0 {
            let p = places[i] as usize;
            // SAFETY: `pushed` bit `i` is only set for dynamic bodies in this colour; the
            // constraint graph guarantees no two joints or contacts in a colour push the same
            // dynamic body.
            unsafe {
                let state = states.get_mut(p);
                let old_v = state.velocity;
                let old_w = state.spin;
                let new_v = Vec3::new(vx[i], vy[i], vz[i]);
                let new_w = Vec3::new(wx[i], wy[i], wz[i]);
                state.velocity = new_v;
                state.spin = new_w;
                let b = before.get_mut(p);
                b.velocity += new_v - old_v;
                b.spin += new_w - old_w;
            }
        }
    }
}

#[inline(always)]
unsafe fn warm_balls_k<W: Wide>(
    balls: Shared<'_, BallWide8>,
    meta: Shared<'_, Meta>,
    range: Range<usize>,
    states: Shared<'_, State>,
    before: Shared<'_, Before>,
) {
    for i in range {
        // SAFETY: caller guarantees exclusive access to pack `i` and its dynamic bodies.
        unsafe {
            let b = balls.get(i);
            let m = *meta.get(i);
            let (v_a, w_a) = gather_vw::<W>(states, &m.places[0]);
            let (v_b, w_b) = gather_vw::<W>(states, &m.places[1]);
            let (_, q_a) = gather_pose::<W>(states, &m.places[0]);
            let (_, q_b) = gather_pose::<W>(states, &m.places[1]);
            let (v_a, w_a, v_b, w_b) = b.warm_step(v_a, w_a, v_b, w_b, q_a, q_b);
            scatter_vw_before(states, before, &m.places[0], m.pushed[0], v_a, w_a);
            scatter_vw_before(states, before, &m.places[1], m.pushed[1], v_b, w_b);
        }
    }
}

#[inline(always)]
unsafe fn warm_hinges_k<W: Wide>(
    hinges: Shared<'_, HingeWide8>,
    meta: Shared<'_, Meta>,
    range: Range<usize>,
    states: Shared<'_, State>,
    before: Shared<'_, Before>,
) {
    for i in range {
        // SAFETY: caller guarantees exclusive access to pack `i` and its dynamic bodies.
        unsafe {
            let h = hinges.get(i);
            let m = *meta.get(i);
            let (v_a, w_a) = gather_vw::<W>(states, &m.places[0]);
            let (v_b, w_b) = gather_vw::<W>(states, &m.places[1]);
            let (_, q_a) = gather_pose::<W>(states, &m.places[0]);
            let (_, q_b) = gather_pose::<W>(states, &m.places[1]);
            let (v_a, w_a, v_b, w_b) = h.warm_step(v_a, w_a, v_b, w_b, q_a, q_b);
            scatter_vw_before(states, before, &m.places[0], m.pushed[0], v_a, w_a);
            scatter_vw_before(states, before, &m.places[1], m.pushed[1], v_b, w_b);
        }
    }
}

#[inline(always)]
unsafe fn warm_swings_k<W: Wide>(
    swings: Shared<'_, SwingTwistWide8>,
    meta: Shared<'_, Meta>,
    range: Range<usize>,
    states: Shared<'_, State>,
    before: Shared<'_, Before>,
) {
    for i in range {
        // SAFETY: caller guarantees exclusive access to pack `i` and its dynamic bodies.
        unsafe {
            let s = swings.get(i);
            let m = *meta.get(i);
            let (v_a, w_a) = gather_vw::<W>(states, &m.places[0]);
            let (v_b, w_b) = gather_vw::<W>(states, &m.places[1]);
            let (_, q_a) = gather_pose::<W>(states, &m.places[0]);
            let (_, q_b) = gather_pose::<W>(states, &m.places[1]);
            let (v_a, w_a, v_b, w_b) = s.warm_step(v_a, w_a, v_b, w_b, q_a, q_b);
            scatter_vw_before(states, before, &m.places[0], m.pushed[0], v_a, w_a);
            scatter_vw_before(states, before, &m.places[1], m.pushed[1], v_b, w_b);
        }
    }
}

/// Lets the wide joint packs in `range` know the inertia that bodies have now which turned far, see
/// [`Joint::weigh`].
///
/// # Safety
/// Nobody else uses the packs in `range`, and nobody writes to `states` and `weights` of their bodies.
pub(super) unsafe fn weigh(
    work: Work<'_>,
    range: Range<usize>,
    states: Shared<'_, State>,
    weights: Shared<'_, Weight>,
) {
    let (balls, hinges, swings) = split_range(&work, range);
    // SAFETY: the caller promises it.
    unsafe {
        for i in balls {
            let joints = work.balls.get_mut(i);
            turned_far(states, weights, work.ball_meta.get(i), |lane, _, now| {
                joints.weigh(lane, now);
            });
        }
        for i in hinges {
            let joints = work.hinges.get_mut(i);
            turned_far(
                states,
                weights,
                work.hinge_meta.get(i),
                |lane, turn, now| {
                    joints.weigh(lane, turn, now);
                },
            );
        }
        for i in swings {
            let joints = work.swing_twists.get_mut(i);
            turned_far(
                states,
                weights,
                work.swing_twist_meta.get(i),
                |lane, _, now| {
                    joints.weigh(lane, now);
                },
            );
        }
    }
}

/// Calls `weigh` with the lane, how the first body has turned, and the inertia of now, for each joint of
/// which a body has turned far, see [`Joint::weigh`].
///
/// # Safety
/// The places are in both lists, and nobody writes to them.
#[inline(always)]
unsafe fn turned_far(
    states: Shared<'_, State>,
    weights: Shared<'_, Weight>,
    meta: &Meta,
    mut weigh: impl FnMut(usize, Quat, [Option<Mat3>; 2]),
) {
    for lane in 0..8 {
        let places = meta.places.map(|side| side[lane] as usize);
        // SAFETY: the caller promises it.
        let [a, b] = places.map(|place| unsafe { states.get(place) });
        if (a.flags | b.flags) & flag::AFRESH != 0 {
            // SAFETY: as above.
            weigh(lane, a.turn(), unsafe {
                inertia_now([a, b], places, weights)
            });
        }
    }
}

/// The inverse inertia of those of two bodies that have turned far.
///
/// # Safety
/// Those have a place in `weights`, and nobody writes to it.
pub(super) unsafe fn inertia_now(
    states: [&State; 2],
    places: [usize; 2],
    weights: Shared<'_, Weight>,
) -> [Option<Mat3>; 2] {
    std::array::from_fn(|i| {
        let far = states[i].flags & flag::AFRESH != 0;
        // SAFETY: the caller promises it.
        far.then(|| unsafe { weights.get(places[i]) }.inverse_inertia.whole())
    })
}

#[inline(always)]
unsafe fn solve_balls_k<W: Wide>(
    balls: Shared<'_, BallWide8>,
    meta: Shared<'_, Meta>,
    range: Range<usize>,
    states: Shared<'_, State>,
    before: Shared<'_, Before>,
    push: bool,
) {
    for i in range {
        // SAFETY: caller guarantees exclusive access to pack `i` and its dynamic bodies.
        unsafe {
            let b = balls.get_mut(i);
            let m = *meta.get(i);
            let (v_a, w_a) = gather_vw::<W>(states, &m.places[0]);
            let (v_b, w_b) = gather_vw::<W>(states, &m.places[1]);
            let (mv_a, q_a) = gather_pose::<W>(states, &m.places[0]);
            let (mv_b, q_b) = gather_pose::<W>(states, &m.places[1]);
            let (v_a, w_a, v_b, w_b) = b.solve_step(v_a, w_a, v_b, w_b, mv_a, q_a, mv_b, q_b, push);
            scatter_vw_before(states, before, &m.places[0], m.pushed[0], v_a, w_a);
            scatter_vw_before(states, before, &m.places[1], m.pushed[1], v_b, w_b);
        }
    }
}

#[inline(always)]
unsafe fn solve_hinges_k<W: Wide>(
    hinges: Shared<'_, HingeWide8>,
    meta: Shared<'_, Meta>,
    range: Range<usize>,
    states: Shared<'_, State>,
    before: Shared<'_, Before>,
    per_h: f32,
    push: bool,
) {
    for i in range {
        // SAFETY: caller guarantees exclusive access to pack `i` and its dynamic bodies.
        unsafe {
            let h = hinges.get_mut(i);
            let m = *meta.get(i);
            let (v_a, w_a) = gather_vw::<W>(states, &m.places[0]);
            let (v_b, w_b) = gather_vw::<W>(states, &m.places[1]);
            let (mv_a, q_a) = gather_pose::<W>(states, &m.places[0]);
            let (mv_b, q_b) = gather_pose::<W>(states, &m.places[1]);
            let (v_a, w_a, v_b, w_b) =
                h.solve_step(v_a, w_a, v_b, w_b, mv_a, q_a, mv_b, q_b, per_h, push);
            scatter_vw_before(states, before, &m.places[0], m.pushed[0], v_a, w_a);
            scatter_vw_before(states, before, &m.places[1], m.pushed[1], v_b, w_b);
        }
    }
}

#[inline(always)]
unsafe fn solve_swings_k<W: Wide>(
    swings: Shared<'_, SwingTwistWide8>,
    meta: Shared<'_, Meta>,
    range: Range<usize>,
    states: Shared<'_, State>,
    before: Shared<'_, Before>,
    per_h: f32,
    push: bool,
) {
    for i in range {
        // SAFETY: caller guarantees exclusive access to pack `i` and its dynamic bodies.
        unsafe {
            let s = swings.get_mut(i);
            let m = *meta.get(i);
            let (v_a, w_a) = gather_vw::<W>(states, &m.places[0]);
            let (v_b, w_b) = gather_vw::<W>(states, &m.places[1]);
            let (mv_a, q_a) = gather_pose::<W>(states, &m.places[0]);
            let (mv_b, q_b) = gather_pose::<W>(states, &m.places[1]);
            let (v_a, w_a, v_b, w_b) =
                s.solve_step(v_a, w_a, v_b, w_b, mv_a, q_a, mv_b, q_b, per_h, push);
            scatter_vw_before(states, before, &m.places[0], m.pushed[0], v_a, w_a);
            scatter_vw_before(states, before, &m.places[1], m.pushed[1], v_b, w_b);
        }
    }
}

on_widest! {
    unsafe fn warm_balls(
        balls: Shared<'_, BallWide8>,
        meta: Shared<'_, Meta>,
        range: Range<usize>,
        states: Shared<'_, State>,
        before: Shared<'_, Before>,
    ) = warm_balls_k;
}

on_widest! {
    unsafe fn warm_hinges(
        hinges: Shared<'_, HingeWide8>,
        meta: Shared<'_, Meta>,
        range: Range<usize>,
        states: Shared<'_, State>,
        before: Shared<'_, Before>,
    ) = warm_hinges_k;
}

on_widest! {
    unsafe fn warm_swings(
        swings: Shared<'_, SwingTwistWide8>,
        meta: Shared<'_, Meta>,
        range: Range<usize>,
        states: Shared<'_, State>,
        before: Shared<'_, Before>,
    ) = warm_swings_k;
}

on_widest! {
    unsafe fn solve_balls(
        balls: Shared<'_, BallWide8>,
        meta: Shared<'_, Meta>,
        range: Range<usize>,
        states: Shared<'_, State>,
        before: Shared<'_, Before>,
        push: bool,
    ) = solve_balls_k;
}

on_widest! {
    unsafe fn solve_hinges(
        hinges: Shared<'_, HingeWide8>,
        meta: Shared<'_, Meta>,
        range: Range<usize>,
        states: Shared<'_, State>,
        before: Shared<'_, Before>,
        per_h: f32,
        push: bool,
    ) = solve_hinges_k;
}

on_widest! {
    unsafe fn solve_swings(
        swings: Shared<'_, SwingTwistWide8>,
        meta: Shared<'_, Meta>,
        range: Range<usize>,
        states: Shared<'_, State>,
        before: Shared<'_, Before>,
        per_h: f32,
        push: bool,
    ) = solve_swings_k;
}

/// Warm-starts the wide joint packs in `range`.
///
/// # Safety
/// Nobody else writes to the packs in `range` or their dynamic bodies' states/before.
pub(super) unsafe fn warm(
    work: Work<'_>,
    range: Range<usize>,
    states: Shared<'_, State>,
    before: Shared<'_, Before>,
) {
    let (balls, hinges, swings) = split_range(&work, range);
    // SAFETY: caller guarantees disjoint access to each sub-range and its dynamic bodies.
    unsafe {
        if !balls.is_empty() {
            warm_balls(work.balls, work.ball_meta, balls, states, before);
        }
        if !hinges.is_empty() {
            warm_hinges(work.hinges, work.hinge_meta, hinges, states, before);
        }
        if !swings.is_empty() {
            warm_swings(
                work.swing_twists,
                work.swing_twist_meta,
                swings,
                states,
                before,
            );
        }
    }
}

/// Solves the wide joint packs in `range` (with position bias when `push` is true).
///
/// # Safety
/// Nobody else writes to the packs in `range` or their dynamic bodies' states/before.
pub(super) unsafe fn solve(
    work: Work<'_>,
    range: Range<usize>,
    states: Shared<'_, State>,
    before: Shared<'_, Before>,
    per_h: f32,
    push: bool,
) {
    let (balls, hinges, swings) = split_range(&work, range);
    // SAFETY: caller guarantees disjoint access to each sub-range and its dynamic bodies.
    unsafe {
        if !balls.is_empty() {
            solve_balls(work.balls, work.ball_meta, balls, states, before, push);
        }
        if !hinges.is_empty() {
            solve_hinges(
                work.hinges,
                work.hinge_meta,
                hinges,
                states,
                before,
                per_h,
                push,
            );
        }
        if !swings.is_empty() {
            solve_swings(
                work.swing_twists,
                work.swing_twist_meta,
                swings,
                states,
                before,
                per_h,
                push,
            );
        }
    }
}

#[inline(always)]
unsafe fn hit_mask(states: Shared<'_, State>, meta: &Meta) -> u8 {
    let mut mask = 0u8;
    for lane in 0..8 {
        // SAFETY: caller guarantees no concurrent writes to these bodies' flags during this check.
        let (a, b) = unsafe {
            (
                states.get(meta.places[0][lane] as usize).flags,
                states.get(meta.places[1][lane] as usize).flags,
            )
        };
        if (a | b) & HIT != 0 {
            mask |= 1 << lane;
        }
    }
    mask
}

#[inline(always)]
unsafe fn scatter_vw_before_hit<W: Wide>(
    states: Shared<'_, State>,
    before: Shared<'_, Before>,
    places: &[u32; 8],
    pushed: u8,
    v: Wide3<W>,
    w: Wide3<W>,
) {
    if pushed == 0 {
        return;
    }
    let vx = v.x.to_array();
    let vy = v.y.to_array();
    let vz = v.z.to_array();
    let wx = w.x.to_array();
    let wy = w.y.to_array();
    let wz = w.z.to_array();
    for i in 0..8 {
        if pushed & (1 << i) != 0 {
            let p = places[i] as usize;
            // SAFETY: `pushed` bit `i` is only set for dynamic bodies in this colour; the
            // constraint graph guarantees no two joints or contacts in a colour push the same
            // dynamic body.
            unsafe {
                let state = states.get_mut(p);
                let old_v = state.velocity;
                let old_w = state.spin;
                let new_v = Vec3::new(vx[i], vy[i], vz[i]);
                let new_w = Vec3::new(wx[i], wy[i], wz[i]);
                state.velocity = new_v;
                state.spin = new_w;
                state.flags |= HIT;
                let b = before.get_mut(p);
                b.velocity += new_v - old_v;
                b.spin += new_w - old_w;
            }
        }
    }
}

#[inline(always)]
unsafe fn solve_balls_hit_k<W: Wide>(
    balls: Shared<'_, BallWide8>,
    meta: Shared<'_, Meta>,
    range: Range<usize>,
    states: Shared<'_, State>,
    before: Shared<'_, Before>,
    push: bool,
) {
    for i in range {
        // SAFETY: caller guarantees exclusive access to pack `i` and its dynamic bodies.
        unsafe {
            let m = *meta.get(i);
            let mask = hit_mask(states, &m);
            if mask == 0 {
                continue;
            }
            let b = balls.get_mut(i);
            let saved = (mask != 0xFF).then(|| b.save_state());
            let (v_a, w_a) = gather_vw::<W>(states, &m.places[0]);
            let (v_b, w_b) = gather_vw::<W>(states, &m.places[1]);
            let (mv_a, q_a) = gather_pose::<W>(states, &m.places[0]);
            let (mv_b, q_b) = gather_pose::<W>(states, &m.places[1]);
            let (v_a, w_a, v_b, w_b) = b.solve_step(v_a, w_a, v_b, w_b, mv_a, q_a, mv_b, q_b, push);
            if let Some(saved) = &saved {
                b.restore_unmasked(saved, mask);
            }
            scatter_vw_before_hit(states, before, &m.places[0], m.pushed[0] & mask, v_a, w_a);
            scatter_vw_before_hit(states, before, &m.places[1], m.pushed[1] & mask, v_b, w_b);
        }
    }
}

#[inline(always)]
unsafe fn solve_hinges_hit_k<W: Wide>(
    hinges: Shared<'_, HingeWide8>,
    meta: Shared<'_, Meta>,
    range: Range<usize>,
    states: Shared<'_, State>,
    before: Shared<'_, Before>,
    per_h: f32,
    push: bool,
) {
    for i in range {
        // SAFETY: caller guarantees exclusive access to pack `i` and its dynamic bodies.
        unsafe {
            let m = *meta.get(i);
            let mask = hit_mask(states, &m);
            if mask == 0 {
                continue;
            }
            let h = hinges.get_mut(i);
            let saved = (mask != 0xFF).then(|| h.save_state());
            let (v_a, w_a) = gather_vw::<W>(states, &m.places[0]);
            let (v_b, w_b) = gather_vw::<W>(states, &m.places[1]);
            let (mv_a, q_a) = gather_pose::<W>(states, &m.places[0]);
            let (mv_b, q_b) = gather_pose::<W>(states, &m.places[1]);
            let (v_a, w_a, v_b, w_b) =
                h.solve_step(v_a, w_a, v_b, w_b, mv_a, q_a, mv_b, q_b, per_h, push);
            if let Some(saved) = &saved {
                h.restore_unmasked(saved, mask);
            }
            scatter_vw_before_hit(states, before, &m.places[0], m.pushed[0] & mask, v_a, w_a);
            scatter_vw_before_hit(states, before, &m.places[1], m.pushed[1] & mask, v_b, w_b);
        }
    }
}

#[inline(always)]
unsafe fn solve_swings_hit_k<W: Wide>(
    swings: Shared<'_, SwingTwistWide8>,
    meta: Shared<'_, Meta>,
    range: Range<usize>,
    states: Shared<'_, State>,
    before: Shared<'_, Before>,
    per_h: f32,
    push: bool,
) {
    for i in range {
        // SAFETY: caller guarantees exclusive access to pack `i` and its dynamic bodies.
        unsafe {
            let m = *meta.get(i);
            let mask = hit_mask(states, &m);
            if mask == 0 {
                continue;
            }
            let s = swings.get_mut(i);
            let saved = (mask != 0xFF).then(|| s.save_state());
            let (v_a, w_a) = gather_vw::<W>(states, &m.places[0]);
            let (v_b, w_b) = gather_vw::<W>(states, &m.places[1]);
            let (mv_a, q_a) = gather_pose::<W>(states, &m.places[0]);
            let (mv_b, q_b) = gather_pose::<W>(states, &m.places[1]);
            let (v_a, w_a, v_b, w_b) =
                s.solve_step(v_a, w_a, v_b, w_b, mv_a, q_a, mv_b, q_b, per_h, push);
            if let Some(saved) = &saved {
                s.restore_unmasked(saved, mask);
            }
            scatter_vw_before_hit(states, before, &m.places[0], m.pushed[0] & mask, v_a, w_a);
            scatter_vw_before_hit(states, before, &m.places[1], m.pushed[1] & mask, v_b, w_b);
        }
    }
}

on_widest! {
    unsafe fn solve_balls_hit(
        balls: Shared<'_, BallWide8>,
        meta: Shared<'_, Meta>,
        range: Range<usize>,
        states: Shared<'_, State>,
        before: Shared<'_, Before>,
        push: bool,
    ) = solve_balls_hit_k;
}

on_widest! {
    unsafe fn solve_hinges_hit(
        hinges: Shared<'_, HingeWide8>,
        meta: Shared<'_, Meta>,
        range: Range<usize>,
        states: Shared<'_, State>,
        before: Shared<'_, Before>,
        per_h: f32,
        push: bool,
    ) = solve_hinges_hit_k;
}

on_widest! {
    unsafe fn solve_swings_hit(
        swings: Shared<'_, SwingTwistWide8>,
        meta: Shared<'_, Meta>,
        range: Range<usize>,
        states: Shared<'_, State>,
        before: Shared<'_, Before>,
        per_h: f32,
        push: bool,
    ) = solve_swings_hit_k;
}

/// Solves only lanes in `range` whose bodies were marked [`HIT`] by a hard contact impact, and
/// propagates [`HIT`] across solved joints so the next pass reaches further up the chain.
///
/// # Safety
/// Nobody else writes to the packs in `range` or their dynamic bodies' states/before.
pub(super) unsafe fn solve_hit(
    work: Work<'_>,
    range: Range<usize>,
    states: Shared<'_, State>,
    before: Shared<'_, Before>,
    per_h: f32,
    push: bool,
) {
    let (balls, hinges, swings) = split_range(&work, range);
    // SAFETY: caller guarantees disjoint access to each sub-range and its dynamic bodies.
    unsafe {
        if !balls.is_empty() {
            solve_balls_hit(work.balls, work.ball_meta, balls, states, before, push);
        }
        if !hinges.is_empty() {
            solve_hinges_hit(
                work.hinges,
                work.hinge_meta,
                hinges,
                states,
                before,
                per_h,
                push,
            );
        }
        if !swings.is_empty() {
            solve_swings_hit(
                work.swing_twists,
                work.swing_twist_meta,
                swings,
                states,
                before,
                per_h,
                push,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::body::Kind;
    use crate::graph::List;
    use crate::joint::{Ball, Drive, Fixed, Hinge, JointKind, SwingTwist};
    use crate::math::{Mat3, Pose, Quat, outside, quat_from_axis_angle, unit};
    use crate::simd::{With, run_with};
    use crate::solver::{Scratch, Solving, solve};
    use threads::Pool;

    fn dyn_body(mass: f32, pos: Vec3, turn: Quat, vel: Vec3, spin: Vec3) -> Body {
        let diag = Vec3::new(0.18 * mass, 0.06 * mass, 0.16 * mass);
        let li = Mat3::from_diagonal(diag);
        let linv = Mat3::from_diagonal(Vec3::new(1.0 / diag.x, 1.0 / diag.y, 1.0 / diag.z));
        let mut b = world_body();
        b.kind = Kind::Dynamic;
        b.flags = flag::DYNAMIC;
        b.pose = Pose::new(pos, turn);
        b.centre = pos;
        b.last_centre = pos;
        b.last_turn = turn;
        b.velocity = vel;
        b.spin = spin;
        b.inverse_mass = 1.0 / mass;
        b.gravity_scale = 1.0;
        b.local_inertia = li;
        b.local_inverse_inertia = linv;
        b.inverse_inertia = outside(turn, &linv);
        b
    }

    /// Builds a mixed scene of 11 balls, 11 hinges (limited & unlimited), 11 swing-twists,
    /// 3 motorized hinges, and 3 fixed joints — all pairwise disjoint dynamic pairs (so they all
    /// share colour 0, exercising both full 8-wide packs and scalar leftovers) — added in `order`.
    fn run_order(order: &[usize], threads: usize, with: With) -> Vec<u32> {
        let n_pairs = order.len();
        let mut bodies = Vec::with_capacity(2 * n_pairs);
        let mut awake = Vec::with_capacity(2 * n_pairs);
        for i in 0..n_pairs {
            let t = i as f32 * 0.17;
            let qa = unit(quat_from_axis_angle(
                Vec3::new(0.3, 1.0, -0.4).normalize(),
                0.4 + 0.1 * (i % 7) as f32,
            ));
            let qb = unit(quat_from_axis_angle(
                Vec3::new(-0.5, 0.6, 0.9).normalize(),
                0.7 + 0.12 * (i % 5) as f32,
            ));
            let base = Vec3::new(i as f32 * 2.0, 2.0, 0.0);
            let a = dyn_body(
                2.0 + (i % 3) as f32,
                base,
                qa,
                Vec3::new(0.2 * t, -0.5, 0.3),
                Vec3::new(0.8, -0.4, 0.5),
            );
            let b = dyn_body(
                1.5 + (i % 4) as f32,
                base + Vec3::new(0.4, 0.0, 0.0),
                qb,
                Vec3::new(-0.3, 0.4, -0.2 * t),
                Vec3::new(-0.6, 0.9, -0.3),
            );
            bodies.push(a);
            bodies.push(b);
            bodies[2 * i].awake = (2 * i) as u32;
            bodies[2 * i + 1].awake = (2 * i + 1) as u32;
            awake.push((2 * i) as u32);
            awake.push((2 * i + 1) as u32);
        }

        let make_joint = |i: usize| {
            let pair = [(2 * i) as u32, (2 * i + 1) as u32];
            let frames = [
                Pose::new(Vec3::new(0.2, 0.0, 0.0), Quat::IDENTITY),
                Pose::new(Vec3::new(-0.2, 0.0, 0.0), Quat::IDENTITY),
            ];
            let kind = if i < 11 {
                JointKind::Ball(Ball::new())
            } else if i < 22 {
                let mut h = Hinge::new();
                if i.is_multiple_of(2) {
                    h.limits = Some([-0.35, 0.45]);
                }
                JointKind::Hinge(h)
            } else if i < 33 {
                JointKind::SwingTwist(SwingTwist::elliptical(0.55, 0.35, [-0.25, 0.3]))
            } else if i < 36 {
                let mut h = Hinge::new();
                h.drive = Some(Drive::Motor {
                    speed: 2.0,
                    max_force: 25.0,
                });
                JointKind::Hinge(h)
            } else {
                JointKind::Fixed(Fixed::new())
            };
            Joint::new(pair, frames, kind).unwrap()
        };

        let mut joints = Vec::with_capacity(n_pairs);
        let mut graph = Graph::default();
        for &slot in order {
            let idx = joints.len() as u32;
            let j = make_joint(slot);
            let pushed = j.bodies.map(Some);
            joints.push(j);
            graph.add(List::Joints, idx, pushed);
        }

        let step = Step::new(1.0 / 60.0, 4, Vec3::new(0.0, -9.81, 0.0));
        let pool = if threads > 1 {
            Pool::new(threads)
        } else {
            Pool::one()
        };
        let mut scratch = Scratch::default();
        run_with(with, || {
            for _ in 0..8 {
                crate::team::with(&pool, |team| {
                    solve(Solving {
                        step: &step,
                        team,
                        bodies: &mut bodies,
                        awake: &awake,
                        resting: &[],
                        contacts: &mut [],
                        joints: &mut joints,
                        graph: &graph,
                        scratch: &mut scratch,
                    })
                });
            }
        });
        assert_eq!(scratch.joint_groups.colours[0].ball_ids.len(), 1);
        assert_eq!(scratch.joint_groups.colours[0].hinge_ids.len(), 1);
        assert_eq!(scratch.joint_groups.colours[0].swing_twist_ids.len(), 1);
        // 3 ball + 3 hinge + 3 swing-twist leftovers + 3 motor hinges + 3 fixed = 15 scalar.
        assert_eq!(scratch.joint_groups.colours[0].scalar.len(), 15);

        let mut bits = Vec::new();
        for body in &bodies {
            for v in [body.centre, body.velocity, body.spin] {
                bits.extend([v.x.to_bits(), v.y.to_bits(), v.z.to_bits()]);
            }
            let q = body.pose.turn;
            bits.extend([q.w.to_bits(), q.x.to_bits(), q.y.to_bits(), q.z.to_bits()]);
        }
        bits
    }

    #[test]
    fn wide_joints_match_bits_across_threads_isa_and_insertion_order() {
        let forward: Vec<usize> = (0..39).collect();
        let reversed: Vec<usize> = (0..39).rev().collect();
        let interleaved: Vec<usize> = (0..39).map(|i| (i * 17 + 5) % 39).collect();

        let base = run_order(&forward, 1, With::Widest);
        for threads in [2, 5, 12] {
            assert_eq!(
                run_order(&forward, threads, With::Widest),
                base,
                "{threads} threads"
            );
        }
        assert_eq!(run_order(&forward, 1, With::Less), base, "SSE2");
        assert_eq!(run_order(&forward, 1, With::None), base, "Plain");
        assert_eq!(
            run_order(&reversed, 1, With::Widest),
            base,
            "reversed order"
        );
        assert_eq!(
            run_order(&interleaved, 5, With::Widest),
            base,
            "interleaved order on 5 threads"
        );
    }
}
