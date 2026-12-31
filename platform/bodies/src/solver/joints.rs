//! Eight-at-once Ball, Hinge, and SwingTwist joints in the solver.
//!
//! The colours are those of Box3D's `constraint_graph.c` (MIT, © Erin Catto), which solves the joints of one
//! after the other. What an eight solves is in `joint/wide.rs`, with whom that follows.
//!
//! Joints of the same kind within a colour are grouped into full eights whenever the constraint
//! graph changes (not on every step). Leftover joints (< 8), joints with drives/muscles/locks not
//! covered by the wide form, other joint kinds, and the overflow colour stay one at a time.

use std::mem::{MaybeUninit, offset_of};
use std::ops::Range;

use super::{Before, Weight};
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum Kind {
    Ball,
    Hinge,
    SwingTwist,
    /// One that is not in an eight.
    #[default]
    Single,
}

/// Where a joint is in its colour.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Slot {
    pub kind: Kind,
    lane: u8,
    eight: u32,
}

/// Wide packs and scalar leftovers of one colour.
#[derive(Debug, Default)]
pub(super) struct Colour {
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
    pub(super) fn clear(&mut self) {
        self.ball_ids.clear();
        self.hinge_ids.clear();
        self.swing_twist_ids.clear();
        self.scalar.clear();
    }

    pub(super) fn resize_blocks(&mut self) {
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

    pub(super) fn wide_len(&self) -> usize {
        self.ball_ids.len() + self.hinge_ids.len() + self.swing_twist_ids.len()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.wide_len() + self.scalar.len() == 0
    }

    /// Puts a joint into the first free lane of its kind.
    pub(super) fn take(&mut self, joint: u32, kind: Kind) {
        let ids = match kind {
            Kind::Ball => &mut self.ball_ids,
            Kind::Hinge => &mut self.hinge_ids,
            Kind::SwingTwist => &mut self.swing_twist_ids,
            Kind::Single => return self.scalar.push(joint),
        };
        let last = ids
            .last_mut()
            .and_then(|ids| ids.iter_mut().find(|id| **id == NONE));
        match last {
            Some(free) => *free = joint,
            None => {
                let mut new = [NONE; 8];
                new[0] = joint;
                ids.push(new);
            }
        }
    }

    pub(super) fn work(&mut self) -> Work<'_> {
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
    pub(super) colours: Vec<Colour>,
    /// By joint. Only of those that are in a colour.
    slots: Vec<Slot>,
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

impl Work<'_> {
    pub(super) fn wide_len(&self) -> usize {
        self.ball_ids.len() + self.hinge_ids.len() + self.swing_twist_ids.len()
    }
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
        self.slots.clear();
        self.slots.resize(joints.len(), Slot::default());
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
            for (kind, ids) in [
                (Kind::Ball, &dst.ball_ids),
                (Kind::Hinge, &dst.hinge_ids),
                (Kind::SwingTwist, &dst.swing_twist_ids),
            ] {
                for (eight, ids) in (0..).zip(ids) {
                    for (lane, &joint) in (0..).zip(ids) {
                        self.slots[joint as usize] = Slot { kind, lane, eight };
                    }
                }
            }
        }
    }

    pub(super) fn scalar_len(&self, colour: usize) -> usize {
        self.colours[colour].scalar.len()
    }

    pub(super) fn wide_len(&self, colour: usize) -> usize {
        self.colours[colour].wide_len()
    }

    pub(super) fn works(&mut self) -> ([Work<'_>; OVERFLOW], &[Slot]) {
        let mut iter = self.colours.iter_mut();
        let works = std::array::from_fn(|_| iter.next().map_or(Work::default(), Colour::work));
        (works, &self.slots)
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
fn resolve_meta(joints: [&Joint; 8], places: &[u32], states: &[State]) -> Meta {
    let still = (states.len() - 1) as u32;
    let mut meta = Meta {
        places: [[still; 8]; 2],
        pushed: [0; 2],
    };
    for (lane, j) in joints.into_iter().enumerate() {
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
/// Nobody else writes to the packs in `range` or to their joints, and nobody writes to `bodies`, `places`
/// or `states`.
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn prepare(
    work: Work<'_>,
    range: Range<usize>,
    joints: Shared<'_, Joint>,
    bodies: &[Body],
    world: &Body,
    places: &[u32],
    states: &[State],
    step: &Step,
) {
    let (balls, hinges, swings) = split_range(&work, range);
    for i in balls {
        // SAFETY: the caller promises that nobody else has pack `i` or its joints.
        unsafe {
            let eight = work.ball_ids[i].map(|id| joints.get(id as usize));
            work.balls
                .get_mut(i)
                .prepare_eight(eight, bodies, world, step);
            *work.ball_meta.get_mut(i) = resolve_meta(eight, places, states);
        }
    }
    for i in hinges {
        // SAFETY: the caller promises that nobody else has pack `i` or its joints.
        unsafe {
            let eight = work.hinge_ids[i].map(|id| joints.get(id as usize));
            work.hinges
                .get_mut(i)
                .prepare_eight(eight, bodies, world, step);
            *work.hinge_meta.get_mut(i) = resolve_meta(eight, places, states);
        }
    }
    for i in swings {
        // SAFETY: the caller promises that nobody else has pack `i` or its joints.
        unsafe {
            let eight = work.swing_twist_ids[i].map(|id| joints.get(id as usize));
            work.swing_twists
                .get_mut(i)
                .prepare_eight(eight, bodies, world, step);
            *work.swing_twist_meta.get_mut(i) = resolve_meta(eight, places, states);
        }
    }
}

/// The joints of these eights.
pub(super) fn ids<'a>(work: &Work<'a>, range: Range<usize>) -> impl Iterator<Item = u32> + use<'a> {
    let (balls, hinges, swings) = split_range(work, range);
    let ids = work.ball_ids[balls].iter().chain(&work.hinge_ids[hinges]);
    ids.chain(&work.swing_twist_ids[swings]).flatten().copied()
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
    let (_balls, hinges, swings) = split_range(&work, range);
    // SAFETY: the caller promises it.
    unsafe {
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

/// How joints are gone through.
#[derive(Debug, Clone, Copy)]
pub(super) struct Pass {
    pub per_h: f32,
    /// Whether what has come apart is pulled together too.
    pub push: bool,
}

#[inline(always)]
unsafe fn solve_balls_k<W: Wide>(
    balls: Shared<'_, BallWide8>,
    meta: Shared<'_, Meta>,
    range: Range<usize>,
    states: Shared<'_, State>,
    before: Shared<'_, Before>,
    pass: Pass,
) {
    for i in range {
        // SAFETY: caller guarantees exclusive access to pack `i` and its dynamic bodies.
        unsafe {
            let m = *meta.get(i);
            let b = balls.get_mut(i);
            let (v_a, w_a) = gather_vw::<W>(states, &m.places[0]);
            let (v_b, w_b) = gather_vw::<W>(states, &m.places[1]);
            let (mv_a, q_a) = gather_pose::<W>(states, &m.places[0]);
            let (mv_b, q_b) = gather_pose::<W>(states, &m.places[1]);
            let (v_a, w_a, v_b, w_b) =
                b.solve_step(v_a, w_a, v_b, w_b, mv_a, q_a, mv_b, q_b, pass.push);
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
    pass: Pass,
) {
    for i in range {
        // SAFETY: caller guarantees exclusive access to pack `i` and its dynamic bodies.
        unsafe {
            let m = *meta.get(i);
            let h = hinges.get_mut(i);
            let (v_a, w_a) = gather_vw::<W>(states, &m.places[0]);
            let (v_b, w_b) = gather_vw::<W>(states, &m.places[1]);
            let (mv_a, q_a) = gather_pose::<W>(states, &m.places[0]);
            let (mv_b, q_b) = gather_pose::<W>(states, &m.places[1]);
            let (v_a, w_a, v_b, w_b) = h.solve_step(
                v_a, w_a, v_b, w_b, mv_a, q_a, mv_b, q_b, pass.per_h, pass.push,
            );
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
    pass: Pass,
) {
    for i in range {
        // SAFETY: caller guarantees exclusive access to pack `i` and its dynamic bodies.
        unsafe {
            let m = *meta.get(i);
            let s = swings.get_mut(i);
            let (v_a, w_a) = gather_vw::<W>(states, &m.places[0]);
            let (v_b, w_b) = gather_vw::<W>(states, &m.places[1]);
            let (mv_a, q_a) = gather_pose::<W>(states, &m.places[0]);
            let (mv_b, q_b) = gather_pose::<W>(states, &m.places[1]);
            let (v_a, w_a, v_b, w_b) = s.solve_step(
                v_a, w_a, v_b, w_b, mv_a, q_a, mv_b, q_b, pass.per_h, pass.push,
            );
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
        pass: Pass,
    ) = solve_balls_k;
}

on_widest! {
    unsafe fn solve_hinges(
        hinges: Shared<'_, HingeWide8>,
        meta: Shared<'_, Meta>,
        range: Range<usize>,
        states: Shared<'_, State>,
        before: Shared<'_, Before>,
        pass: Pass,
    ) = solve_hinges_k;
}

on_widest! {
    unsafe fn solve_swings(
        swings: Shared<'_, SwingTwistWide8>,
        meta: Shared<'_, Meta>,
        range: Range<usize>,
        states: Shared<'_, State>,
        before: Shared<'_, Before>,
        pass: Pass,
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

/// Solves the wide joint packs in `range` as `pass` says.
///
/// # Safety
/// Nobody else writes to the packs in `range` or their dynamic bodies' states/before.
pub(super) unsafe fn solve(
    work: Work<'_>,
    range: Range<usize>,
    states: Shared<'_, State>,
    before: Shared<'_, Before>,
    pass: Pass,
) {
    let (balls, hinges, swings) = split_range(&work, range);
    // SAFETY: caller guarantees disjoint access to each sub-range and its dynamic bodies.
    unsafe {
        if !balls.is_empty() {
            solve_balls(work.balls, work.ball_meta, balls, states, before, pass);
        }
        if !hinges.is_empty() {
            solve_hinges(work.hinges, work.hinge_meta, hinges, states, before, pass);
        }
        if !swings.is_empty() {
            solve_swings(
                work.swing_twists,
                work.swing_twist_meta,
                swings,
                states,
                before,
                pass,
            );
        }
    }
}

/// Fills eights with joints that are in other ones too, as these are now.
///
/// # Safety
/// Nobody else uses the eights in `range`, and nobody writes to `all` meanwhile.
pub(super) unsafe fn gather(near: Work<'_>, range: Range<usize>, all: &Work<'_>, slots: &[Slot]) {
    let (balls, hinges, swings) = split_range(&near, range);
    // SAFETY: the caller promises it.
    unsafe {
        gather_of(near.ball_ids, near.balls, all.balls, balls.clone(), slots);
        gather_metas(near.ball_ids, near.ball_meta, all.ball_meta, balls, slots);
        gather_of(
            near.hinge_ids,
            near.hinges,
            all.hinges,
            hinges.clone(),
            slots,
        );
        gather_metas(
            near.hinge_ids,
            near.hinge_meta,
            all.hinge_meta,
            hinges,
            slots,
        );
        let ids = near.swing_twist_ids;
        gather_of(
            ids,
            near.swing_twists,
            all.swing_twists,
            swings.clone(),
            slots,
        );
        gather_metas(
            ids,
            near.swing_twist_meta,
            all.swing_twist_meta,
            swings,
            slots,
        );
    }
}

/// Gives back what was pushed since [`gather`]. It comes last in each eight, and nothing before it
/// changes.
///
/// # Safety
/// Nobody else uses these joints in either place.
pub(super) unsafe fn put_back(near: Work<'_>, range: Range<usize>, all: &Work<'_>, slots: &[Slot]) {
    let (balls, hinges, swings) = split_range(&near, range);
    // SAFETY: the caller promises it.
    unsafe {
        let from = offset_of!(BallWide8, linear_impulse);
        put_back_of(near.ball_ids, near.balls, all.balls, balls, slots, from);
        let from = offset_of!(HingeWide8, linear_impulse);
        put_back_of(near.hinge_ids, near.hinges, all.hinges, hinges, slots, from);
        let from = offset_of!(SwingTwistWide8, linear_impulse);
        let ids = near.swing_twist_ids;
        put_back_of(
            ids,
            near.swing_twists,
            all.swing_twists,
            swings,
            slots,
            from,
        );
    }
}

/// The lanes of an eight that have a joint, and where that is otherwise.
fn lanes<'a>(ids: &'a [u32; 8], slots: &'a [Slot]) -> impl Iterator<Item = (usize, Slot)> + 'a {
    let joints = ids.iter().take_while(|&&joint| joint != NONE);
    joints.map(|&joint| slots[joint as usize]).enumerate()
}

/// # Safety
/// As for [`gather`].
unsafe fn gather_of<T>(
    ids: &[[u32; 8]],
    near: Shared<'_, T>,
    all: Shared<'_, T>,
    range: Range<usize>,
    slots: &[Slot],
) {
    for i in range {
        for (lane, slot) in lanes(&ids[i], slots) {
            // SAFETY: the caller promises it.
            unsafe {
                let from = all.place(slot.eight as usize);
                copy_lane(near.place(i), lane, from, slot.lane as usize, 0);
            }
        }
    }
}

/// # Safety
/// As for [`put_back`].
unsafe fn put_back_of<T>(
    ids: &[[u32; 8]],
    near: Shared<'_, T>,
    all: Shared<'_, T>,
    range: Range<usize>,
    slots: &[Slot],
    from: usize,
) {
    for i in range {
        for (lane, slot) in lanes(&ids[i], slots) {
            // SAFETY: the caller promises it. Others may write to other lanes of the same eight.
            unsafe {
                let to = all.place(slot.eight as usize);
                copy_lane(to, slot.lane as usize, near.place(i), lane, from);
            }
        }
    }
}

/// # Safety
/// As for [`gather`].
unsafe fn gather_metas(
    ids: &[[u32; 8]],
    near: Shared<'_, Meta>,
    all: Shared<'_, Meta>,
    range: Range<usize>,
    slots: &[Slot],
) {
    for i in range {
        let mut meta = Meta::default();
        for (lane, slot) in lanes(&ids[i], slots) {
            // SAFETY: the caller promises it.
            let from = unsafe { all.get(slot.eight as usize) };
            for side in 0..2 {
                // What is read in lanes without a joint must be of nobody else, so that is the first's.
                let last = if lane == 0 { 8 } else { lane + 1 };
                meta.places[side][lane..last].fill(from.places[side][slot.lane as usize]);
                meta.pushed[side] |= (from.pushed[side] >> slot.lane & 1) << lane;
            }
        }
        // SAFETY: as above.
        unsafe { *near.get_mut(i) = meta };
    }
}

/// Copies what a lane of an eight has from byte `first` on into a lane of another.
///
/// # Safety
/// Nobody else uses these lanes meanwhile. `T` is nothing but rows of eight numbers of four bytes each, and one
/// of them begins at `first`.
#[inline(always)]
unsafe fn copy_lane<T>(to: *mut T, to_lane: usize, from: *const T, from_lane: usize, first: usize) {
    type Number = MaybeUninit<u32>;
    const { assert!(size_of::<T>().is_multiple_of(size_of::<[Number; 8]>())) };
    for row in (first..size_of::<T>()).step_by(size_of::<[Number; 8]>()) {
        // SAFETY: the caller promises that there are such numbers. What only fills an eight up at its
        // end may be anything.
        unsafe {
            let number = *from.byte_add(row).cast::<Number>().add(from_lane);
            *to.byte_add(row).cast::<Number>().add(to_lane) = number;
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
                        gaps_are_old: false,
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
