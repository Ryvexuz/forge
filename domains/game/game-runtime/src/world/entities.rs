//! The entities of a running level: who hangs on whom, and where everything is.
//!
//! World transforms are kept up to date whenever something moves, so reading one is a lookup. Each
//! entity also remembers where it was one step ago, which is what frames between two steps need.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use foundation::quat::Quat;
use foundation::transform::Transform;
use foundation::vec::Vec3;
use game_script::space::{place, unplace};
use game_script::{EntityId, ScriptValue};
use live_link::level_document::{Body, Components, ResolvedEntity};

use super::models::Rows;
use super::picture::rows;
use super::table::Table;

/// Too little to be seen, in metres and in radians.
const SLIDE_END: f32 = 0.001;

/// How far something is drawn from where it is.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Slide {
    by: Vec3,
    turn: Quat,
    /// The part that is left of it after a step.
    kept: f32,
}

impl Slide {
    const NONE: Self = Self {
        by: Vec3::ZERO,
        turn: Quat::IDENTITY,
        kept: 0.0,
    };

    /// What is left of it after a step.
    fn fade(self) -> Self {
        let turned = self.turn.angular_distance(Quat::IDENTITY);
        if self.by.length() < SLIDE_END && turned < SLIDE_END {
            return Self::NONE;
        }
        Self {
            by: self.by * self.kept,
            turn: Quat::IDENTITY.slerp(self.turn, self.kept),
            ..self
        }
    }
}

/// What something moves along with, when that is not as the level has it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tie {
    /// `None` lets it stay where it is in the world.
    pub to: Option<EntityId>,
    /// A joint of the figure of that entity.
    pub joint: Option<String>,
}

/// The joint of a figure that something is fastened to.
#[derive(Clone, Debug)]
pub struct Seat {
    /// By its place in the skeleton.
    pub joint: usize,
    /// Where the joint is in the space of the figure, after the step before and now. It has no size
    /// of its own.
    poses: [Transform; 2],
    /// Where the last frame has the joint.
    shown: Option<Transform>,
}

impl Seat {
    pub fn new(joint: usize, pose: Transform) -> Self {
        Self {
            joint,
            poses: [pose; 2],
            shown: None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Entity {
    pub name: String,
    /// What it belongs to: the two come and go together.
    pub parent: Option<EntityId>,
    children: BTreeSet<EntityId>,
    /// What it moves along with. That is its parent, unless a script fastened it to something else.
    base: Option<EntityId>,
    /// What moves along with this.
    riders: BTreeSet<EntityId>,
    seat: Option<Seat>,
    tie: Option<Tie>,
    /// Relative to what it moves along with.
    local: Transform,
    world: Transform,
    /// World transform after the step before.
    before: Transform,
    /// Whether `before` may differ from `world`.
    moved: bool,
    /// Where the last frame has it, for what hangs on a joint. Between two steps a joint does not go
    /// straight.
    shown: Option<Transform>,
    /// Placed by a frame rather than a step, so it depends on how fast frames are drawn.
    by_frame: bool,
    /// Next to the parent after the last step, if a frame has changed that since.
    stepped: Option<Transform>,
    /// Next to the parent, when it came into being.
    start: Transform,
    /// How often it was somewhere else at once.
    leaps: u32,
    /// Where it is drawn away from where it is, after the step before and now. A correction by the
    /// server fades out like this.
    slide: [Slide; 2],
    /// A wheel has rolled about this axis of its own by so many radians, after the step before and
    /// now. That is for its model only.
    roll: Option<(Vec3, [f32; 2])>,
    /// Whether [`Seen::still`] has its place.
    rests: bool,
    /// Shared with the level until they change.
    pub components: Arc<Components>,
    pub properties: BTreeMap<String, ScriptValue>,
}

impl Entity {
    pub fn world(&self) -> Transform {
        self.world
    }

    /// How often it was somewhere else at once, as in a [leap](Entities::leap).
    pub const fn leaps(&self) -> u32 {
        self.leaps
    }

    /// Next to what it moves along with.
    pub fn local(&self) -> Transform {
        self.local
    }

    /// What it moves along with.
    pub fn base(&self) -> Option<EntityId> {
        self.base
    }

    /// What it moves along with, if that is not as the level has it.
    pub fn tie(&self) -> Option<&Tie> {
        self.tie.as_ref()
    }

    /// The space that its own place is in, when its base is at `base`.
    fn space(&self, base: Transform, step: usize) -> Transform {
        match &self.seat {
            Some(seat) => place(base, seat.poses[step]),
            None => base,
        }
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
        if let Some(shown) = self.shown {
            return shown;
        }
        let at = if self.moved {
            let (from, to) = (self.before, self.world);
            Transform::new(
                from.translation.lerp(to.translation, part),
                from.rotation.slerp(to.rotation, part),
                from.scale.lerp(to.scale, part),
            )
        } else {
            self.world
        };
        if self.slide == [Slide::NONE; 2] {
            return at;
        }
        let [from, to] = self.slide;
        Transform::new(
            at.translation + from.by.lerp(to.by, part),
            from.turn.slerp(to.turn, part) * at.rotation,
            at.scale,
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

/// What pictures need to know of something with a model, a light or a decal. An [`Entity`] is large,
/// and most of what is in a level stands still and looks like its file: for that, this is enough.
#[derive(Debug)]
pub struct Seen {
    model: Arc<str>,
    /// Nothing but a model in its own materials, and no wheel.
    plain: bool,
    /// Where its model is, once it has come to rest.
    still: Option<Rows>,
    /// It hangs on nothing, and the level does not hide it.
    alone: bool,
}

impl Seen {
    /// The asset of something that is nothing but a model in its own materials. Scripts and
    /// cutscenes still may change it.
    pub fn plain(&self) -> Option<&str> {
        self.plain.then_some(&*self.model)
    }

    /// Where the model of something plain is while it stands still.
    pub const fn still(&self) -> Option<&Rows> {
        self.still.as_ref()
    }

    pub const fn alone(&self) -> bool {
        self.alone
    }
}

/// Parts that few things have and that every frame asks for. Which parts something has stays the
/// same for as long as it is there.
#[derive(Clone, Copy, Debug)]
pub enum Kind {
    Camera,
    Vehicle,
    Reverb,
    /// Wheels, and what falls or walks: what presses grass down.
    Heavy,
    /// Where pictures get another finish.
    Finish,
}

impl Kind {
    const ALL: [Self; 5] = [
        Self::Camera,
        Self::Vehicle,
        Self::Reverb,
        Self::Heavy,
        Self::Finish,
    ];

    fn fits(self, parts: &Components) -> bool {
        match self {
            Self::Camera => parts.camera.is_some(),
            Self::Vehicle => parts.vehicle.is_some(),
            Self::Reverb => parts.reverb.is_some(),
            Self::Finish => parts.finish.is_some(),
            Self::Heavy => {
                let body = parts.collider.as_ref().map(|collider| &collider.body);
                parts.wheel.is_some()
                    || matches!(body, Some(Body::Dynamic { .. } | Body::Character { .. }))
            }
        }
    }
}

#[derive(Debug, Default)]
pub struct Entities {
    all: Table<Entity>,
    names: BTreeMap<String, BTreeSet<EntityId>>,
    tags: BTreeMap<String, BTreeSet<EntityId>>,
    /// By [`Kind`].
    kinds: [BTreeSet<EntityId>; Kind::ALL.len()],
    seen: BTreeMap<EntityId, Seen>,
    /// Those of `seen` that are plain and do not rest yet.
    stirred: Vec<EntityId>,
    /// The names of models, each once.
    models: BTreeSet<Arc<str>>,
    /// What the level does not show from the start.
    hidden: BTreeSet<EntityId>,
    moved: Vec<EntityId>,
    /// What is fastened to joints.
    seated: BTreeSet<EntityId>,
    sliding: BTreeSet<EntityId>,
}

impl Entities {
    pub fn get(&self, id: EntityId) -> Option<&Entity> {
        self.all.get(id)
    }

    pub fn get_mut(&mut self, id: EntityId) -> Option<&mut Entity> {
        self.all.get_mut(id)
    }

    /// In ascending id order.
    pub fn iter(&self) -> impl Iterator<Item = (EntityId, &Entity)> {
        self.all.iter()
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

    pub fn set_tag(&mut self, id: EntityId, tag: &str, on: bool) {
        let Some(entity) = self.all.get_mut(id) else {
            return;
        };
        if on == entity.components.tags.contains(tag) {
            return;
        }
        let tags = &mut Arc::make_mut(&mut entity.components).tags;
        if on {
            tags.insert(tag.to_owned());
            self.tags.entry(tag.to_owned()).or_default().insert(id);
        } else if tags.remove(tag) {
            forget(&mut self.tags, tag, id);
        }
    }

    /// Everything with a model, a light or a decal, in ascending id order.
    pub fn seen(&self) -> impl Iterator<Item = (EntityId, &Seen)> {
        self.seen.iter().map(|(id, seen)| (*id, seen))
    }

    /// Notes what pictures need of a new entity.
    fn show(&mut self, id: EntityId, parts: &Components) {
        let model = parts.model.as_ref();
        if model.is_none() && parts.light.is_none() && parts.decal.is_none() {
            return;
        }
        let name = model.map_or("", |model| &model.asset);
        let name = self.models.get(name).cloned().unwrap_or_else(|| {
            let name: Arc<str> = name.into();
            self.models.insert(name.clone());
            name
        });
        let plain = model.is_some_and(|model| model.materials.is_empty())
            && parts.light.is_none()
            && parts.decal.is_none()
            && parts.wheel.is_none();
        if plain {
            self.stirred.push(id);
        }
        let seen = Seen {
            model: name,
            plain,
            still: None,
            alone: false,
        };
        self.seen.insert(id, seen);
    }

    /// What has not moved since the step before rests from now on.
    fn come_to_rest(&mut self) {
        let (all, seen) = (&mut self.all, &mut self.seen);
        self.stirred.retain(|id| {
            let (Some(entity), Some(seen)) = (all.get_mut(*id), seen.get_mut(id)) else {
                return false;
            };
            let moves = entity.moved
                || entity.shown.is_some()
                || entity.roll.is_some()
                || entity.slide != [Slide::NONE; 2];
            if !moves && seen.plain && !entity.rests {
                entity.rests = true;
                seen.still = Some(rows(entity.world));
                seen.alone = entity.base.is_none() && !entity.components.hidden;
            }
            moves
        });
    }

    /// Those of a kind, in ascending id order.
    pub fn of_kind(&self, kind: Kind) -> impl Iterator<Item = (EntityId, &Entity)> + Clone {
        let ids = self.kinds[kind as usize].iter();
        ids.filter_map(|id| Some((*id, self.all.get(*id)?)))
    }

    /// The camera that is marked active, else the first one.
    pub fn camera(&self) -> Option<(EntityId, &Entity)> {
        let mut all = self.of_kind(Kind::Camera);
        let first = all.clone().next();
        let active = |(_, entity): &(EntityId, &Entity)| {
            let camera = entity.components.camera.as_ref();
            camera.is_some_and(|camera| camera.active)
        };
        all.find(active).or(first)
    }

    /// Whether the level hides anything from the start.
    pub fn hides(&self) -> bool {
        !self.hidden.is_empty()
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
            for kind in Kind::ALL {
                if kind.fits(&entity.components) {
                    self.kinds[kind as usize].insert(id);
                }
            }
            if entity.components.hidden {
                self.hidden.insert(id);
            }
            self.show(id, &entity.components);
            let properties = entity.components.properties.iter();
            let properties = properties.map(|(k, v)| (k.clone(), v.into())).collect();
            // Children that came first have already made themselves known.
            let early = self.all.remove(id);
            let (children, riders) = early
                .map(|early| (early.children, early.riders))
                .unwrap_or_default();
            self.all.insert(
                id,
                Entity {
                    name,
                    parent,
                    children,
                    base: parent,
                    riders,
                    seat: None,
                    tie: None,
                    local: entity.transform,
                    world: entity.transform,
                    before: entity.transform,
                    moved: false,
                    shown: None,
                    by_frame: false,
                    stepped: None,
                    start: entity.transform,
                    leaps: 0,
                    slide: [Slide::NONE; 2],
                    roll: None,
                    rests: false,
                    components: entity.components,
                    properties,
                },
            );
            if let Some(parent) = parent {
                let parent = self.early(parent);
                parent.children.insert(id);
                parent.riders.insert(id);
            }
        }
        for root in roots {
            self.settle(root);
        }
    }

    /// The entity `id`, or a placeholder until its own turn comes in [`Self::add`].
    fn early(&mut self, id: EntityId) -> &mut Entity {
        self.all.get_or_insert_with(id, || Entity {
            name: String::new(),
            parent: None,
            children: BTreeSet::new(),
            base: None,
            riders: BTreeSet::new(),
            seat: None,
            tie: None,
            shown: None,
            local: Transform::IDENTITY,
            world: Transform::IDENTITY,
            before: Transform::IDENTITY,
            moved: false,
            by_frame: false,
            stepped: None,
            start: Transform::IDENTITY,
            leaps: 0,
            slide: [Slide::NONE; 2],
            roll: None,
            rests: false,
            components: Arc::default(),
            properties: BTreeMap::new(),
        })
    }

    /// Works out the world transforms of new entities.
    fn settle(&mut self, root: EntityId) {
        let mut open = vec![root];
        while let Some(id) = open.pop() {
            let space = self.space_of(id);
            if let Some(entity) = self.all.get_mut(id) {
                entity.world = space.map_or(entity.local, |space| place(space, entity.local));
                entity.before = entity.world;
                stir(id, entity, &mut self.seen, &mut self.stirred);
                open.extend(&entity.riders);
            }
        }
    }

    /// The space that the own place of an entity is in, unless that is the world.
    fn space_of(&self, id: EntityId) -> Option<Transform> {
        let entity = self.all.get(id)?;
        let base = self.all.get(entity.base?)?;
        Some(entity.space(base.world, 1))
    }

    /// Where a place in the world is next to what an entity moves along with.
    pub fn next_to_base(&self, id: EntityId, world: Transform) -> Transform {
        (self.space_of(id)).map_or(world, |space| unplace(space, world))
    }

    /// Fastens an entity to something else, or to nothing. It keeps its place in the world. `tie` is
    /// what is not as in the level then.
    pub fn fasten(
        &mut self,
        id: EntityId,
        base: Option<EntityId>,
        seat: Option<Seat>,
        tie: Option<Tie>,
    ) {
        let Some(entity) = self.all.get_mut(id) else {
            return;
        };
        match seat.is_some() {
            true => self.seated.insert(id),
            false => self.seated.remove(&id),
        };
        let old = std::mem::replace(&mut entity.base, base);
        entity.seat = seat;
        entity.tie = tie;
        entity.shown = None;
        // What it hangs on has a say in whether it is seen.
        stir(id, entity, &mut self.seen, &mut self.stirred);
        let world = entity.world;
        if let Some(old) = old.and_then(|old| self.all.get_mut(old)) {
            old.riders.remove(&id);
        }
        if let Some(base) = base.and_then(|base| self.all.get_mut(base)) {
            base.riders.insert(id);
        }
        let space = self.space_of(id);
        if let Some(entity) = self.all.get_mut(id) {
            entity.local = space.map_or(world, |space| unplace(space, world));
            entity.stepped = None;
        }
    }

    /// What is fastened to joints, what carries others first.
    pub fn seated(&self) -> Vec<(EntityId, EntityId, usize)> {
        let all = self.seated.iter().filter_map(|&id| {
            let entity = self.all.get(id)?;
            Some((
                self.depth(id),
                id,
                entity.base?,
                entity.seat.as_ref()?.joint,
            ))
        });
        let mut all: Vec<_> = all.collect();
        all.sort_unstable();
        all.into_iter()
            .map(|(_, id, base, joint)| (id, base, joint))
            .collect()
    }

    /// How many things carry an entity, one on the other.
    pub fn depth(&self, id: EntityId) -> usize {
        let above = |id: &EntityId| self.all.get(*id).and_then(|entity| entity.base);
        std::iter::successors(above(&id), above).count()
    }

    /// What moves right along with an entity, in ascending order.
    pub fn carried_by(&self, id: EntityId) -> impl Iterator<Item = EntityId> + use<'_> {
        let entity = self.all.get(id);
        entity.into_iter().flat_map(|e| e.riders.iter().copied())
    }

    /// `id` and everything that moves along with it, in no order.
    pub fn riders(&self, id: EntityId) -> Vec<EntityId> {
        let mut found = vec![id];
        let mut next = 0;
        while let Some(at) = found.get(next).copied() {
            found.extend(self.all.get(at).into_iter().flat_map(|e| &e.riders));
            next += 1;
        }
        found
    }

    /// `id`, what hangs on it and what it carries. Something can be in it twice.
    pub fn own_things(&self, id: EntityId) -> Vec<EntityId> {
        let mut own = self.subtree(id);
        own.extend(self.riders(id));
        own
    }

    /// The joint that something is fastened to is here after this step. Lists what that moves.
    pub fn seat_at(
        &mut self,
        id: EntityId,
        pose: Transform,
        stays: impl Fn(EntityId, &Entity) -> bool,
        changed: &mut Vec<EntityId>,
    ) {
        let Some(entity) = self.all.get_mut(id) else {
            return;
        };
        let (local, stepped) = (entity.local, entity.stepped);
        let Some(seat) = &mut entity.seat else {
            return;
        };
        let old = seat.poses[1];
        seat.poses = [old, pose];
        if old == pose {
            return;
        }
        if let Some(space) = self.space_of(id) {
            self.place(id, place(space, local), stays, changed);
            // Exactly, and not by way of the place in the world. What frames did to it stays.
            if let Some(entity) = self.all.get_mut(id) {
                entity.local = local;
                entity.stepped = stepped;
                entity.by_frame = stepped.is_some();
            }
        }
    }

    /// Draws something that is fastened to a joint where this frame has the joint, in the space of
    /// the figure, and what moves along with it there, too.
    pub fn show_seat(&mut self, id: EntityId, joint: Transform, part: f32) {
        let Some(entity) = self.all.get(id) else {
            return;
        };
        let base = entity.base.and_then(|base| self.all.get(base));
        let Some(base) = base.map(|base| base.drawn(part)) else {
            return;
        };
        let at = place(place(base, joint), entity.local);
        if let Some(seat) = self.all.get_mut(id).and_then(|entity| entity.seat.as_mut()) {
            seat.shown = Some(joint);
        }
        let mut open = vec![(id, at)];
        while let Some((id, at)) = open.pop() {
            let Some(entity) = self.all.get_mut(id) else {
                continue;
            };
            let was = entity.world;
            entity.shown = Some(at);
            stir(id, entity, &mut self.seen, &mut self.stirred);
            for rider in entity.riders.clone() {
                let Some(rider_entity) = self.all.get(rider) else {
                    continue;
                };
                let next = unplace(was, rider_entity.world);
                open.push((rider, place(at, next)));
            }
        }
    }

    /// Everything is drawn between its last two places again.
    pub fn forget_shown(&mut self) {
        for id in self.seated.clone() {
            for id in self.riders(id) {
                if let Some(entity) = self.all.get_mut(id) {
                    entity.shown = None;
                }
            }
        }
    }

    /// `id` and everything below it, in ascending order.
    pub fn subtree(&self, id: EntityId) -> Vec<EntityId> {
        let mut found = vec![id];
        let mut next = 0;
        while let Some(at) = found.get(next).copied() {
            found.extend(self.all.get(at).into_iter().flat_map(|e| &e.children));
            next += 1;
        }
        found.sort_unstable();
        found
    }

    /// Removes an entity and everything below it, and returns their ids.
    pub fn remove(&mut self, id: EntityId) -> Vec<EntityId> {
        if let Some(parent) = self.all.get(id).and_then(|entity| entity.parent)
            && let Some(parent) = self.all.get_mut(parent)
        {
            parent.children.remove(&id);
        }
        let gone = self.subtree(id);
        for id in &gone {
            let Some(entity) = self.all.remove(*id) else {
                continue;
            };
            for kind in &mut self.kinds {
                kind.remove(id);
            }
            self.hidden.remove(id);
            self.seen.remove(id);
            self.seated.remove(id);
            if let Some(base) = entity.base.and_then(|base| self.all.get_mut(base)) {
                base.riders.remove(id);
            }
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
        ids.filter_map(|id| Some((*id, self.all.get(*id)?)))
    }

    /// Something and what hangs on it did not come here, but is here from now on.
    pub fn arrive(&mut self, id: EntityId) {
        for id in self.riders(id) {
            if let Some(entity) = self.all.get_mut(id) {
                entity.before = entity.world;
                entity.slide = [Slide::NONE; 2];
            }
        }
    }

    /// The same, and whoever looks through its eyes sees a cut.
    pub fn leap(&mut self, id: EntityId) {
        self.arrive(id);
        for id in self.riders(id) {
            if let Some(entity) = self.all.get_mut(id) {
                entity.leaps = entity.leaps.wrapping_add(1);
            }
        }
    }

    /// Goes on drawing something and what hangs on it where it was drawn until now, and with every
    /// step nearer to where it is. `kept` is the part of the way that is left after a step.
    pub fn slide(&mut self, id: EntityId, drawn: Transform, kept: f32) {
        let Some(now) = self.all.get(id).map(Entity::world) else {
            return;
        };
        let turn = drawn.rotation * now.rotation.conjugate();
        for id in self.riders(id) {
            if let Some(entity) = self.all.get_mut(id) {
                let at = entity.world.translation;
                let there = drawn.translation + turn.rotate_vec(at - now.translation);
                let by = there - at;
                entity.slide = [Slide { by, turn, kept }; 2];
                stir(id, entity, &mut self.seen, &mut self.stirred);
                self.sliding.insert(id);
            }
        }
    }

    /// Has the model of a wheel rolled about this axis of its own by so many radians, after the step
    /// before and now.
    pub fn roll(&mut self, id: EntityId, axis: Vec3, rolled: [f32; 2]) {
        if let Some(entity) = self.all.get_mut(id) {
            entity.roll = Some((axis, rolled));
            stir(id, entity, &mut self.seen, &mut self.stirred);
        }
    }

    /// How slowly it still [slides](Self::slide) to where it is, or 0.
    pub fn slides(&self, id: EntityId) -> f32 {
        self.all.get(id).map_or(0.0, |entity| entity.slide[1].kept)
    }

    /// Everything counts as having arrived where it is.
    pub fn begin_step(&mut self) {
        self.forget_shown();
        self.come_to_rest();
        let all = &mut self.all;
        self.sliding.retain(|id| {
            let Some(entity) = all.get_mut(*id) else {
                return false;
            };
            let now = entity.slide[1];
            entity.slide = [now, now.fade()];
            now != Slide::NONE
        });
        for id in self.moved.drain(..) {
            if let Some(entity) = self.all.get_mut(id) {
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
        stays: impl Fn(EntityId, &Entity) -> bool,
        changed: &mut Vec<EntityId>,
    ) {
        let space = self.space_of(id);
        let Some(entity) = self.all.get_mut(id) else {
            return;
        };
        entity.local = space.map_or(world, |space| unplace(space, world));
        entity.stepped = None;
        let mut open = vec![(id, world)];
        while let Some((id, world)) = open.pop() {
            let Some(entity) = self.all.get_mut(id) else {
                continue;
            };
            entity.world = world;
            entity.by_frame = entity.stepped.is_some();
            if !entity.moved {
                entity.moved = true;
                self.moved.push(id);
                stir(id, entity, &mut self.seen, &mut self.stirred);
            }
            changed.push(id);
            for child in entity.riders.clone() {
                let Some(entity) = self.all.get_mut(child) else {
                    continue;
                };
                let space = entity.space(world, 1);
                if stays(child, entity) {
                    entity.local = unplace(space, entity.world);
                    entity.stepped = None;
                } else {
                    open.push((child, place(space, entity.local)));
                }
            }
        }
    }

    /// Like [`Self::place`], next to what it moves along with.
    pub fn place_next(&mut self, id: EntityId, local: Transform, changed: &mut Vec<EntityId>) {
        let world = (self.space_of(id)).map_or(local, |space| place(space, local));
        self.place(id, world, |_, _| false, changed);
        // Exactly, and not by way of the place in the world.
        if let Some(entity) = self.all.get_mut(id) {
            entity.local = local;
        }
    }

    /// What hangs right on an entity, in ascending order.
    pub fn children(&self, id: EntityId) -> impl Iterator<Item = EntityId> + use<'_> {
        let entity = self.all.get(id);
        entity.into_iter().flat_map(|e| e.children.iter().copied())
    }

    /// The outermost entity that this one hangs on, or itself.
    pub fn outermost(&self, id: EntityId) -> EntityId {
        let above = |id: &EntityId| self.all.get(*id).and_then(|entity| entity.parent);
        std::iter::successors(Some(id), above).last().unwrap_or(id)
    }

    /// Makes an entity appear at `target` in the frame `part` of the way between two steps, for
    /// scripts that move things while drawing. It keeps its place next to its base afterwards.
    ///
    /// Only the difference to where it was drawn counts, and it is added to where the last two
    /// steps put it. So whatever moves it in the steps goes on, and something turned by frames
    /// still walks.
    pub fn place_drawn(&mut self, id: EntityId, target: Transform, part: f32) {
        let entity = self.all.get(id);
        let base = entity.and_then(|entity| Some((entity, self.all.get(entity.base?)?)));
        let ends = base.map(|(entity, base)| {
            let drawn = base.drawn(part);
            let joint = entity.seat.as_ref().and_then(|seat| seat.shown);
            (
                entity.space(base.before, 0),
                entity.space(base.world, 1),
                joint.map_or_else(|| entity.space(drawn, 1), |joint| place(drawn, joint)),
            )
        });
        let Some(entity) = self.all.get_mut(id) else {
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
            let Some(entity) = self.all.get_mut(id) else {
                continue;
            };
            let old = entity.before;
            entity.before = before;
            entity.world = world;
            entity.by_frame = true;
            entity.shown = None;
            if !entity.moved {
                entity.moved = true;
                self.moved.push(id);
                stir(id, entity, &mut self.seen, &mut self.stirred);
            }
            for child in entity.riders.clone() {
                if let Some(child_entity) = self.all.get(child) {
                    let was = unplace(old, child_entity.before);
                    let now = place(child_entity.space(world, 1), child_entity.local);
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

/// It does not rest any more.
fn stir(
    id: EntityId,
    entity: &mut Entity,
    seen: &mut BTreeMap<EntityId, Seen>,
    stirred: &mut Vec<EntityId>,
) {
    if entity.rests {
        entity.rests = false;
        stirred.push(id);
        if let Some(seen) = seen.get_mut(&id) {
            seen.still = None;
            seen.alone = false;
        }
    }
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
            components: Arc::new(components),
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
        all.place(1, turned, |_, _| false, &mut changed);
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
        all.place(3, away, |_, _| false, &mut changed);
        assert!(all.get(3).unwrap().world().approx_eq(away, 1e-5));
        all.place(1, Transform::IDENTITY, |_, _| false, &mut changed);
        all.place(1, turned, |_, _| false, &mut changed);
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
        all.place(1, to, |_, entity| entity.name == "e5", &mut changed);
        assert_eq!(changed, [1]);
        assert_eq!(at(&all, 5), [1.0, 1.0, 0.0]);
        assert_eq!(at(&all, 3), [1.0, 1.0, 1.0]);
        all.place(1, Transform::IDENTITY, |_, _| false, &mut changed);
        assert_eq!(at(&all, 5), [-4.0, 1.0, 0.0]);
    }

    /// What pictures take the short way for. It has to be exactly what has come to rest, or things
    /// stay behind in the picture.
    #[test]
    fn pictures_take_only_what_stands_still_from_the_list() {
        let mut all = Entities::default();
        let shown = |id, parent, x| {
            let mut entity = entity(id, parent, [x, 0.0, 0.0]);
            Arc::make_mut(&mut entity.components).model =
                Some(live_link::level_document::Model::new("box"));
            entity
        };
        all.add(vec![shown(1, None, 1.0), shown(2, Some(1), 1.0)]);
        all.add(vec![shown(3, None, 9.0), entity(4, None, [0.0; 3])]);
        let still = |all: &Entities| -> Vec<(EntityId, f32)> {
            (all.seen())
                .filter_map(|(id, seen)| Some((id, seen.still()?[0][3])))
                .collect()
        };
        assert_eq!(all.seen().count(), 3);
        assert_eq!(still(&all), []);
        all.begin_step();
        assert_eq!(still(&all), [(1, 1.0), (2, 2.0), (3, 9.0)]);
        assert!(all.stirred.is_empty());

        // What hangs on something moves with it, and rests one step after the last move.
        let mut changed = Vec::new();
        all.place(1, moved_to(Vec3::X * 4.0), |_, _| false, &mut changed);
        assert_eq!(still(&all), [(3, 9.0)]);
        all.begin_step();
        assert_eq!(still(&all), [(3, 9.0)]);
        all.place_drawn(2, moved_to(Vec3::X * 7.0), 1.0);
        all.begin_step();
        assert_eq!(still(&all), [(1, 4.0), (3, 9.0)]);
        all.begin_step();
        assert_eq!(still(&all), [(1, 4.0), (2, 7.0), (3, 9.0)]);

        // One that slides or rolls is somewhere else in the picture than in the world.
        all.slide(3, moved_to(Vec3::X * 8.0), 0.5);
        all.roll(1, Vec3::X, [0.0, 1.0]);
        for _ in 0..3 {
            all.begin_step();
            assert_eq!(still(&all), [(2, 7.0)]);
        }
        while all.slides(3) > 0.0 {
            all.begin_step();
        }
        for _ in 0..2 {
            all.begin_step();
        }
        assert_eq!(still(&all), [(2, 7.0), (3, 9.0)]);

        // Fastened to something, it can be hidden with it.
        assert!(all.seen().all(|(id, seen)| seen.alone() == (id == 3)));
        all.fasten(3, Some(2), None, None);
        assert_eq!(still(&all), [(2, 7.0)]);
        all.begin_step();
        assert!(all.seen().all(|(_, seen)| !seen.alone()));
        all.remove(2);
        all.begin_step();
        assert_eq!(still(&all), [(3, 9.0)]);
    }

    #[test]
    fn frames_between_steps_show_places_in_between() {
        let mut all = family();
        let mut changed = Vec::new();
        let x = |x: f32| moved_to(Vec3::new(x, 0.0, 0.0));
        all.begin_step();
        all.place(1, x(3.0), |_, _| false, &mut changed);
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
            all.place(1, to, |_, _| false, &mut changed);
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
        all.place(1, to, |_, _| false, &mut changed);
        let placed = |id| all.get(id).unwrap().placed_by_frame();
        assert_eq!([1, 3, 5].map(placed), [false, false, true]);
    }
}
