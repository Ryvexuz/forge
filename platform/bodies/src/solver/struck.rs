//! Joints near bodies that were hit are gone through more often than others. They are few and lie scattered
//! among the eights of all joints, so they are copied into eights of their own for that.

use super::joints::{Pass, Store, gather, put_back, solve};
use super::{HARD_HIT_SQ, Run, Stage};
use crate::NONE;
use crate::body::flag;
use crate::graph::OVERFLOW;
use crate::team::Team;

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
    /// Places of bodies that were hit, and then of those near them.
    found: Vec<u32>,
    /// The joints near them, sorted as all are.
    near: Store,
    /// Which colours those have.
    colours: Vec<usize>,
    overflow: Vec<u32>,
}

impl Struck {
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
    }
}
