//! Undoable editing of a version 2 level ([`LevelDocument`]).
//!
//! Every change goes through [`LevelEditor::edit`]. It remembers the parts it
//! touched, checks the whole level afterwards and puts everything back if the
//! result is not valid, so the level can always be saved and played.

use std::collections::BTreeMap;
use std::collections::{BTreeSet, VecDeque};
use std::fmt;
use std::sync::{Arc, Mutex};

use foundation::mat::DMat4;
use foundation::quat::{DQuat, Quat};
use foundation::transform::{DTransform, Transform};
use foundation::vec::{DVec3, Vec3};
use game_runtime::world::ShownPaths;
use live_link::level::LevelError;
use live_link::level_document::{
    Asset, AssetKind, ComponentKind, Components, Content, Entity, LevelDocument,
    MAX_AUTHORED_ENTITY_ID, Model, Override, Prefab, PrefabNode, Terrain, Value, WorldSettings,
    prefab_child_id,
};
use viewport_tools::Change;

mod acting;
mod hanging;
mod land;
mod marks;
mod moving;
mod navigation;
mod paint;
mod parts;
mod paths;
mod picture;
mod prefabs;
mod roll;
mod shapes;
mod structure;
mod terrain;
mod viewport;
mod water;

pub use acting::{Act, Acted, ByHand, Look, Posed};
pub use hanging::Joints;
pub use marks::{Icon, IconMark, LineMark, MarkOptions, Marks, Role};
pub use navigation::{NavKind, NavShape, WALKER_SIZE, new_link, new_volume};
pub use paint::ShapeRule;
pub use paths::NewPath;
pub use roll::{Has, Listed, Roll};
pub use shapes::{Limb, ModelShape, ModelShapes};
pub(crate) use shapes::{Near, Reach};
pub use terrain::{Brush, Falloff, Tool};
pub use viewport::{
    BrushStroke, Button, Deed, Drawing, Eye, Keys, PathMark, PathMarkKind, Shapes, Viewport,
};

/// Undo steps kept, and roughly how much memory they may hold.
const MAX_STEPS: usize = 1000;
const MAX_BYTES: usize = 512 << 20;
/// How many moments are known at which only places changed, and up to how many places at once.
const MOVES: usize = 16;
const FEW: usize = 64;

#[derive(Debug, Clone, PartialEq)]
pub enum EditError {
    /// The change would make the level invalid.
    Level(LevelError),
    /// The change makes no sense here. The text says why.
    Refused(String),
}

impl fmt::Display for EditError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Level(error) => error.fmt(f),
            Self::Refused(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for EditError {}

impl From<LevelError> for EditError {
    fn from(error: LevelError) -> Self {
        Self::Level(error)
    }
}

fn refused<T>(why: impl Into<String>) -> Result<T, EditError> {
    Err(EditError::Refused(why.into()))
}

/// The parts of the level an edit touched, as they were on the other side of
/// it. `None` means the part did not exist.
#[derive(Clone, Debug, Default)]
struct Parts {
    name: Option<String>,
    world: Option<WorldSettings>,
    terrain: Option<Option<Terrain>>,
    assets: BTreeMap<String, Option<Asset>>,
    prefabs: BTreeMap<String, Option<Prefab>>,
    entities: BTreeMap<u64, Option<Entity>>,
}

fn swap<K: Ord + Clone, V>(now: &mut BTreeMap<K, V>, other: &mut BTreeMap<K, Option<V>>) {
    for (key, value) in other {
        let old = match value.take() {
            Some(value) => now.insert(key.clone(), value),
            None => now.remove(key),
        };
        *value = old;
    }
}

impl Parts {
    /// Exchange these parts with the level's. Doing it twice changes nothing.
    fn swap(&mut self, level: &mut LevelDocument) {
        if let Some(name) = &mut self.name {
            std::mem::swap(name, &mut level.name);
        }
        if let Some(world) = &mut self.world {
            std::mem::swap(world, &mut level.world);
        }
        if let Some(terrain) = &mut self.terrain {
            std::mem::swap(terrain, &mut level.terrain);
        }
        swap(&mut level.assets, &mut self.assets);
        swap(&mut level.prefabs, &mut self.prefabs);
        swap(&mut level.entities, &mut self.entities);
    }

    /// Forget parts that ended up as they were.
    fn drop_unchanged(&mut self, level: &LevelDocument) {
        self.name.take_if(|name| *name == level.name);
        self.world.take_if(|world| *world == level.world);
        self.terrain.take_if(|terrain| *terrain == level.terrain);
        self.assets
            .retain(|key, old| old.as_ref() != level.assets.get(key));
        self.prefabs
            .retain(|key, old| old.as_ref() != level.prefabs.get(key));
        self.entities
            .retain(|key, old| old.as_ref() != level.entities.get(key));
    }

    fn count(&self) -> usize {
        usize::from(self.name.is_some())
            + usize::from(self.world.is_some())
            + usize::from(self.terrain.is_some())
            + self.assets.len()
            + self.prefabs.len()
            + self.entities.len()
    }

    fn is_empty(&self) -> bool {
        self.count() == 0
    }

    /// The objects, if all that these change is where some objects are. More than a few are not looked
    /// at, because starting over is as fast then.
    fn only_places(&self, level: &LevelDocument) -> Option<Vec<u64>> {
        if self.entities.len() > FEW || self.entities.len() != self.count() {
            return None;
        }
        let moved = |(id, old): (&u64, &Option<Entity>)| {
            let (old, new) = (old.as_ref()?, level.entities.get(id)?);
            let there = Entity {
                transform: new.transform,
                ..old.clone()
            };
            (there == *new).then_some(*id)
        };
        self.entities.iter().map(moved).collect()
    }

    /// The objects, if these are only objects that nothing else depends on. Then only they have to
    /// be checked again, which matters where a script makes thousands of them.
    fn on_their_own(&self, level: &LevelDocument) -> Option<Vec<u64>> {
        let others = self.name.is_some()
            || self.world.is_some()
            || self.terrain.is_some()
            || !self.assets.is_empty()
            || !self.prefabs.is_empty();
        let alike = |(id, old): (&u64, &Option<Entity>)| {
            let new = level.entities.get(id)?;
            // A new one is known to nobody yet.
            let Some(old) = old else {
                return Some(*id);
            };
            let (Content::Own(before), Content::Own(after)) = (&old.content, &new.content) else {
                return None;
            };
            let same =
                old.parent == new.parent && before.vehicle.is_some() == after.vehicle.is_some();
            same.then_some(*id)
        };
        if others {
            return None;
        }
        self.entities.iter().map(alike).collect()
    }

    /// Put what came after these to them, making the two one step.
    fn follow(&mut self, later: Self) {
        self.name = self.name.take().or(later.name);
        self.world = self.world.take().or(later.world);
        self.terrain = self.terrain.take().or(later.terrain);
        for (key, old) in later.assets {
            self.assets.entry(key).or_insert(old);
        }
        for (key, old) in later.prefabs {
            self.prefabs.entry(key).or_insert(old);
        }
        for (key, old) in later.entities {
            self.entities.entry(key).or_insert(old);
        }
    }

    /// Take over the older state of `earlier`, making the two one step.
    fn merge(&mut self, earlier: Self) {
        self.name = earlier.name.or(self.name.take());
        self.world = earlier.world.or(self.world.take());
        self.terrain = earlier.terrain.or(self.terrain.take());
        self.assets.extend(earlier.assets);
        self.prefabs.extend(earlier.prefabs);
        self.entities.extend(earlier.entities);
    }

    /// Memory that these keep besides the level itself. Terrain is the only part that can be large
    /// alone.
    fn bytes(&self, level: &LevelDocument) -> usize {
        let terrain = self.terrain.iter().flatten();
        let ground = terrain.map(|t| {
            let land = t.land.as_ref().map_or(0, |land| {
                let now = level.terrain.as_ref().and_then(|t| t.land.as_ref());
                land.bytes_beside(now)
            });
            let heights = t.heightfield.as_ref().map_or(0, |h| h.heights.len() * 4);
            heights + t.mix.as_ref().map_or(0, |mix| mix.shares.len()) + land
        });
        let nodes: usize = self.prefabs.values().flatten().map(|p| p.nodes.len()).sum();
        ground.sum::<usize>()
            + (self.entities.len() + self.assets.len() + self.prefabs.len() + nodes + 1) * 512
    }
}

/// A level being changed. Each getter remembers the part before handing it
/// out.
pub struct Tx<'a> {
    level: &'a mut LevelDocument,
    old: Parts,
    selection: Option<BTreeSet<u64>>,
}

impl Tx<'_> {
    pub fn level(&self) -> &LevelDocument {
        self.level
    }

    pub fn name(&mut self) -> &mut String {
        self.old.name.get_or_insert_with(|| self.level.name.clone());
        &mut self.level.name
    }

    pub fn world(&mut self) -> &mut WorldSettings {
        self.old
            .world
            .get_or_insert_with(|| self.level.world.clone());
        &mut self.level.world
    }

    pub fn terrain(&mut self) -> &mut Option<Terrain> {
        self.old
            .terrain
            .get_or_insert_with(|| self.level.terrain.clone());
        &mut self.level.terrain
    }

    pub fn entity(&mut self, id: u64) -> Result<&mut Entity, EditError> {
        self.keep_entity(id);
        match self.level.entities.get_mut(&id) {
            Some(entity) => Ok(entity),
            None => refused(format!("there is no entity {id}")),
        }
    }

    /// Put an entity in place, or take it away with `None`.
    pub fn put_entity(&mut self, id: u64, entity: Option<Entity>) {
        self.keep_entity(id);
        match entity {
            Some(entity) => self.level.entities.insert(id, entity),
            None => self.level.entities.remove(&id),
        };
    }

    fn keep_entity(&mut self, id: u64) {
        let now = || self.level.entities.get(&id).cloned();
        self.old.entities.entry(id).or_insert_with(now);
    }

    pub fn put_asset(&mut self, name: &str, asset: Option<Asset>) {
        let now = || self.level.assets.get(name).cloned();
        self.old.assets.entry(name.to_owned()).or_insert_with(now);
        match asset {
            Some(asset) => self.level.assets.insert(name.to_owned(), asset),
            None => self.level.assets.remove(name),
        };
    }

    pub fn put_prefab(&mut self, name: &str, prefab: Option<Prefab>) {
        let now = || self.level.prefabs.get(name).cloned();
        self.old.prefabs.entry(name.to_owned()).or_insert_with(now);
        match prefab {
            Some(prefab) => self.level.prefabs.insert(name.to_owned(), prefab),
            None => self.level.prefabs.remove(name),
        };
    }

    /// What is selected once this edit is done.
    pub fn select(&mut self, ids: impl IntoIterator<Item = u64>) {
        self.selection = Some(ids.into_iter().collect());
    }

    /// An unused id for a new entity.
    pub fn new_id(&self) -> Result<u64, EditError> {
        if let Some(id) = self.level.next_entity_id() {
            return Ok(id);
        }
        // The largest id is taken, so look for a gap.
        let free = (1..=MAX_AUTHORED_ENTITY_ID)
            .zip(self.level.entities.keys())
            .find(|(id, used)| id != *used);
        free.map_or_else(
            || refused("the level has no room for another entity"),
            |(id, _)| Ok(id),
        )
    }

    /// Every value that can point at an entity of the level.
    fn values_mut(entity: &mut Entity) -> Vec<&mut BTreeMap<String, Value>> {
        match &mut entity.content {
            Content::Own(components) => {
                let components = Arc::make_mut(components);
                let mut maps = vec![&mut components.properties];
                maps.extend(components.script.as_mut().map(|script| &mut script.params));
                maps
            }
            Content::Instance(instance) => instance
                .overrides
                .values_mut()
                .flat_map(|change| [&mut change.set.properties, &mut change.params])
                .collect(),
        }
    }

    /// Change what every entity value, joint and ride of the level points at. `None`
    /// removes it. Returns how many were removed.
    fn retarget(&mut self, to: &dyn Fn(u64) -> Option<u64>) -> usize {
        fn wants(value: &Value, to: &dyn Fn(u64) -> Option<u64>) -> bool {
            matches!(value, Value::Entity(id) if to(*id) != Some(*id))
        }
        fn change(map: &mut BTreeMap<String, Value>, to: &dyn Fn(u64) -> Option<u64>) -> usize {
            let before = map.len();
            map.retain(|_, value| match value {
                Value::Entity(id) => to(*id).map(|new| *id = new).is_some(),
                _ => true,
            });
            before - map.len()
        }
        let mut removed = 0;
        if self
            .level
            .world
            .properties
            .values()
            .any(|value| wants(value, to))
        {
            removed += change(&mut self.world().properties, to);
        }
        let ids: Vec<u64> = self.level.entities.keys().copied().collect();
        for id in ids {
            let Some(entity) = self.level.entities.get_mut(&id) else {
                continue;
            };
            let values = Self::values_mut(entity);
            let mut values = values.iter().flat_map(|map| map.values());
            let mut changes = values.any(|value| wants(value, to));
            let joints = moving::joints_mut(entity);
            let mut links = joints.iter().flat_map(|joint| joint.iter());
            changes |= links.any(|joint| joint.links().any(|id| to(id) != Some(id)));
            let scenes = moving::sequences_mut(entity);
            let mut roles = scenes.iter().flat_map(|scene| scene.roles.values());
            changes |= roles.any(|&id| to(id) != Some(id));
            let rides = moving::rides_mut(entity);
            let mut rides = rides.iter().filter_map(|rides| rides.as_ref());
            changes |= rides.any(|rides| to(rides.path) != Some(rides.path));
            if changes {
                self.keep_entity(id);
                let Some(entity) = self.level.entities.get_mut(&id) else {
                    continue;
                };
                removed += Self::values_mut(entity)
                    .into_iter()
                    .map(|map| change(map, to))
                    .sum::<usize>();
                for joint in moving::joints_mut(entity) {
                    let follows = |id: &mut u64| to(*id).map(|new| *id = new).is_some();
                    let links = joint.as_mut().map(|joint| joint.links_mut().all(follows));
                    if links == Some(false) {
                        // Half a joint holds nothing.
                        *joint = None;
                        removed += 1;
                    }
                }
                for rides in moving::rides_mut(entity) {
                    let path = rides.as_ref().map(|rides| to(rides.path));
                    match (rides.as_mut(), path.flatten()) {
                        (Some(rides), Some(path)) => rides.path = path,
                        (Some(_), None) => {
                            *rides = None;
                            removed += 1;
                        }
                        (None, _) => {}
                    }
                }
                for scene in moving::sequences_mut(entity) {
                    let before = scene.roles.len();
                    (scene.roles).retain(|_, id| to(*id).map(|new| *id = new).is_some());
                    removed += before - scene.roles.len();
                }
                if let Content::Instance(instance) = &mut entity.content {
                    instance
                        .overrides
                        .retain(|_, change| *change != Override::default());
                }
            }
        }
        removed
    }
}

struct Step {
    id: u64,
    label: String,
    parts: Parts,
    /// [`Parts::bytes`] when the step was made.
    bytes: usize,
    /// The selection on the other side of the step.
    selection: BTreeSet<u64>,
    /// Steps with the same token are one.
    token: Option<u64>,
}

/// Edits that are still being collected to become one step.
struct Group {
    parts: Parts,
    /// What was selected before them.
    selection: BTreeSet<u64>,
    /// The revision that was saved in between, if any.
    saved: Option<u64>,
}

/// One selected object during a drag.
struct Dragged {
    id: u64,
    /// Before the drag.
    local: Transform,
    world: DTransform,
    /// From the world into the parent's space.
    into_parent: DMat4,
    parent_turn: DQuat,
    /// A cutscene leads it, so the level stays as it is.
    led: bool,
    /// Where somebody had put it before that, and in which movement.
    by_hand: Option<(Transform, u64)>,
}

pub struct LevelEditor {
    level: LevelDocument,
    selection: BTreeSet<u64>,
    undo: Vec<Step>,
    redo: Vec<Step>,
    /// Those that were begun and not finished, the innermost last.
    groups: Vec<Group>,
    next_step: u64,
    /// The step before the oldest one kept.
    base: u64,
    saved: Option<u64>,
    /// The step that is on its way to the disk.
    saving: Option<u64>,
    drag: Option<Vec<Dragged>>,
    /// What the drag is for things that a cutscene leads.
    gesture: u64,
    stroke: Option<terrain::Stroke>,
    revision: u64,
    /// Counts everything that happens to the level, drags and strokes included.
    moment: u64,
    /// The last moments at which nothing but the places of these objects changed.
    moves: VecDeque<(u64, Vec<u64>)>,
    ground_shown: Mutex<paths::ShownGround>,
    basins_shown: Mutex<water::ShownBasins>,
    rolled: Mutex<Option<Arc<Roll>>>,
    laid: Arc<ShownPaths>,
    figures: BTreeMap<String, Arc<Joints>>,
    act: Act,
    act_changes: u64,
    hands: acting::Hands,
    /// Counts changes of what the level does not say itself: files and what is laid along paths.
    around: u64,
    /// How often something was asked or done without a cutscene, or with another one.
    asides: u64,
}

/// Everything that decides what the level looks like, apart from the selection, as numbers. What was
/// made of a level stays right for as long as this is the same.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct State {
    moment: u64,
    act: u64,
    around: u64,
}

impl LevelEditor {
    pub fn new(level: LevelDocument) -> Result<Self, EditError> {
        level.validate()?;
        Ok(Self {
            level,
            selection: BTreeSet::new(),
            undo: Vec::new(),
            redo: Vec::new(),
            groups: Vec::new(),
            next_step: 1,
            base: 0,
            saved: Some(0),
            saving: None,
            drag: None,
            gesture: 0,
            stroke: None,
            revision: 0,
            moment: 0,
            moves: VecDeque::new(),
            ground_shown: Mutex::default(),
            basins_shown: Mutex::default(),
            rolled: Mutex::default(),
            laid: Arc::default(),
            figures: BTreeMap::new(),
            act: Act::default(),
            act_changes: 0,
            hands: acting::Hands::default(),
            around: 0,
            asides: 0,
        })
    }

    /// The level as it is now. During a drag it shows the dragged positions.
    pub fn level(&self) -> &LevelDocument {
        &self.level
    }

    /// A number that changes with every edit, undo and redo. Drags and brush
    /// strokes count once they are finished.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// As [`Self::revision`], but every step of a drag or a stroke counts, too.
    pub fn moment(&self) -> u64 {
        self.moment
    }

    /// Another one whenever anything shows another way: the level, what a cutscene does to it, or
    /// the files that it is made of, as far as [`Self::set_figures`] and others said so.
    pub fn state(&self) -> State {
        State {
            moment: self.moment,
            act: self.act_changes,
            around: self.around,
        }
    }

    /// The objects that are elsewhere than in an older state, and all that moves along with them, if
    /// nothing else is different since then. `None` can also mean that nobody knows.
    pub fn moved_since(&self, old: State) -> Option<BTreeSet<u64>> {
        self.moved_among(old, self.roll().all())
    }

    /// [`Self::moved_since`], where all objects are known apart from where they are.
    fn moved_among(&self, old: State, all: &[Listed]) -> Option<BTreeSet<u64>> {
        let now = self.state();
        if (old.act, old.around) != (now.act, now.around) || old.moment > now.moment {
            return None;
        }
        let later = self.moves.iter().filter(|(at, _)| *at > old.moment);
        if later.clone().count() as u64 != now.moment - old.moment {
            return None;
        }
        let mut moved: BTreeSet<u64> = later.flat_map(|(_, ids)| ids).copied().collect();
        if moved.is_empty() {
            return Some(moved);
        }
        // What hangs on a joint can follow a figure that is not above it.
        moved.extend(all.iter().filter(|one| one.hangs).map(|one| one.id));
        loop {
            let before = moved.len();
            for one in all {
                if one.parent.is_some_and(|parent| moved.contains(&parent)) {
                    moved.insert(one.id);
                }
            }
            if moved.len() == before {
                return Some(moved);
            }
        }
    }

    /// Remembers that nothing but the places of these objects changed at this moment.
    fn note_moves(&mut self, ids: Vec<u64>) {
        self.moves.push_back((self.moment, ids));
        if self.moves.len() > MOVES {
            self.moves.pop_front();
        }
    }

    // --- Selection ---------------------------------------------------------

    pub fn selection(&self) -> &BTreeSet<u64> {
        &self.selection
    }

    /// Select these and nothing else. Ids of nothing are left out.
    pub fn select(&mut self, ids: impl IntoIterator<Item = u64>) {
        self.selection = ids.into_iter().filter(|&id| self.exists(id)).collect();
    }

    pub fn toggle_selected(&mut self, id: u64) {
        if !self.selection.remove(&id) && self.exists(id) {
            self.selection.insert(id);
        }
    }

    /// The selection without anything that lies below another selected
    /// object, which moves along by itself.
    pub fn selected_roots(&self) -> Vec<u64> {
        let below = |id: u64| {
            std::iter::successors(self.parent(id), |&above| self.parent(above))
                .any(|above| self.selection.contains(&above))
        };
        self.selection
            .iter()
            .copied()
            .filter(|&id| !below(id))
            .collect()
    }

    // --- Placement ---------------------------------------------------------

    /// Whether `id` is an entity, or a part that a prefab adds.
    pub fn exists(&self, id: u64) -> bool {
        self.local(id).is_some()
    }

    /// An entity of the level, or one that is only there for a cutscene.
    fn entity(&self, id: u64) -> Option<&Entity> {
        let guest = || self.act.guests.get(&id);
        self.level.entities.get(&id).or_else(guest)
    }

    /// The prefab part behind `id`: its instance, node number, node and
    /// override. `None` for entities of the level itself.
    fn part(&self, id: u64) -> Option<(u64, u32, &PrefabNode, Option<&Override>)> {
        let (owner, node) = (id >> 16 & MAX_AUTHORED_ENTITY_ID, (id & 0xffff) as u32);
        if id <= MAX_AUTHORED_ENTITY_ID || prefab_child_id(owner, node) != id {
            return None;
        }
        let Content::Instance(instance) = &self.entity(owner)?.content else {
            return None;
        };
        let part = self.level.prefabs.get(&instance.prefab)?.nodes.get(&node)?;
        part.parent?;
        Some((owner, node, part, instance.overrides.get(&node)))
    }

    /// Every entity, and every part that a prefab adds.
    pub fn objects(&self) -> impl Iterator<Item = u64> + '_ {
        let entities = self.level.entities.keys().chain(self.act.guests.keys());
        entities.flat_map(|&id| self.with_parts(id))
    }

    /// An entity and the parts that its prefab adds.
    fn with_parts(&self, id: u64) -> impl Iterator<Item = u64> + use<'_> {
        let nodes = match self.entity(id).map(|entity| &entity.content) {
            Some(Content::Instance(instance)) => self.level.prefabs.get(&instance.prefab),
            _ => None,
        };
        let parts = (nodes.into_iter().flat_map(|prefab| &prefab.nodes))
            .filter(|(_, node)| node.parent.is_some())
            .map(move |(&node, _)| prefab_child_id(id, node));
        std::iter::once(id).chain(parts)
    }

    /// The prefab copy that `id` is a part of.
    pub fn instance_of(&self, id: u64) -> Option<u64> {
        self.part(id).map(|(owner, ..)| owner)
    }

    /// The object above `id`.
    pub fn parent(&self, id: u64) -> Option<u64> {
        if let Some(entity) = self.entity(id) {
            return entity.parent;
        }
        let (owner, _, part, _) = self.part(id)?;
        let above = prefab_child_id(owner, part.parent?);
        // The prefab's root is the instance itself.
        Some(if self.part(above).is_some() {
            above
        } else {
            owner
        })
    }

    /// The model that `id` shows, if any.
    pub fn model(&self, id: u64) -> Option<&Model> {
        self.component(id, ComponentKind::Model, |c| c.model.as_ref())
    }

    /// One part of an object, as the prefab and the changes of its copy make
    /// it. `get` must read the same part that `kind` names.
    fn component<T>(
        &self,
        id: u64,
        kind: ComponentKind,
        get: impl Fn(&Components) -> Option<&T>,
    ) -> Option<&T> {
        let (components, change) = self.made_of(id)?;
        let kept = change.is_none_or(|change| !change.remove.contains(&kind));
        (change.and_then(|change| get(&change.set))).or_else(|| get(components).filter(|_| kept))
    }

    /// The parts of an object, and what its copy changes about them.
    fn made_of(&self, id: u64) -> Option<(&Components, Option<&Override>)> {
        Some(match self.entity(id).map(|e| &e.content) {
            Some(Content::Own(components)) => (components.as_ref(), None),
            Some(Content::Instance(instance)) => {
                let nodes = &self.level.prefabs.get(&instance.prefab)?.nodes;
                let (node, root) = nodes.iter().find(|(_, node)| node.parent.is_none())?;
                (&root.components, instance.overrides.get(node))
            }
            None => {
                let (_, _, part, change) = self.part(id)?;
                (&part.components, change)
            }
        })
    }

    /// Placement relative to the parent.
    pub fn local(&self, id: u64) -> Option<Transform> {
        if let Some(at) = self.acted_local(id) {
            return Some(at);
        }
        if let Some(entity) = self.entity(id) {
            return Some(entity.transform);
        }
        let (_, _, part, change) = self.part(id)?;
        let mut at = part.transform;
        if let Some(change) = change {
            at.translation = change.position.map_or(at.translation, Vec3::from_array);
            at.rotation = change.rotation.unwrap_or(at.rotation);
            at.scale = change.scale.map_or(at.scale, Vec3::from_array);
        }
        Some(at)
    }

    /// Where `id` stands in the world.
    fn world(&self, id: u64) -> DTransform {
        let space = self.space(id);
        self.local(id).map_or(space, |at| place(space, wide(at)))
    }

    /// Where `id` stands in the world, as the game has it.
    pub fn stands(&self, id: u64) -> Transform {
        let at = self.world(id);
        Transform {
            translation: at.translation.into(),
            rotation: narrow(at.rotation),
            scale: at.scale.into(),
        }
    }

    /// From the object's own space into the world.
    pub fn world_matrix(&self, id: u64) -> DMat4 {
        self.world(id).to_mat4()
    }

    /// Where handles for `id` go: its place and direction in the world, with
    /// its own size.
    pub fn handle(&self, id: u64) -> Option<DTransform> {
        let own = self.local(id)?;
        Some(DTransform {
            scale: own.scale.into(),
            ..self.world(id)
        })
    }

    fn write_local(
        level: &mut LevelDocument,
        id: u64,
        original: Option<(u64, u32, Transform)>,
        to: Transform,
    ) {
        match original {
            None => {
                if let Some(entity) = level.entities.get_mut(&id) {
                    entity.transform = to;
                }
            }
            // A copy only records what differs from its prefab.
            Some((owner, node, from)) => {
                if let Some(Content::Instance(instance)) =
                    level.entities.get_mut(&owner).map(|e| &mut e.content)
                {
                    let change = instance.overrides.entry(node).or_default();
                    change.position =
                        (to.translation != from.translation).then(|| to.translation.to_array());
                    change.rotation = (to.rotation != from.rotation).then_some(to.rotation);
                    change.scale = (to.scale != from.scale).then(|| to.scale.to_array());
                    if *change == Override::default() {
                        instance.overrides.remove(&node);
                    }
                }
            }
        }
    }

    fn original(&self, id: u64) -> Option<(u64, u32, Transform)> {
        self.part(id)
            .map(|(owner, node, part, _)| (owner, node, part.transform))
    }

    /// Place `id` relative to its parent. Parts of a prefab copy change for
    /// that copy only.
    pub fn set_local(&mut self, id: u64, to: Transform) -> Result<(), EditError> {
        if !self.exists(id) {
            return refused(format!("there is no object {id}"));
        }
        let original = self.original(id);
        self.edit("Move", |tx| {
            tx.keep_entity(original.map_or(id, |(owner, ..)| owner));
            Self::write_local(tx.level, id, original, to);
            Ok(())
        })
    }

    // --- Dragging handles --------------------------------------------------

    /// Start moving, turning or scaling the selection. Follow with
    /// [`Self::drag_to`], then [`Self::finish_drag`] or
    /// [`Self::cancel_drag`]. `false` if nothing is selected.
    pub fn begin_drag(&mut self) -> bool {
        self.cancel_live();
        let mut dragged = Vec::new();
        for id in self.selected_roots() {
            let (Some(local), Some(world)) = (self.local(id), self.handle(id)) else {
                continue;
            };
            let space = self.space(id);
            if let Some(into_parent) = space.to_mat4().inverse() {
                dragged.push(Dragged {
                    id,
                    local,
                    world,
                    into_parent,
                    parent_turn: space.rotation,
                    led: self.is_led(id),
                    by_hand: self.hands.at(id),
                });
            }
        }
        if dragged.is_empty() {
            return false;
        }
        self.drag = Some(dragged);
        self.gesture = self.hands.gesture();
        true
    }

    /// What is being dragged and where it was, without what a cutscene leads.
    pub fn dragged(&self) -> Vec<(u64, Transform)> {
        let own = self.drag.iter().flatten().filter(|item| !item.led);
        own.map(|item| (item.id, item.local)).collect()
    }

    pub fn dragging(&self) -> bool {
        self.drag.is_some()
    }

    /// Show the selection as `change` leaves it. The change counts from the
    /// start of the drag, so repeated calls do not add up.
    pub fn drag_to(&mut self, change: &Change) {
        self.moment += 1;
        let Some(dragged) = self.drag.take() else {
            return;
        };
        for item in &dragged {
            if item.led {
                self.put_by_hand(item.id, item.after(change), self.gesture);
                continue;
            }
            let original = self.original(item.id);
            Self::write_local(&mut self.level, item.id, original, item.after(change));
        }
        self.note_drag(&dragged);
        self.drag = Some(dragged);
    }

    /// Parts of prefab copies are left to those that go through everything.
    fn note_drag(&mut self, dragged: &[Dragged]) {
        let own = dragged.iter().filter(|item| !item.led);
        let ids: Vec<u64> = own.map(|item| item.id).collect();
        if ids.iter().all(|id| self.level.entities.contains_key(id)) {
            self.note_moves(ids);
        }
    }

    /// Take back whatever the mouse is still doing.
    pub(crate) fn cancel_live(&mut self) {
        self.cancel_drag();
        self.cancel_stroke();
    }

    pub fn cancel_drag(&mut self) {
        if self.drag.is_some() && self.cancel_by_hand(self.gesture) {
            for item in self.drag.iter().flatten() {
                self.hands.put_back(item.id, item.by_hand);
            }
        }
        self.drop_drag();
    }

    /// What a drag did to the level is not kept.
    fn drop_drag(&mut self) {
        let Some(dragged) = self.drag.take() else {
            return;
        };
        self.moment += 1;
        for item in dragged.iter().filter(|item| !item.led) {
            let original = self.original(item.id);
            Self::write_local(&mut self.level, item.id, original, item.local);
        }
        self.note_drag(&dragged);
    }

    /// Keep the drag as one undo step.
    pub fn finish_drag(&mut self, label: &str) -> Result<(), EditError> {
        let own = self.drag.iter().flatten().filter(|item| !item.led);
        let ends: Vec<_> = own
            .filter_map(|item| Some((item.id, self.original(item.id), self.local(item.id)?)))
            .collect();
        self.drop_drag();
        if ends.is_empty() {
            return Ok(());
        }
        self.edit(label, |tx| {
            for (id, original, to) in ends {
                tx.keep_entity(original.map_or(id, |(owner, ..)| owner));
                Self::write_local(tx.level, id, original, to);
            }
            Ok(())
        })
    }

    // --- History -----------------------------------------------------------

    /// Change the level as one undo step. If `change` fails or leaves an
    /// invalid level, nothing happens. Ends a drag in progress without
    /// keeping it.
    pub fn edit<R>(
        &mut self,
        label: &str,
        change: impl FnOnce(&mut Tx<'_>) -> Result<R, EditError>,
    ) -> Result<R, EditError> {
        self.edit_as(label, None, change)
    }

    /// Like [`Self::edit`], but joins the step before if it has the same
    /// `token`. Use one token for all the steps of a slider or a text field.
    pub fn edit_live<R>(
        &mut self,
        label: &str,
        token: u64,
        change: impl FnOnce(&mut Tx<'_>) -> Result<R, EditError>,
    ) -> Result<R, EditError> {
        self.edit_as(label, Some(token), change)
    }

    fn edit_as<R>(
        &mut self,
        label: &str,
        token: Option<u64>,
        change: impl FnOnce(&mut Tx<'_>) -> Result<R, EditError>,
    ) -> Result<R, EditError> {
        self.cancel_live();
        self.moment += 1;
        let mut tx = Tx {
            level: &mut self.level,
            old: Parts::default(),
            selection: None,
        };
        let result = change(&mut tx).and_then(|value| {
            match tx.old.on_their_own(tx.level) {
                Some(ids) => tx.level.validate_entities(&ids)?,
                None => tx.level.validate()?,
            }
            Ok(value)
        });
        let Tx {
            mut old, selection, ..
        } = tx;
        let value = match result {
            Ok(value) => value,
            Err(error) => {
                old.swap(&mut self.level);
                return Err(error);
            }
        };
        let before = self.selection.clone();
        self.select(selection.unwrap_or_else(|| before.clone()));
        old.drop_unchanged(&self.level);
        if let Some(moved) = old.only_places(&self.level) {
            self.note_moves(moved);
        }
        if old.is_empty() {
            return Ok(value);
        }
        self.revision += 1;
        if let Some(group) = self.groups.last_mut() {
            group.parts.follow(old);
            return Ok(value);
        }
        self.push_step(label, token, old, before);
        Ok(value)
    }

    fn push_step(&mut self, label: &str, token: Option<u64>, old: Parts, before: BTreeSet<u64>) {
        self.redo.clear();
        let id = self.next_step;
        self.next_step += 1;
        let mut step = Step {
            id,
            label: label.to_owned(),
            parts: old,
            bytes: 0,
            selection: before,
            token,
        };
        let kept = [self.saved, self.saving];
        let joins = |last: &mut Step| {
            token.is_some() && last.token == token && !kept.contains(&Some(last.id))
        };
        if let Some(last) = self.undo.pop_if(joins) {
            step.parts.merge(last.parts);
            step.selection = last.selection;
        }
        step.bytes = step.parts.bytes(&self.level);
        self.undo.push(step);
        self.trim();
    }

    /// Collect all edits from here on as one step. Groups can be in each other: the outermost one
    /// becomes the step. Ends a drag in progress without keeping it.
    pub fn begin_group(&mut self) {
        self.cancel_live();
        self.groups.push(Group {
            parts: Parts::default(),
            selection: self.selection.clone(),
            saved: None,
        });
    }

    /// Whether edits are being collected. Nothing can be undone until that is over.
    pub fn grouping(&self) -> bool {
        !self.groups.is_empty()
    }

    /// Make the edits since [`Self::begin_group`] one step, which joins the step before if it has
    /// the same `token`. `true` if they changed anything.
    pub fn finish_group(&mut self, label: &str, token: Option<u64>) -> bool {
        self.cancel_live();
        let Some(mut group) = self.groups.pop() else {
            return false;
        };
        group.parts.drop_unchanged(&self.level);
        let changed = !group.parts.is_empty();
        if let Some(outer) = self.groups.last_mut() {
            outer.parts.follow(group.parts);
            outer.saved = group.saved.or(outer.saved);
            return changed;
        }
        if changed {
            self.push_step(label, token, group.parts, group.selection);
        } else {
            self.next_step += 1;
        }
        if let Some(saved) = group.saved {
            // What is on the disk is either how it is now, or something in the middle of the step.
            self.saved = (saved == self.revision).then(|| self.current_step());
        }
        changed
    }

    /// Put everything back as it was at [`Self::begin_group`].
    pub fn abort_group(&mut self) {
        self.cancel_live();
        let Some(mut group) = self.groups.pop() else {
            return;
        };
        group.parts.swap(&mut self.level);
        self.selection = group.selection;
        self.moment += 1;
        if !group.parts.is_empty() {
            self.revision += 1;
        }
        if let Some(outer) = self.groups.last_mut() {
            outer.saved = group.saved.or(outer.saved);
            return;
        }
        // Somebody may have remembered the number of the step that this would have been.
        self.next_step += 1;
        if group.saved.is_some() {
            self.saved = None;
        }
    }

    fn trim(&mut self) {
        let mut bytes: usize = self.undo.iter().map(|step| step.bytes).sum();
        // The newest step always stays.
        while self.undo.len() > 1 && (self.undo.len() > MAX_STEPS || bytes > MAX_BYTES) {
            let oldest = self.undo.remove(0);
            bytes -= oldest.bytes;
            self.base = oldest.id;
        }
    }

    pub fn undo_label(&self) -> Option<&str> {
        self.undo.last().map(|step| step.label.as_str())
    }

    pub fn redo_label(&self) -> Option<&str> {
        self.redo.last().map(|step| step.label.as_str())
    }

    /// Take back the last step, or the drag or stroke in progress. `false` if there is
    /// nothing to take back.
    pub fn undo(&mut self) -> bool {
        if self.drag.is_some() || self.stroke.is_some() {
            self.cancel_live();
            return true;
        }
        if self.grouping() {
            return false;
        }
        let Some(step) = self.undo.pop() else {
            return false;
        };
        let step = self.swap_step(step);
        self.redo.push(step);
        true
    }

    pub fn redo(&mut self) -> bool {
        self.cancel_live();
        if self.grouping() {
            return false;
        }
        let Some(step) = self.redo.pop() else {
            return false;
        };
        let step = self.swap_step(step);
        self.undo.push(step);
        true
    }

    /// Forget the steps made with `token`, as if they had never happened. For
    /// a slider that is let go with Escape. `false` if the last step has
    /// another token.
    pub fn take_back(&mut self, token: u64) -> bool {
        let led = self.cancel_by_hand(token);
        if self.grouping() {
            return led;
        }
        let Some(step) = self.undo.pop_if(|last| last.token == Some(token)) else {
            return led;
        };
        self.swap_step(step);
        true
    }

    fn swap_step(&mut self, mut step: Step) -> Step {
        step.parts.swap(&mut self.level);
        std::mem::swap(&mut step.selection, &mut self.selection);
        self.revision += 1;
        self.moment += 1;
        if let Some(moved) = step.parts.only_places(&self.level) {
            self.note_moves(moved);
        }
        // The step is over once it was undone. Later edits start a new one.
        step.token = None;
        step
    }

    fn current_step(&self) -> u64 {
        self.undo.last().map_or(self.base, |step| step.id)
    }

    /// The number of the last step, which no other has.
    pub fn last_step(&self) -> u64 {
        self.current_step()
    }

    /// The number of the step that [`Self::redo`] does again.
    pub fn undone_step(&self) -> Option<u64> {
        self.redo.last().map(|step| step.id)
    }

    /// The step that what is done now belongs to.
    pub fn coming_step(&self) -> u64 {
        match self.grouping() {
            true => self.next_step,
            false => self.current_step(),
        }
    }

    /// The steps since this one that count, and can still be undone.
    pub fn steps_after(&self, id: u64) -> Vec<u64> {
        let steps = self.undo.iter().map(|step| step.id);
        steps.filter(|step| *step > id).collect()
    }

    /// The level right before and right after a step that can still be undone.
    pub fn around(&self, id: u64) -> Option<[LevelDocument; 2]> {
        let at = self.undo.iter().position(|step| step.id == id)?;
        let mut before = self.level.clone();
        let mut after = None;
        for (i, step) in self.undo.iter().enumerate().skip(at).rev() {
            if i == at {
                after = Some(before.clone());
            }
            step.parts.clone().swap(&mut before);
        }
        Some([before, after?])
    }

    /// Whether a step counts, so that it was not undone.
    pub fn has_step(&self, id: u64) -> bool {
        id <= self.base || self.undo.iter().any(|step| step.id == id)
    }

    /// Whether the level differs from what was last saved.
    pub fn is_dirty(&self) -> bool {
        let mut groups = self.groups.iter().rev();
        if let Some(saved) = groups.find_map(|group| group.saved) {
            return saved != self.revision;
        }
        self.saved != Some(self.current_step())
            || self.groups.iter().any(|group| !group.parts.is_empty())
    }

    /// Count the level as changed until it is saved, as when it is new.
    pub fn mark_unsaved(&mut self) {
        self.groups.iter_mut().for_each(|group| group.saved = None);
        self.saved = None;
    }

    /// Take over sizes and hashes of files that changed on disk, and files that
    /// they need now. This is no step: the files stay as they are when a step
    /// is taken back.
    pub(crate) fn refresh_assets(&mut self, assets: BTreeMap<String, Asset>) {
        self.around += 1;
        for (name, asset) in assets {
            let known = self
                .level
                .assets
                .entry(name)
                .or_insert_with(|| asset.clone());
            // Only the ground is written by the editor itself, and maybe to another place.
            if known.path == asset.path || asset.kind == AssetKind::Ground {
                *known = asset;
            }
        }
    }

    /// Goes on after files were moved. `new_path` says where to, and `now` is the level as it is
    /// on the disk since then. All steps know the files under their new paths afterwards. This
    /// is no step either, and moving the files back is another call.
    ///
    /// `false` if anything else in the level is different, or something is just being dragged.
    /// Nothing has changed then.
    pub(crate) fn follow(
        &mut self,
        now: &LevelDocument,
        new_path: &dyn Fn(&str) -> Option<String>,
    ) -> bool {
        if self.drag.is_some() || self.stroke.is_some() || self.grouping() {
            return false;
        }
        // The file at this path, if it changed because it names one that was moved.
        let on_disk: BTreeMap<&str, &Asset> = (now.assets.values())
            .map(|asset| (asset.path.as_str(), asset))
            .collect();
        let follow = |asset: &mut Asset| {
            if let Some(new) = new_path(&asset.path) {
                asset.path = new;
            }
            if let Some(known) = on_disk.get(asset.path.as_str())
                && known.kind == asset.kind
            {
                asset.clone_from(known);
            }
        };
        let mut assets = self.level.assets.clone();
        assets.values_mut().for_each(follow);
        let before = std::mem::replace(&mut self.level.assets, assets);
        if self.level != *now {
            self.level.assets = before;
            return false;
        }
        for step in self.undo.iter_mut().chain(&mut self.redo) {
            step.parts.assets.values_mut().flatten().for_each(follow);
        }
        self.revision += 1;
        self.moment += 1;
        true
    }

    /// Tells the steps where files are that were moved, and that the level itself does not use
    /// now. A step can bring them back.
    pub fn steps_follow(&mut self, new_path: &dyn Fn(&str) -> Option<String>) {
        for step in self.undo.iter_mut().chain(&mut self.redo) {
            for asset in step.parts.assets.values_mut().flatten() {
                if let Some(new) = new_path(&asset.path) {
                    asset.path = new;
                }
            }
        }
    }

    pub fn mark_saved(&mut self) {
        if let Some(group) = self.groups.last_mut() {
            group.saved = Some(self.revision);
            return;
        }
        self.saved = Some(self.current_step());
    }

    /// The step that the level now has last, for [`Self::end_saving`]. Later edits do not join it.
    pub(crate) fn begin_saving(&mut self) -> u64 {
        let step = self.current_step();
        self.saving = Some(step);
        step
    }

    /// The level as it was after that step is saved, or none.
    pub(crate) fn end_saving(&mut self, saved: Option<u64>) {
        self.saving = None;
        self.saved = saved.or(self.saved);
    }
}

impl Dragged {
    /// Only differences are taken into the parent's space. A drag back to the
    /// start therefore gives exactly the start again, without rounding.
    fn after(&self, change: &Change) -> Transform {
        let world = change.apply(self.world);
        let mut to = self.local;
        let by = self
            .into_parent
            .transform_vec(world.translation - self.world.translation);
        let place: DVec3 = to.translation.into();
        to.translation = (place + by).into();
        match change {
            Change::Rotate { angle, .. } if *angle != 0.0 => {
                to.rotation = narrow(self.parent_turn.inverse() * world.rotation);
            }
            Change::Scale { factors, .. } => {
                let scale: DVec3 = to.scale.into();
                to.scale = (scale * *factors).into();
            }
            Change::Move(_) | Change::Rotate { .. } => {}
        }
        to
    }
}

/// Places `local` in the space of `parent` by the game's rule, which leaves
/// out the shear under a stretched and turned parent.
fn place(parent: DTransform, local: DTransform) -> DTransform {
    DTransform::new(
        parent.transform_point(local.translation),
        (parent.rotation * local.rotation).normalize(),
        times(parent.scale, local.scale),
    )
}

/// The opposite of [`place`]. `None` if the parent has no size on an axis.
fn unplace(parent: DTransform, world: DTransform) -> Option<DTransform> {
    let back = parent.rotation.conjugate();
    let shrink = DVec3::from_array(parent.scale.to_array().map(f64::recip));
    let from_parent = back.rotate_vec(world.translation - parent.translation);
    shrink.is_finite().then(|| {
        DTransform::new(
            times(from_parent, shrink),
            (back * world.rotation).normalize(),
            times(world.scale, shrink),
        )
    })
}

fn times(a: DVec3, b: DVec3) -> DVec3 {
    DVec3::new(a.x * b.x, a.y * b.y, a.z * b.z)
}

fn wide(at: Transform) -> DTransform {
    let turn = at.rotation;
    let turn = DQuat::new(turn.w.into(), turn.x.into(), turn.y.into(), turn.z.into());
    DTransform::new(at.translation.into(), turn.normalize(), at.scale.into())
}

fn narrow(turn: DQuat) -> Quat {
    let turn = turn.normalize();
    Quat::new(turn.w as f32, turn.x as f32, turn.y as f32, turn.z as f32)
}
