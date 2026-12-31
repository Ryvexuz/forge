//! Joints near bodies that were hit are gone through more often than others. They are few and lie scattered
//! among the eights of all joints, so they are copied into eights of their own for that.

use super::joints::{Pass, Store, gather, put_back, solve};
use super::moves::at_most;
use super::{HARD_HIT_SQ, Run, Stage};
use crate::NONE;
use crate::body::flag;
use crate::graph::OVERFLOW;
use crate::joint::JointKind;
use crate::team::Team;
use crate::tuning::{LINK_RATIO, LINK_TURN};

/// How many joints a blow goes over: an arm or a leg has two, and then comes the trunk.
const REACH: usize = 3;
/// So many eights are gone through in one go.
const GRAIN: usize = 4;

/// Kept from step to step, so that it does not ask for memory in each.
#[derive(Debug, Default)]
pub(super) struct Struck {
    /// By joint and by place of a body, when it was last found.
    joints: Vec<u32>,
    places: Vec<u32>,
    time: u32,
    /// Places of bodies with joints that carry too much for them in this whole step.
    pub strained: Vec<u32>,
    /// Those of them that hang between balls and can whirl like a skipping rope.
    links: Vec<u32>,
    /// How many there were when the joints near them were last looked for, if no other body was hit then.
    known: usize,
    /// Places of bodies that were hit, and then of those near them.
    found: Vec<u32>,
    /// The joints near them, sorted as all are.
    near: Store,
    /// Which colours those have.
    colours: Vec<usize>,
    overflow: Vec<u32>,
}

impl Struck {
    /// Begins a step with the bodies whose bits are set.
    ///
    /// # Safety
    /// Those are places of awake bodies, and nobody else uses anything of `run` meanwhile.
    pub unsafe fn begin(&mut self, run: &Run) {
        self.strained.clear();
        self.links.clear();
        self.known = 0;
        // SAFETY: the caller promises it.
        let strained = unsafe { run.strained.part(0, run.strained.len()) };
        for (i, bits) in strained.iter_mut().enumerate() {
            let bits = bits.get_mut();
            while *bits != 0 {
                self.strained.push(i as u32 * 32 + bits.trailing_zeros());
                *bits &= *bits - 1;
            }
        }
        for &place in &self.strained {
            // SAFETY: the caller promises it, here and below.
            let body = unsafe { run.bodies.get(run.awake[place as usize] as usize) };
            // It hangs by balls alone, whole ones, from what is far heavier.
            let is_link = |&joint: &u32| {
                // SAFETY: the caller promises it.
                let joint = unsafe { run.joints.get(joint as usize) };
                // SAFETY: as above.
                let [a, b] = joint.bodies.map(|other| unsafe { run.body(other) });
                let ends = [a, b].map(|body| body.pose);
                let ends = [0, 1].map(|i| ends[i].point(joint.frames[i].at));
                let open = ends[1].distance(ends[0]);
                let heavier = a.inverse_mass.min(b.inverse_mass) * LINK_RATIO;
                matches!(joint.kind, JointKind::Ball(_))
                    && heavier < body.inverse_mass
                    && open < 2.0 * body.outer
            };
            if body.joints.len() > 1 && body.joints.iter().all(is_link) {
                self.links.push(place);
            }
        }
    }

    /// Finds the joints near bodies that contacts pushed hard in this substep. Says whether there are any.
    ///
    /// # Safety
    /// `jointed` are places of awake bodies, and nobody else uses anything of `run` meanwhile.
    pub unsafe fn find(&mut self, jointed: &[u32], run: &Run) -> bool {
        self.found.clear();
        for &place in jointed {
            // SAFETY: the caller promises it.
            let (state, before) = unsafe {
                (
                    run.states.get(place as usize),
                    run.before.get(place as usize),
                )
            };
            if (state.velocity - before.velocity).length_sq() > HARD_HIT_SQ {
                self.found.push(place);
            }
        }
        if self.found.is_empty() && self.known > 0 {
            return true;
        }
        self.known = if self.found.is_empty() {
            self.strained.len()
        } else {
            0
        };
        self.found.extend(&self.strained);
        if self.found.is_empty() {
            return false;
        }
        for colour in self.colours.drain(..) {
            self.near.colours[colour].clear();
        }
        self.overflow.clear();
        self.near.colours.resize_with(OVERFLOW, Default::default);
        self.joints.resize(run.joints.len(), 0);
        self.places.resize(run.states.len(), 0);
        self.time = self.time.wrapping_add(1);
        if self.time == 0 {
            // Once in some weeks.
            self.joints.fill(0);
            self.places.fill(0);
            self.time = 1;
        }
        for &place in &self.found {
            self.places[place as usize] = self.time;
        }
        let mut next = 0;
        for _ in 0..REACH {
            let last = self.found.len();
            for i in next..last {
                let index = run.awake[self.found[i] as usize];
                // SAFETY: the caller promises it.
                let body = unsafe { run.bodies.get(index as usize) };
                for &joint in &body.joints {
                    // SAFETY: as above.
                    unsafe { self.take(joint, run) };
                }
            }
            next = last;
        }
        for &colour in &self.colours {
            self.near.colours[colour].resize_blocks();
        }
        true
    }

    /// Puts a joint with the others that were found, and its bodies too.
    ///
    /// # Safety
    /// As for [`Self::find`].
    unsafe fn take(&mut self, index: u32, run: &Run) {
        // SAFETY: the caller promises it.
        let joint = unsafe { run.joints.get(index as usize) };
        if joint.colour == NONE
            || std::mem::replace(&mut self.joints[index as usize], self.time) == self.time
        {
            return;
        }
        let colour = joint.colour as usize;
        if colour == OVERFLOW {
            self.overflow.push(index);
        } else {
            let near = &mut self.near.colours[colour];
            if near.is_empty() {
                self.colours.push(colour);
            }
            near.take(index, run.slots[index as usize].kind);
        }
        for body in joint.bodies.into_iter().filter(|&body| body != NONE) {
            // SAFETY: as above.
            let place = unsafe { *run.places.get(body as usize) };
            // SAFETY: as above.
            let moves = |place| unsafe { run.states.get(place) }.flags & flag::DYNAMIC != 0;
            if place != NONE
                && moves(place as usize)
                && std::mem::replace(&mut self.places[place as usize], self.time) != self.time
            {
                self.found.push(place);
            }
        }
    }

    /// Goes through the joints that were found, `rounds` times, in the order of their colours.
    ///
    /// # Safety
    /// Nobody else uses anything of `run` meanwhile.
    pub unsafe fn solve(&mut self, team: &mut Team, run: &Run, push: bool, rounds: usize) {
        let stage = if push { Stage::Push } else { Stage::Hold };
        let pass = Pass {
            per_h: run.step.per_h,
            push,
        };
        for round in 0..rounds {
            for &joint in &self.overflow {
                // SAFETY: the caller promises it.
                unsafe { run.joint(stage, joint) };
            }
            for &colour in &self.colours {
                let near = self.near.colours[colour].work();
                let all = &run.joint_works[colour];
                team.ranges(near.wide_len(), GRAIN, None, |range| {
                    // SAFETY: these eights are of this thread alone. No two joints of a colour have a body in
                    // common that can be pushed, and each is in one of the other eights only.
                    unsafe {
                        if round == 0 {
                            gather(near, range.clone(), all, run.slots);
                        }
                        solve(near, range.clone(), run.states, run.before, pass);
                        if round == rounds - 1 {
                            put_back(near, range, all, run.slots);
                        }
                    }
                });
                team.ranges(near.scalar.len(), GRAIN, None, |range| {
                    for &joint in &near.scalar[range] {
                        // SAFETY: as above.
                        unsafe { run.joint(stage, joint) };
                    }
                });
            }
        }
        if push {
            let most = LINK_TURN / run.step.dt;
            for &place in &self.links {
                // SAFETY: the caller promises it.
                let (state, before) = unsafe {
                    (
                        run.states.get_mut(place as usize),
                        run.before.get_mut(place as usize),
                    )
                };
                let slower = at_most(state.spin, most);
                // It is not from contacts.
                before.spin += slower - state.spin;
                state.spin = slower;
            }
        }
    }
}
