//! Hands on what somebody carries. A thing says in the level where hands go, and those of whoever
//! takes it follow by goals like those of `entity:reach`. So they come back by themselves after a
//! fall, and other players and saved games know about them.

use foundation::quat::Quat;
use foundation::vec::Vec3;
use game_script::{CarryHost as _, EntityId, GameHost as _, Goal, How, Mark};
use live_link::level_document::{Grip, Grips};

use super::state::World;

/// Seconds in which hands let go, and in which they take what they have besides.
const LET_GO: f32 = 0.25;
/// The way that figures face.
const FRONT: Vec3 = Vec3::new(0.0, 0.0, -1.0);

impl World {
    /// Who carries a thing, if this computer decides about it.
    fn holder(&self, thing: EntityId) -> Option<EntityId> {
        let here = self.party.side.server || self.is_local(thing);
        let holder = self.carrier(thing).filter(|_| self.is_carried(thing))?;
        (here && self.entities.get(holder).is_some()).then_some(holder)
    }

    fn grips(&self, thing: EntityId) -> Grips {
        let Some(known) = self.entities.get(thing) else {
            return Grips::default();
        };
        let mut grips = known.components.grips.clone().unwrap_or_default();
        let hangs = match known.tie() {
            Some(tie) => tie.joint.as_ref(),
            None => known.components.parent_joint.as_ref(),
        };
        // A joint cannot go after what hangs on it.
        if let Some(joint) = hangs {
            grips.remove(joint);
        }
        grips
    }

    /// The hands of whoever carries a thing go to its grips within some seconds.
    pub(super) fn grasp(&mut self, thing: EntityId, seconds: f32) {
        let Some(holder) = self.holder(thing) else {
            return;
        };
        for (joint, grip) in self.grips(thing) {
            self.hold(holder, joint, (thing, grip), seconds);
        }
    }

    fn hold(
        &mut self,
        holder: EntityId,
        joint: String,
        (thing, grip): (EntityId, Grip),
        seconds: f32,
    ) {
        let figure = self.find_joint(holder, &joint);
        let figure = figure.ok().and_then(|spot| self.entities.get(spot.0));
        let (Some(figure), Some(known)) = (figure, self.entities.get(holder)) else {
            // Such a figure has no such hand.
            return;
        };
        let front = known.world().rotation.rotate_vec(FRONT);
        let front = figure.world().rotation.conjugate().rotate_vec(front);
        let turn = grip.degrees.map(|degrees| {
            let [x, y, z] = degrees.map(f32::to_radians);
            Quat::from_euler_xyz(x, y, z)
        });
        let at_once = seconds <= 0.0;
        let goal = Goal {
            how: How::Reach { joint, turn },
            mark: Mark::Thing {
                entity: thing,
                joint: None,
                at: Vec3::from_array(grip.at),
            },
            front,
            seconds: if at_once { LET_GO } else { seconds },
        };
        // The computer of whoever moves the figure waits for the server to say so.
        let steering = std::mem::replace(&mut self.party.steering, false);
        self.goal_as_told(holder, goal, at_once, true);
        self.party.steering = steering;
    }

    /// Hands let go of a thing, before it is gone or somebody else has it. They take what they have
    /// besides.
    pub(super) fn release(&mut self, thing: EntityId) {
        let Some(holder) = self.holder(thing) else {
            return;
        };
        for joint in self.grips(thing).into_keys() {
            let Ok((figure, ..)) = self.find_joint(holder, &joint) else {
                continue;
            };
            let turn = None;
            let key = How::Reach {
                joint: joint.clone(),
                turn,
            }
            .key();
            let marks = self.animations.get(&figure);
            let marks = marks.map(|animation| animation.followers().marks(false));
            let holds = marks.into_iter().flatten().any(|(known, mark)| {
                known == key && matches!(mark, Mark::Thing { entity, .. } if entity == thing)
            });
            if !holds {
                // A script gave the hand something else to do.
                continue;
            }
            match self.other_grip(holder, thing, &joint) {
                Some(other) => self.hold(holder, joint, other, LET_GO),
                None => self.end_goal_as_told(figure, &key),
            }
        }
    }

    /// Something else that somebody carries and that has a grip for this joint.
    fn other_grip(
        &self,
        holder: EntityId,
        thing: EntityId,
        joint: &str,
    ) -> Option<(EntityId, Grip)> {
        let parts = self.entities.subtree(holder);
        let things = parts
            .iter()
            .flat_map(|part| self.entities.carried_by(*part));
        let grips = things
            .filter(|other| *other != thing && self.holder(*other) == Some(holder))
            .filter_map(|other| Some((other, *self.grips(other).get(joint)?)));
        grips.max_by_key(|(other, _)| *other)
    }
}
