//! Things that move along with other things: a sword in a hand, a rider on a horse, a crate on a
//! cart. Something hangs on its parent in the level, or on a joint of the parent's figure, and
//! scripts can fasten it to something else or let it go.
//!
//! Who belongs together does not change by that: a sword from the ground stays a thing of its own
//! for saved games, other players and parts of a world that sleep. When whatever carries it is not
//! there, it waits where it is.

use std::collections::BTreeMap;
use std::sync::Arc;

use foundation::quat::Quat;
use foundation::transform::Transform;
use foundation::vec::Vec3;
use game_script::space::place;
use game_script::{CarryHost, EntityId, GameHost as _, NavHost as _};
use live_link::level_document::Collider;

use super::entities::{Entity, Seat, Tie};
use super::models::Rig;
use super::solid::could_fall;
use super::state::{Moment, STEP, World};

/// The figure that a joint belongs to, and which of its joints it is.
type Spot = (EntityId, usize, Arc<Rig>);

impl World {
    /// Whether an entity is carried, so that it has no body that falls or walks by itself.
    pub(super) fn is_carried(&self, id: EntityId) -> bool {
        self.entities.get(id).is_some_and(|entity| {
            let told = entity.tie().map(|tie| tie.to.is_some());
            told.unwrap_or_else(|| entity.components.parent_joint.is_some())
        })
    }

    /// Whether physics has nothing to do with an entity while it is carried.
    pub(super) fn is_lifted(&self, id: EntityId, collider: &Collider) -> bool {
        could_fall(collider.body) && self.is_carried(id)
    }

    /// The joint of this name in the figure of an entity: in its own model, or in one that hangs on
    /// it.
    pub(super) fn find_joint(&self, id: EntityId, joint: &str) -> Result<Spot, String> {
        let entity = self.known(id)?;
        let mut why = None;
        let below = self.entities.subtree(id);
        for part in std::iter::once(id).chain(below.into_iter().filter(|part| *part != id)) {
            let model = self.entities.get(part);
            let model = model.and_then(|entity| entity.components.model.as_ref());
            let Some(name) = model.map(|model| &model.asset) else {
                continue;
            };
            let Some(rig) = self.assets.model(name).and_then(|model| model.rig.as_ref()) else {
                continue;
            };
            match rig.joint(joint) {
                Ok(joint) => return Ok((part, joint, rig.clone())),
                Err(error) => {
                    why.get_or_insert_with(|| format!("model `{name}`: {error}"));
                }
            }
        }
        Err(why.unwrap_or_else(|| format!("`{}` has no model with joints", entity.name)))
    }

    /// Where a joint of a figure is after the last step, in the space of the figure.
    fn joint_now(&self, (figure, joint, rig): &Spot) -> Transform {
        match self.animations.get(figure) {
            Some(animation) => animation.joints().get(*joint),
            None => rig.at_rest().get(*joint),
        }
    }

    /// The figure that a joint of an entity belongs to, and where the joint is in the space of that.
    pub(super) fn place_of_joint(
        &self,
        id: EntityId,
        joint: &str,
    ) -> Result<(EntityId, Transform), String> {
        let spot = self.find_joint(id, joint)?;
        Ok((spot.0, self.joint_now(&spot)))
    }

    /// Things that are at the beginning of their level hang where it says.
    pub(super) fn hang_at_start(&mut self, ids: &[EntityId]) -> Result<(), (EntityId, String)> {
        for &id in ids {
            let Some(entity) = self.entities.get(id) else {
                continue;
            };
            let (Some(parent), Some(joint)) = (entity.parent, &entity.components.parent_joint)
            else {
                continue;
            };
            let local = entity.local();
            let spot = self.find_joint(parent, joint).map_err(|e| (id, e))?;
            let seat = Seat::new(spot.1, self.joint_now(&spot));
            self.entities.fasten(id, Some(spot.0), Some(seat), None);
            self.jump_next(id, local).map_err(|e| (id, e))?;
            self.grasp(id, 0.0);
        }
        Ok(())
    }

    /// Puts something next to what carries it, without the way between.
    fn jump_next(&mut self, id: EntityId, local: Transform) -> Result<(), String> {
        let old = self.known(id)?.world().translation;
        self.put(id, local, true)?;
        let new = self.known(id)?.world().translation;
        self.stream.moved(old, new);
        Ok(())
    }

    /// Lets an entity move along with something from now on, or with nothing. `None` is as the level
    /// has it. With `local` it goes to that place next to it, and without stays where it is.
    ///
    /// If the other one is not there, it waits.
    pub(super) fn tie(
        &mut self,
        id: EntityId,
        tie: Option<Tie>,
        local: Option<Transform>,
    ) -> Result<(), String> {
        let entity = self.known(id)?;
        let (name, parts) = (entity.name.clone(), &entity.components);
        if tie.as_ref().is_some_and(|tie| tie.to.is_some()) {
            if parts.vehicle.is_some() || parts.wheel.is_some() {
                return Err(format!(
                    "`{name}` belongs to a vehicle; nothing can carry that"
                ));
            }
            if self.bodies.is_broken(id) {
                return Err(format!("`{name}` is broken; nothing can carry its pieces"));
            }
            if self.is_limp(id) {
                return Err(format!("`{name}` is limp; it has to get up first"));
            }
        }
        // What it hangs on, and by which joint.
        let (to, joint) = match &tie {
            Some(tie) => (tie.to, tie.joint.clone()),
            None => (entity.parent, parts.parent_joint.clone()),
        };
        let there = to.filter(|to| self.exists(*to));
        let spot = match (there, &joint) {
            (Some(to), Some(joint)) => Some(self.find_joint(to, joint)?),
            _ => None,
        };
        let base = spot.as_ref().map(|(figure, ..)| *figure).or(there);
        if base.is_some_and(|base| self.entities.riders(id).contains(&base)) {
            return Err(format!("`{name}` carries it already"));
        }
        let seat = spot
            .as_ref()
            .map(|spot| Seat::new(spot.1, self.joint_now(spot)));
        self.entities.fasten(id, base, seat, tie);
        self.waiting.remove(&id);
        self.reaching.remove(&id);
        if let Some(to) = to.filter(|_| there.is_none()) {
            let local = local.unwrap_or(Transform::IDENTITY);
            self.waiting.insert(id, (to, local));
        } else if let Some(local) = local {
            self.jump_next(id, local)?;
        }
        self.lift_or_drop(id)?;
        self.note(id);
        Ok(())
    }

    /// Gives an entity a body, or takes it away, as it is carried or not.
    fn lift_or_drop(&mut self, id: EntityId) -> Result<(), String> {
        let Some(entity) = self.entities.get(id) else {
            return Ok(());
        };
        let Some(collider) = entity.components.collider.clone() else {
            return Ok(());
        };
        let at = entity.world();
        match (self.is_lifted(id, &collider), self.bodies.is_lifted(id)) {
            (true, false) => {
                self.stop_walking(id)?;
                self.bodies.lift(id);
                self.walk_removed(id);
            }
            (false, true) => {
                let collider = self.role(id, &collider);
                let assets = &self.assets;
                let mesh = |name: &str| assets.model(name).map(|model| &model.solid);
                self.bodies.drop(id, &collider, at, mesh)?;
                self.walk_added(&[id]);
                if self.solid.is_some() {
                    // There may be no ground under it yet.
                    self.stream.look_soon();
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Lets go of what hangs on entities that go, unless it goes with them.
    pub(super) fn drop_riders(&mut self, gone: &[EntityId]) {
        let riders = gone.iter().flat_map(|id| self.entities.carried_by(*id));
        let riders: Vec<EntityId> = riders.filter(|id| !gone.contains(id)).collect();
        for id in riders {
            let free = Some(Tie::default());
            if let Err(error) = self.tie(id, free, None) {
                self.complain(&error);
            }
        }
    }

    /// An entity, what hangs on it and what it carries. Nobody hits these with a ray of their own.
    pub(super) fn own_things(&self, id: EntityId) -> Vec<EntityId> {
        let mut own = self.entities.subtree(id);
        own.extend(self.entities.riders(id));
        own
    }

    /// The outermost entities of what moves along with something of a group and does not belong to
    /// it.
    pub(super) fn guests_of(&self, root: EntityId) -> Vec<EntityId> {
        let own = self.entities.subtree(root);
        let riders = own.iter().flat_map(|id| self.entities.carried_by(*id));
        let mut out: Vec<EntityId> = riders
            .filter(|id| !own.contains(id))
            .map(|id| self.entities.outermost(id))
            .collect();
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Fastens what waited for something that is here now.
    pub(super) fn carry_waiting(&mut self, here: &[EntityId]) {
        let ready = self.waiting.iter().filter(|(_, (to, _))| here.contains(to));
        let ready: Vec<_> = ready.map(|(id, (_, local))| (*id, *local)).collect();
        for (id, local) in ready {
            let tie = self
                .entities
                .get(id)
                .and_then(|entity| entity.tie().cloned());
            if let Err(error) = self.tie(id, tie, Some(local)) {
                self.complain(&error);
            }
            self.grasp(id, 0.0);
        }
    }

    /// Where the steps have an entity next to what carries it, also while it waits for that.
    pub(super) fn place_next_to(&self, id: EntityId) -> Option<Transform> {
        let waits = self.waiting.get(&id).map(|(_, local)| *local);
        waits.or_else(|| Some(self.entities.get(id)?.stepped()))
    }

    /// Where an entity is next to what carries it when it has got there.
    pub(super) fn place_at_last(&self, id: EntityId) -> Option<Transform> {
        let reach = self.reaching.get(&id).map(|reach| reach.to);
        reach.or_else(|| self.place_next_to(id))
    }

    /// Brings what was just picked up a step closer to its place.
    fn reach(&mut self) -> Result<(), String> {
        for (id, mut reach) in std::mem::take(&mut self.reaching) {
            // Scripts may have moved it since, and it may be gone.
            let now = self.entities.get(id).map(Entity::stepped);
            if now != Some(reach.now) {
                continue;
            }
            reach.since += STEP as f32;
            reach.now = reach.place();
            self.put(id, reach.now, false)?;
            // The others see it on its way, too.
            self.note(id);
            if reach.since < reach.seconds {
                self.reaching.insert(id, reach);
            }
        }
        Ok(())
    }

    /// How something hangs that a saved game or a server knows about. What it hangs on may be gone.
    pub(super) fn tie_as_told(&mut self, id: EntityId, tie: Option<&Tie>, local: Transform) {
        // What the hands do since then is told, too.
        self.release(id);
        if let Err(why) = self.tie(id, tie.cloned(), Some(local)) {
            // The model may be another one since. The game goes on.
            self.complain(&format!("entity {id} is let go: {why}"));
            if let Err(why) = self.tie(id, Some(Tie::default()), None) {
                self.complain(&format!("entity {id} cannot be there: {why}"));
            }
        }
    }

    /// What hangs on joints goes where these are after this step.
    pub(super) fn carry(&mut self) -> Result<(), String> {
        self.reach()?;
        self.carry_with(None)
    }

    /// The same for what hangs on one figure, or on any.
    pub(super) fn carry_with(&mut self, only: Option<EntityId>) -> Result<(), String> {
        let mut seated = self.entities.seated();
        seated.retain(|(_, figure, _)| only.is_none_or(|only| *figure == only));
        let mut changed = Vec::new();
        for group in seated.chunk_by(|a, b| a.1 == b.1) {
            let Some((_, figure, _)) = group.first().copied() else {
                continue;
            };
            // A figure without an animation does not move its joints.
            let Some(animation) = self.animations.get(&figure) else {
                continue;
            };
            let joints = animation.joints();
            let bodies = &self.bodies;
            let stays = |id: EntityId, entity: &Entity| bodies.goes_alone(id, entity);
            for (id, _, joint) in group {
                let pose = joints.get(*joint);
                self.entities.seat_at(*id, pose, stays, &mut changed);
            }
        }
        for id in changed {
            if let Some(at) = self.entities.get(id).map(Entity::world) {
                self.bodies.place(id, at)?;
            }
        }
        Ok(())
    }

    /// Notes how fast things were carried in the step that ends here, with all that scripts did.
    pub(super) fn note_pace(&mut self) {
        let entities = &self.entities;
        self.bodies.carry(|id| {
            let entity = entities.get(id)?;
            Some((entity.before(), entity.world()))
        });
    }

    /// Draws what hangs on joints exactly where this frame has them.
    pub(super) fn show_carried(&mut self, part: f32) {
        let seated = self.entities.seated();
        if seated.is_empty() {
            return;
        }
        let mut drawn = BTreeMap::new();
        for (id, figure, joint) in seated {
            let Some(animation) = self.animations.get(&figure) else {
                continue;
            };
            let joints = drawn
                .entry(figure)
                .or_insert_with(|| animation.drawn_joints(part));
            self.entities.show_seat(id, joints.get(joint), part);
        }
    }
}

/// The way of something from where it was to its place next to what carries it. All places are next
/// to that.
#[derive(Clone, Copy, Debug)]
pub struct Reach {
    from: Transform,
    to: Transform,
    /// Where it was put last.
    now: Transform,
    since: f32,
    seconds: f32,
}

impl Reach {
    fn place(&self) -> Transform {
        let part = (self.since / self.seconds).min(1.0);
        if part >= 1.0 {
            return self.to;
        }
        let part = part * part * (3.0 - 2.0 * part);
        Transform::new(
            self.from.translation.lerp(self.to.translation, part),
            self.from.rotation.slerp(self.to.rotation, part),
            self.to.scale,
        )
    }
}

impl CarryHost for World {
    fn attach(
        &mut self,
        entity: EntityId,
        to: EntityId,
        joint: Option<&str>,
        next: Option<(Vec3, Quat)>,
        seconds: f32,
    ) -> Result<(), String> {
        let known = self.known(entity)?;
        let (parent, start) = (known.parent, known.components.parent_joint.clone());
        self.known(to)?;
        if !self.party.side.server && !self.is_local(entity) {
            // The server says so soon.
            return Ok(());
        }
        let tie = Tie {
            to: Some(to),
            joint: joint.map(str::to_owned),
        };
        if self.carrier(entity) != Some(to) {
            self.release(entity);
        }
        // Back in its place there is nothing to say about it.
        let usual = parent == Some(to) && start == tie.joint && start.is_some();
        self.tie(entity, (!usual).then_some(tie), None)?;
        if let Some((position, rotation)) = next {
            let from = self.known(entity)?.local();
            let to = Transform::new(position, rotation, from.scale);
            // What waits is not here, so nobody sees it get there.
            if seconds > 0.0 && !self.waiting.contains_key(&entity) {
                let reach = Reach {
                    from,
                    to,
                    now: from,
                    since: 0.0,
                    seconds,
                };
                self.reaching.insert(entity, reach);
            } else {
                self.jump_next(entity, to)?;
            }
        }
        self.grasp(entity, seconds);
        Ok(())
    }

    fn detach(&mut self, entity: EntityId) -> Result<(), String> {
        let known = self.known(entity)?;
        let hangs = known.base().is_some() || self.waiting.contains_key(&entity);
        if !hangs || (!self.party.side.server && !self.is_local(entity)) {
            return Ok(());
        }
        self.release(entity);
        self.tie(entity, Some(Tie::default()), None)
    }

    fn carrier(&self, entity: EntityId) -> Option<EntityId> {
        let known = self.entities.get(entity)?;
        match known.tie() {
            Some(tie) => tie.to,
            None => known.parent,
        }
    }

    fn joint_place(&self, entity: EntityId, joint: &str) -> Result<Transform, String> {
        let spot = self.find_joint(entity, joint)?;
        let figure = self.known(spot.0)?;
        Ok(match self.moment {
            Moment::Step => place(figure.world(), self.joint_now(&spot)),
            Moment::Frame(part) => {
                let joint = match self.animations.get(&spot.0) {
                    Some(animation) => animation.drawn_joints(part).get(spot.1),
                    None => self.joint_now(&spot),
                };
                place(figure.drawn(part), joint)
            }
        })
    }
}

/// How fast something goes that was carried from one place to another in a step: metres and radians
/// per second.
pub(super) fn pace(before: Transform, now: Transform) -> (Vec3, Vec3) {
    let per_second = 1.0 / STEP as f32;
    let turn = (now.rotation * before.rotation.conjugate()).normalize();
    // The short way round.
    let side = if turn.w < 0.0 { -1.0 } else { 1.0 };
    let axis = Vec3::new(turn.x, turn.y, turn.z) * side;
    let length = axis.length();
    let spin = if length > 1e-6 {
        axis * (2.0 * length.atan2(turn.w * side) / length * per_second)
    } else {
        Vec3::ZERO
    };
    ((now.translation - before.translation) * per_second, spin)
}
