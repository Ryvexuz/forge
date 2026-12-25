//! The entities of a running level: who hangs on whom, and where everything is.
//!
//! World transforms are kept up to date whenever something moves, so reading one is a lookup. Each
//! entity also remembers where it was one step ago, which is what frames between two steps need.

use std::collections::{BTreeMap, BTreeSet};

use foundation::quat::Quat;
use foundation::transform::Transform;
use foundation::vec::Vec3;
use game_script::space::{place, unplace};
use game_script::{EntityId, ScriptValue};
use live_link::level_document::{Components, ResolvedEntity};

/// The part of a slide that is left after a step: half of it is gone after four.
const SLIDE_KEPT: f32 = 0.84;
/// Too little to be seen, in metres.
const SLIDE_END: f32 = 0.001;

#[derive(Clone, Debug)]
pub struct Entity {
    pub name: String,
    pub parent: Option<EntityId>,
    children: BTreeSet<EntityId>,
    /// Relative to the parent.
    local: Transform,
    world: Transform,
    /// World transform after the step before.
    before: Transform,
    /// Whether `before` may differ from `world`.
    moved: bool,
    /// Placed by a frame rather than a step, so it depends on how fast frames are drawn.
    by_frame: bool,
    /// Next to the parent after the last step, if a frame has changed that since.
    stepped: Option<Transform>,
    /// Next to the parent, when it came into being.
    start: Transform,
    /// Where it is drawn away from where it is, after the step before and now. A correction by the
    /// server fades out like this.
    slide: [Vec3; 2],
    /// A wheel has rolled about this axis of its own by so many radians, after the step before and
    /// now. That is for its model only.
    pub(super) roll: Option<(Vec3, [f32; 2])>,
    pub components: Components,
    pub properties: BTreeMap<String, ScriptValue>,
}

impl Entity {
    pub fn world(&self) -> Transform {
        self.world
    }

    /// Next to the parent.
    pub fn local(&self) -> Transform {
        self.local
    }

    /// Next to the parent, as the level or prefab has it.
    pub fn start(&self) -> Transform {
        self.start
    }

    pub fn set_start(&mut self, start: Transform) {
        self.start = start;
    }

    /// Where it was one step ago.
    pub fn before(&self) -> Transform {
        self.before
    }

    /// Next to the parent, without what frames did to it.
    pub fn stepped(&self) -> Transform {
        self.stepped.unwrap_or(self.local)
    }

    pub fn placed_by_frame(&self) -> bool {
        self.by_frame
    }

    /// Where to show it, `part` of the way from the last step to this one.
    pub fn drawn(&self, part: f32) -> Transform {
        let slide = self.slide[0].lerp(self.slide[1], part);
        if !self.moved {
            let at = self.world;
            return Transform::new(at.translation + slide, at.rotation, at.scale);
        }
        let (from, to) = (self.before, self.world);
        Transform::new(
            from.translation.lerp(to.translation, part) + slide,
            from.rotation.slerp(to.rotation, part),
            from.scale.lerp(to.scale, part),
        )
    }
}

impl Entity {
    /// How far it has rolled, in radians, if it is a wheel.
    pub fn rolled(&self) -> Option<f32> {
        self.roll.map(|(_, [_, now])| now)
    }

    /// Where to show its model: where it is [drawn](Self::drawn), and rolled if it is a wheel.
    pub fn drawn_model(&self, part: f32) -> Transform {
        let mut at = self.drawn(part);
        if let Some((axis, [before, now])) = self.roll {
            let rolled = before + (now - before) * part;
            let rolled = Quat::from_axis_angle(axis, rolled.rem_euclid(std::f32::consts::TAU));
            at.rotation = (at.rotation * rolled).normalize();
        }
        at
    }
}

#[derive(Debug, Default)]
pub struct Entities {
    all: BTreeMap<EntityId, Entity>,
    names: BTreeMap<String, BTreeSet<EntityId>>,
    tags: BTreeMap<String, BTreeSet<EntityId>>,
    cameras: BTreeSet<EntityId>,
    moved: Vec<EntityId>,
    sliding: BTreeSet<EntityId>,
}

impl Entities {
    pub fn get(&self, id: EntityId) -> Option<&Entity> {
        self.all.get(&id)
    }

    pub fn get_mut(&mut self, id: EntityId) -> Option<&mut Entity> {
        self.all.get_mut(&id)
    }

    /// In ascending id order.
    pub fn iter(&self) -> impl Iterator<Item = (EntityId, &Entity)> {
        self.all.iter().map(|(id, entity)| (*id, entity))
    }

    pub fn len(&self) -> usize {
        self.all.len()
    }

    pub fn is_empty(&self) -> bool {
        self.all.is_empty()
    }

    pub fn first_named(&self, name: &str) -> Option<EntityId> {
        self.names.get(name)?.first().copied()
    }

    pub fn tagged(&self, tag: &str) -> impl Iterator<Item = EntityId> {
        self.tags.get(tag).into_iter().flatten().copied()
    }

    /// The camera that is marked active, else the first one.
    pub fn camera(&self) -> Option<&Entity> {
        let mut all = self.cameras.iter().filter_map(|id| self.all.get(id));
        let first = all.clone().next();
        let active = |entity: &&Entity| {
            let camera = entity.components.camera.as_ref();
            camera.is_some_and(|camera| camera.active)
        };
        all.find(active).or(first)
    }

    /// Adds a group in which parents may come after their children.
    pub fn add(&mut self, group: Vec<ResolvedEntity>) {
        let ids: BTreeSet<EntityId> = group.iter().map(|entity| entity.id).collect();
        let mut roots = Vec::new();
        for entity in group {
            let ResolvedEntity {
                id, name, parent, ..
            } = entity;
            if parent.is_none_or(|parent| !ids.contains(&parent)) {
                roots.push(id);
            }
            self.names.entry(name.clone()).or_default().insert(id);
            for tag in &entity.components.tags {
                self.tags.entry(tag.clone()).or_default().insert(id);
            }
            if entity.components.camera.is_some() {
                self.cameras.insert(id);
            }
            let properties = entity.components.properties.iter();
            let properties = properties.map(|(k, v)| (k.clone(), v.into())).collect();
            // Children that came first have already made themselves known.
            let children = self.all.remove(&id).map(|early| early.children);
            self.all.insert(
                id,
                Entity {
                    name,
                    parent,
                    children: children.unwrap_or_default(),
                    local: entity.transform,
                    world: entity.transform,
                    before: entity.transform,
                    moved: false,
                    by_frame: false,
                    stepped: None,
                    start: entity.transform,
                    slide: [Vec3::ZERO; 2],
                    roll: None,
                    components: entity.components,
                    properties,
                },
            );
            if let Some(parent) = parent {
                self.child_set(parent).insert(id);
            }
        }
        for root in roots {
            self.settle(root);
        }
    }

    /// The children of `id`, which is made a placeholder until its own turn comes in [`Self::add`].
    fn child_set(&mut self, id: EntityId) -> &mut BTreeSet<EntityId> {
        let entity = self.all.entry(id).or_insert_with(|| Entity {
            name: String::new(),
            parent: None,
            children: BTreeSet::new(),
            local: Transform::IDENTITY,
            world: Transform::IDENTITY,
            before: Transform::IDENTITY,
            moved: false,
            by_frame: false,
            stepped: None,
            start: Transform::IDENTITY,
            slide: [Vec3::ZERO; 2],
            roll: None,
            components: Components::default(),
            properties: BTreeMap::new(),
        });
        &mut entity.children
    }

    /// Works out the world transforms of new entities.
    fn settle(&mut self, root: EntityId) {
        let mut open = vec![root];
        while let Some(id) = open.pop() {
            let parent = self.all.get(&id).and_then(|entity| entity.parent);
            let parent = parent
                .and_then(|parent| self.all.get(&parent))
                .map(Entity::world);
            if let Some(entity) = self.all.get_mut(&id) {
                entity.world = parent.map_or(entity.local, |parent| place(parent, entity.local));
                entity.before = entity.world;
                open.extend(&entity.children);
            }
        }
    }

    /// `id` and everything below it, in ascending order.
    pub fn subtree(&self, id: EntityId) -> Vec<EntityId> {
        let mut found = vec![id];
        let mut next = 0;
        while let Some(at) = found.get(next).copied() {
            found.extend(self.all.get(&at).into_iter().flat_map(|e| &e.children));
            next += 1;
        }
        found.sort_unstable();
        found
    }

    /// Removes an entity and everything below it, and returns their ids.
    pub fn remove(&mut self, id: EntityId) -> Vec<EntityId> {
        if let Some(parent) = self.all.get(&id).and_then(|entity| entity.parent)
            && let Some(parent) = self.all.get_mut(&parent)
        {
            parent.children.remove(&id);
        }
        let gone = self.subtree(id);
        for id in &gone {
            let Some(entity) = self.all.remove(id) else {
                continue;
            };
            self.cameras.remove(id);
            forget(&mut self.names, &entity.name, *id);
            for tag in &entity.components.tags {
                forget(&mut self.tags, tag, *id);
            }
        }
        gone
    }

    /// What a step moved so far, in no order. Things are there once.
    pub fn moved(&self) -> impl Iterator<Item = (EntityId, &Entity)> {
        let ids = self.moved.iter();
        ids.filter_map(|id| Some((*id, self.all.get(id)?)))
    }

    /// Something and what hangs on it did not come here, but is here from now on.
    pub fn arrive(&mut self, id: EntityId) {
        for id in self.subtree(id) {
            if let Some(entity) = self.all.get_mut(&id) {
                entity.before = entity.world;
                entity.slide = [Vec3::ZERO; 2];
            }
        }
    }

    /// Draws something and what hangs on it this far from where it is, and less with every step.
    pub fn slide(&mut self, id: EntityId, by: Vec3) {
        for id in self.subtree(id) {
            if let Some(entity) = self.all.get_mut(&id) {
                entity.slide = [by; 2];
                self.sliding.insert(id);
            }
        }
    }

    /// Everything counts as having arrived where it is.
    pub fn begin_step(&mut self) {
        let all = &mut self.all;
        self.sliding.retain(|id| {
            let Some(entity) = all.get_mut(id) else {
                return false;
            };
            let now = entity.slide[1];
            let next = if now.length() < SLIDE_END {
                Vec3::ZERO
            } else {
                now * SLIDE_KEPT
            };
            entity.slide = [now, next];
            now != Vec3::ZERO
        });
        for id in self.moved.drain(..) {
            if let Some(entity) = self.all.get_mut(&id) {
                entity.before = entity.world;
                entity.moved = false;
            }
        }
    }

    /// Moves an entity to `world`, taking along what hangs on it, and lists all that moved.
    /// Children for which `stays` is true keep their place in the world.
    pub fn place(
        &mut self,
        id: EntityId,
        world: Transform,
        stays: impl Fn(&Entity) -> bool,
        changed: &mut Vec<EntityId>,
    ) {
        let parent = self.all.get(&id).and_then(|entity| entity.parent);
        let parent = parent
            .and_then(|parent| self.all.get(&parent))
            .map(Entity::world);
        let Some(entity) = self.all.get_mut(&id) else {
            return;
        };
        entity.local = parent.map_or(world, |parent| unplace(parent, world));
        entity.stepped = None;
        let mut open = vec![(id, world)];
        while let Some((id, world)) = open.pop() {
            let Some(entity) = self.all.get_mut(&id) else {
                continue;
            };
            entity.world = world;
            entity.by_frame = entity.stepped.is_some();
            if !entity.moved {
                entity.moved = true;
                self.moved.push(id);
            }
            changed.push(id);
            for child in entity.children.clone() {
                let Some(entity) = self.all.get_mut(&child) else {
                    continue;
                };
                if stays(entity) {
                    entity.local = unplace(world, entity.world);
                    entity.stepped = None;
                } else {
                    open.push((child, place(world, entity.local)));
                }
            }
        }
    }

    /// Like [`Self::place`], next to its parent.
    pub fn place_next_to_parent(
        &mut self,
        id: EntityId,
        local: Transform,
        changed: &mut Vec<EntityId>,
    ) {
        let parent = self.all.get(&id).and_then(|entity| entity.parent);
        let parent = parent.and_then(|parent| self.all.get(&parent));
        let world = parent.map_or(local, |parent| place(parent.world, local));
        self.place(id, world, |_| false, changed);
        // Exactly, and not by way of the place in the world.
        if let Some(entity) = self.all.get_mut(&id) {
            entity.local = local;
        }
    }

    /// What hangs right on an entity, in ascending order.
    pub fn children(&self, id: EntityId) -> impl Iterator<Item = EntityId> + use<'_> {
        let entity = self.all.get(&id);
        entity.into_iter().flat_map(|e| e.children.iter().copied())
    }

    /// The outermost entity that this one hangs on, or itself.
    pub fn outermost(&self, id: EntityId) -> EntityId {
        let above = |id: &EntityId| self.all.get(id).and_then(|entity| entity.parent);
        std::iter::successors(Some(id), above).last().unwrap_or(id)
    }

    /// Makes an entity appear at `target` in the frame `part` of the way between two steps, for
    /// scripts that move things while drawing. It keeps its place next to its parent afterwards.
    ///
    /// Only the difference to where it was drawn counts, and it is added to where the last two
    /// steps put it. So whatever moves it in the steps goes on, and something turned by frames
    /// still walks.
    pub fn place_drawn(&mut self, id: EntityId, target: Transform, part: f32) {
        let parent = self.all.get(&id).and_then(|entity| entity.parent);
        let parent = parent.and_then(|parent| self.all.get(&parent));
        let ends = parent.map(|parent| (parent.before, parent.world, parent.drawn(part)));
        let Some(entity) = self.all.get_mut(&id) else {
            return;
        };
        let drawn = entity.drawn(part);
        entity.stepped.get_or_insert(entity.local);
        let (before, world);
        if let Some((parent_before, parent_world, shown)) = ends {
            let (from, to) = (unplace(shown, drawn), unplace(shown, target));
            let change = |at| changed_by(at, from, to);
            entity.local = change(entity.local);
            before = place(parent_before, change(unplace(parent_before, entity.before)));
            world = place(parent_world, entity.local);
        } else {
            before = changed_by(entity.before, drawn, target);
            world = changed_by(entity.world, drawn, target);
            entity.local = world;
        }
        let mut open = vec![(id, before, world)];
        while let Some((id, before, world)) = open.pop() {
            let Some(entity) = self.all.get_mut(&id) else {
                continue;
            };
            let old = entity.before;
            entity.before = before;
            entity.world = world;
            entity.by_frame = true;
            if !entity.moved {
                entity.moved = true;
                self.moved.push(id);
            }
            for child in entity.children.clone() {
                if let Some(child_entity) = self.all.get(&child) {
                    let was = unplace(old, child_entity.before);
                    let now = place(world, child_entity.local);
                    open.push((child, place(before, was), now));
                }
            }
        }
    }
}

/// `at` after the same change that makes `to` out of `from`. What did not change stays exactly.
fn changed_by(at: Transform, from: Transform, to: Transform) -> Transform {
    let mut out = at;
    if to.translation != from.translation {
        out.translation = if at.translation == from.translation {
            to.translation
        } else {
            at.translation + (to.translation - from.translation)
        };
    }
    if to.rotation != from.rotation {
        out.rotation = if at.rotation == from.rotation {
            to.rotation
        } else {
            (to.rotation * from.rotation.conjugate() * at.rotation).normalize()
        };
    }
    if to.scale != from.scale {
        let factor = |at: f32, from: f32, to: f32| match from {
            0.0 => to,
            _ => at * to / from,
        };
        out.scale = Vec3::new(
            factor(at.scale.x, from.scale.x, to.scale.x),
            factor(at.scale.y, from.scale.y, to.scale.y),
            factor(at.scale.z, from.scale.z, to.scale.z),
        );
    }
    out
}

fn forget(index: &mut BTreeMap<String, BTreeSet<EntityId>>, key: &str, id: EntityId) {
    if let Some(ids) = index.get_mut(key) {
        ids.remove(&id);
        if ids.is_empty() {
            index.remove(key);
        }
    }
}

#[cfg(test)]
mod tests {
    use foundation::quat::Quat;

    use super::*;

    fn entity(id: EntityId, parent: Option<EntityId>, position: [f32; 3]) -> ResolvedEntity {
        let mut components = Components::default();
        components.tags.insert("thing".into());
        ResolvedEntity {
            id,
            name: format!("e{id}"),
            parent,
            transform: Transform::new(Vec3::from_array(position), Quat::IDENTITY, Vec3::ONE),
            components,
            prefab: None,
        }
    }

    fn moved_to(position: Vec3) -> Transform {
        Transform::new(position, Quat::IDENTITY, Vec3::ONE)
    }

    /// 3 hangs on 5, which hangs on 1, so parents come both before and after their children.
    fn family() -> Entities {
        let mut all = Entities::default();
        all.add(vec![
            entity(1, None, [1.0, 0.0, 0.0]),
            entity(3, Some(5), [0.0, 0.0, 1.0]),
            entity(5, Some(1), [0.0, 1.0, 0.0]),
            entity(6, None, [9.0, 0.0, 0.0]),
        ]);
        all
    }

    fn at(all: &Entities, id: EntityId) -> [f32; 3] {
        all.get(id).unwrap().world().translation.to_array()
    }

    #[test]
    fn children_follow_and_disappear_with_their_parent() {
        let mut all = family();
        assert_eq!(at(&all, 3), [1.0, 1.0, 1.0]);
        assert_eq!(all.subtree(1), [1, 3, 5]);

        let turned = Transform::new(
            Vec3::new(2.0, 0.0, 0.0),
            Quat::from_axis_angle(Vec3::Y, std::f32::consts::FRAC_PI_2),
            Vec3::ONE * 2.0,
        );
        let mut changed = Vec::new();
        all.place(1, turned, |_| false, &mut changed);
        changed.sort_unstable();
        assert_eq!(changed, [1, 3, 5]);
        let end = all.get(3).unwrap().world();
        assert!(
            end.translation.approx_eq(Vec3::new(4.0, 2.0, 0.0), 1e-5),
            "{end:?}"
        );
        assert!(end.scale.approx_eq(Vec3::ONE * 2.0, 1e-6));

        // Moving a child leaves the parent alone and is remembered relative to it.
        let away = moved_to(Vec3::new(7.0, 7.0, 7.0));
        all.place(3, away, |_| false, &mut changed);
        assert!(all.get(3).unwrap().world().approx_eq(away, 1e-5));
        all.place(1, Transform::IDENTITY, |_| false, &mut changed);
        all.place(1, turned, |_| false, &mut changed);
        assert!(all.get(3).unwrap().world().approx_eq(away, 1e-4));

        assert_eq!(all.remove(5), [3, 5]);
        assert_eq!(all.subtree(1), [1]);
        assert_eq!(all.first_named("e5"), None);
        assert_eq!(all.tagged("thing").collect::<Vec<_>>(), [1, 6]);
    }

    #[test]
    fn a_child_that_stays_keeps_its_place_in_the_world() {
        let mut all = family();
        let mut changed = Vec::new();
        let to = moved_to(Vec3::new(5.0, 0.0, 0.0));
        all.place(1, to, |entity| entity.name == "e5", &mut changed);
        assert_eq!(changed, [1]);
        assert_eq!(at(&all, 5), [1.0, 1.0, 0.0]);
        assert_eq!(at(&all, 3), [1.0, 1.0, 1.0]);
        all.place(1, Transform::IDENTITY, |_| false, &mut changed);
        assert_eq!(at(&all, 5), [-4.0, 1.0, 0.0]);
    }

    #[test]
    fn frames_between_steps_show_places_in_between() {
        let mut all = family();
        let mut changed = Vec::new();
        let x = |x: f32| moved_to(Vec3::new(x, 0.0, 0.0));
        all.begin_step();
        all.place(1, x(3.0), |_| false, &mut changed);
        let drawn = |all: &Entities, id, part| all.get(id).unwrap().drawn(part).translation.x;
        assert_eq!(drawn(&all, 1, 0.25), 1.5);
        assert_eq!(drawn(&all, 3, 0.5), 2.0);

        // A script that follows in a frame is shown exactly where it asked to be, and so are the
        // things on it.
        all.place_drawn(5, x(10.0), 0.5);
        assert_eq!(drawn(&all, 5, 0.5), 10.0);
        assert_eq!(drawn(&all, 3, 0.5), 10.0);
        assert_eq!(all.get(3).unwrap().drawn(0.5).translation.z, 1.0);

        all.begin_step();
        assert_eq!(drawn(&all, 1, 0.0), 3.0);
        assert_eq!(drawn(&all, 6, 0.3), 9.0);
    }

    #[test]
    fn what_a_frame_changes_does_not_stop_what_steps_do() {
        let mut all = family();
        let mut changed = Vec::new();
        let turn = |angle: f32| Quat::from_axis_angle(Vec3::Y, angle);
        let at = |all: &Entities, id, part| all.get(id).unwrap().drawn(part);
        for step in 1..=60 {
            all.begin_step();
            let mut to = all.get(1).unwrap().world();
            to.translation.x += 0.5;
            all.place(1, to, |_| false, &mut changed);
            // Two frames in each step turn it, and spin a child of it.
            for part in [0.25, 0.75] {
                for id in [1, 5] {
                    let mut to = at(&all, id, part);
                    to.rotation = turn(0.01) * to.rotation;
                    all.place_drawn(id, to, part);
                    assert!(at(&all, id, part).approx_eq(to, 1e-4));
                }
            }
            let x = at(&all, 1, 0.5).translation.x;
            assert!((x - (0.75 + 0.5 * step as f32)).abs() < 1e-3, "{step}: {x}");
        }
        let one = all.get(1).unwrap();
        assert!(one.world().rotation.dot(turn(1.2)).abs() > 0.9999);
        // The child has turned by itself just as far, and is still right above.
        let child = all.get(5).unwrap();
        assert!(child.local().rotation.dot(turn(1.2)).abs() > 0.9999);
        assert!((child.local().translation - Vec3::Y).length() < 1e-3);
        // What frames did is not a part of the game.
        assert!(one.placed_by_frame() && child.placed_by_frame());
        assert_eq!(child.stepped(), child.start());
        assert_eq!(one.stepped().translation, one.world().translation);
        let mut to = one.world();
        to.translation.x += 0.5;
        all.place(1, to, |_| false, &mut changed);
        let placed = |id| all.get(id).unwrap().placed_by_frame();
        assert_eq!([1, 3, 5].map(placed), [false, false, true]);
    }
}
