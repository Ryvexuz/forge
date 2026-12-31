//! What hangs on something by joints when that is put somewhere else at once.
//!
//! Joints pull their ends together by pushing, and what is pushed over metres in a moment turns meanwhile
//! and keeps some of the push: a lamp whose holder jumped by three metres circled for ever. So whatever
//! hangs on what jumped goes along first, without any push, and the joints find their ends together.

use super::*;
use crate::joint::JointKind;
use crate::math::quat_between;
use crate::tuning::{CLOSING_TIME, JUMP_SPEED, JUMP_SPIN, JUMP_WAY, SLOP};

/// What hangs together by joints, without what cannot be pushed.
struct Group {
    members: Vec<u32>,
    /// What holds it but cannot be pushed. [`NONE`] is the world.
    holders: Vec<u32>,
}

impl World {
    /// Puts what hangs on those that jumped where it belongs.
    pub(super) fn follow(&mut self) {
        if self.jumped.is_empty() {
            return;
        }
        let mut jumped = std::mem::take(&mut self.jumped);
        jumped.retain(|&id| self.body(id).is_some());
        let mut seen = vec![false; self.bodies.len()];
        for id in &jumped {
            for start in self.hanging_on(id.index) {
                if seen[start as usize] {
                    continue;
                }
                let group = self.group_of(start);
                for &member in &group.members {
                    seen[member as usize] = true;
                    for &joint in &self.bodies[member as usize].joints {
                        self.joints[joint as usize].torn = true;
                        self.torn.push((joint, CLOSING_TIME));
                    }
                }
                let from = match group.holders.len() {
                    0 => {
                        let all = jumped.iter().map(|id| id.index);
                        all.filter(|b| group.members.contains(b)).collect()
                    }
                    1 => group.holders,
                    // It cannot go along with one and stay with the other.
                    _ => {
                        self.spread(&group.members);
                        continue;
                    }
                };
                self.close_from(from, &group.members);
            }
        }
        jumped.clear();
        self.jumped = jumped;
    }

    /// Joints whose ends found together are as any other from now on.
    pub(super) fn close_torn(&mut self, dt: f32) {
        let (joints, bodies) = (&mut self.joints, &self.bodies);
        self.torn.retain_mut(|(joint, time)| {
            let joint = &mut joints[*joint as usize];
            let ends = [0, 1].map(|i| {
                let body = bodies.get(joint.bodies[i] as usize);
                body.map_or(Pose::IDENTITY, |b| b.pose)
                    .then(&joint.frames[i])
            });
            let open = joint.kind.open(ends[1].at - ends[0].at, ends[0].turn);
            *time -= dt;
            joint.torn = open.length() > 2.0 * SLOP && *time > 0.0;
            joint.torn
        });
    }

    /// The body, or what hangs on it if it cannot be pushed.
    fn hanging_on(&self, index: u32) -> Vec<u32> {
        if self.bodies[index as usize].kind == Kind::Dynamic {
            return vec![index];
        }
        let others = self.held_by(index).map(|(_, other)| other);
        others.filter(|&other| self.is_dynamic(other)).collect()
    }

    fn is_dynamic(&self, index: u32) -> bool {
        let body = self.bodies.get(index as usize);
        body.is_some_and(|body| body.kind == Kind::Dynamic)
    }

    /// The joints of a body that hold it to something, and to what.
    fn held_by(&self, index: u32) -> impl Iterator<Item = (u32, u32)> {
        let joints = self.bodies[index as usize].joints.iter();
        joints.filter_map(move |&joint| {
            let one = &self.joints[joint as usize];
            let other = one.bodies[usize::from(one.bodies[0] == index)];
            one.kind.holds().then_some((joint, other))
        })
    }

    fn group_of(&self, start: u32) -> Group {
        let (mut members, mut holders) = (vec![start], Vec::new());
        let mut seen = vec![false; self.bodies.len()];
        seen[start as usize] = true;
        let mut at = 0;
        while at < members.len() {
            for (_, other) in self.held_by(members[at]) {
                if !self.is_dynamic(other) {
                    if !holders.contains(&other) {
                        holders.push(other);
                    }
                } else if !seen[other as usize] {
                    seen[other as usize] = true;
                    members.push(other);
                }
            }
            at += 1;
        }
        Group { members, holders }
    }

    /// Goes along the joints from those that stay where they are, and puts each body where its joint to
    /// the one before is closed.
    fn close_from(&mut self, from: Vec<u32>, members: &[u32]) {
        let mut waits = vec![false; self.bodies.len()];
        let stays = |body: &&u32| !from.contains(body);
        for &member in members.iter().filter(stays) {
            waits[member as usize] = true;
        }
        let mut placed = from;
        let mut at = 0;
        while at < placed.len() {
            let one = placed[at];
            at += 1;
            let ends: Vec<(u32, u32)> = if one == NONE {
                let of = |&member: &u32| {
                    self.held_by(member)
                        .map(move |(j, other)| (j, other, member))
                };
                let to_world = members
                    .iter()
                    .flat_map(of)
                    .filter(|&(_, other, _)| other == NONE);
                to_world.map(|(joint, _, member)| (joint, member)).collect()
            } else {
                self.held_by(one).collect()
            };
            for (joint, other) in ends {
                if self.is_dynamic(other) && waits[other as usize] {
                    waits[other as usize] = false;
                    self.close(joint, other);
                    placed.push(other);
                }
            }
        }
    }

    /// Closes a joint by moving one of its two, if it is open further than a push should close it.
    fn close(&mut self, joint: u32, moving: u32) {
        let joint = &self.joints[joint as usize];
        let side = usize::from(joint.bodies[1] == moving);
        let pose_of = |body: u32| {
            let body = self.bodies.get(body as usize);
            body.map_or(Pose::IDENTITY, |body| body.pose)
        };
        let mut poses = joint.bodies.map(pose_of);
        let frames = [0, 1].map(|i| poses[i].then(&joint.frames[i]));
        // What cannot turn against the other turns along with it.
        let (own, others) = (frames[side].turn, frames[1 - side].turn);
        let turn = match &joint.kind {
            JointKind::Fixed(fixed) if fixed.angular_hertz == 0.0 => others * own.conjugate(),
            JointKind::Slider(_) => others * own.conjugate(),
            JointKind::Hinge(_) => {
                quat_between(own.rotate_vec(Vec3::X), others.rotate_vec(Vec3::X))
            }
            _ => Quat::IDENTITY,
        };
        // Half the angle has this cosine.
        let turns = turn.w.abs() < 0.99;
        if turns {
            poses[side].turn = (turn * poses[side].turn).normalize();
        }
        let ends = [0, 1].map(|i| poses[i].then(&joint.frames[i]));
        let open = joint.kind.open(ends[1].at - ends[0].at, ends[0].turn);
        let arm = (joint.frames[side].at - self.bodies[moving as usize].local_centre).length();
        if turns || open.length() > JUMP_WAY.min(0.1 * arm.max(SLOP)) {
            poses[side].at += if side == 1 { -open } else { open };
            self.set_down(moving, poses[side]);
        }
    }

    /// Puts those that several hold, such as the planks of a bridge, evenly between them.
    fn spread(&mut self, members: &[u32]) {
        let mut joints = Vec::new();
        for &member in members {
            for (joint, other) in self.held_by(member) {
                let both = self.is_dynamic(other);
                if !both || self.joints[joint as usize].bodies[0] == member {
                    joints.push((joint, both));
                }
            }
        }
        let mut shifts = vec![Vec3::ZERO; self.bodies.len()];
        let mut far = false;
        // A gap in the middle of twenty is closed to a tenth after about so many.
        for _ in 0..200 {
            let mut most = 0.0f32;
            for &(index, both) in &joints {
                let joint = &self.joints[index as usize];
                let end = |i: usize| {
                    let body = joint.bodies[i] as usize;
                    let shift = shifts.get(body).copied().unwrap_or(Vec3::ZERO);
                    let pose = self.bodies.get(body).map_or(Pose::IDENTITY, |b| b.pose);
                    let end = pose.then(&joint.frames[i]);
                    (end.at + shift, end.turn)
                };
                let ((a, turn), (b, _)) = (end(0), end(1));
                let open = joint.kind.open(b - a, turn);
                most = most.max(open.length());
                let share = if both { 0.5 } else { 1.0 };
                for (body, by) in joint.bodies.into_iter().zip([open, -open]) {
                    if self.is_dynamic(body) {
                        shifts[body as usize] += by * share;
                    }
                }
            }
            far |= most > JUMP_WAY;
            if !far || most < SLOP {
                break;
            }
        }
        for &member in members {
            let shift = shifts[member as usize];
            if far && shift != Vec3::ZERO {
                let mut pose = self.bodies[member as usize].pose;
                pose.at += shift;
                self.set_down(member, pose);
            }
        }
    }

    /// Whether a carried body goes too far in one step to take along what hangs on it by pushing.
    pub(super) fn jumps(&self, index: u32, velocity: Vec3, spin: Vec3) -> bool {
        let body = &self.bodies[index as usize];
        let change = (velocity - body.velocity).length();
        let turns = (spin - body.spin).length() > JUMP_SPIN;
        if body.joints.is_empty() || change <= JUMP_SPEED && !turns {
            return false;
        }
        let held_twice = |start: &u32| self.group_of(*start).holders.len() > 1;
        let hanging = self.hanging_on(index);
        if turns || change > self.config.most_speed {
            return !hanging.is_empty();
        }
        hanging.iter().any(held_twice)
    }

    /// Nothing starts or stops this suddenly. What hangs on a body that seems to does so as well, instead of
    /// being struck by its joint and struck again a step later.
    pub(super) fn jerk(&mut self, index: u32, velocity: Vec3) {
        let change = velocity - self.bodies[index as usize].velocity;
        if change.length() <= JUMP_SPEED || self.bodies[index as usize].joints.is_empty() {
            return;
        }
        let mut seen = vec![false; self.bodies.len()];
        for start in self.hanging_on(index) {
            if seen[start as usize] {
                continue;
            }
            let group = self.group_of(start);
            for &member in &group.members {
                seen[member as usize] = true;
                if group.holders.len() == 1 {
                    self.bodies[member as usize].velocity += change;
                }
            }
        }
    }
}
