//! Worlds that are loaded in parts, and layers.
//!
//! What belongs together is loaded together: an outermost entity and everything that hangs on it.
//! Such a group is either in the world or asleep. A group that sleeps is in no list of the game but
//! the one here. Around everybody who plays, and a little ahead of them, groups wake up; far from
//! everybody they are put away. What differs from the level file by then is kept.
//!
//! Files are read and shapes are built by the crew. What is left for the game step has a budget.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use foundation::transform::Transform;
use foundation::vec::Vec3;
use game_script::{
    EntityId, Event, GameHost as _, GraphValue, KeptScript, LoadCenter, LoadPoint, LogLevel,
    Pedals, PlayerId, ScriptBinding, ScriptRuntime,
};
use live_link::level_document::{
    Body, FIRST_RUNTIME_ENTITY_ID, LevelDocument, Parts, PrefabInstance, ResolvedEntity,
};

use super::assets::{Need, needs};
use super::kept::{Kept, Member};
use super::laid::spawned_as;
use super::map::{Area, Cell, Home, Map, cell_of, places};
use super::memory::Memory;
use super::models::Animation;
use super::net::party::Sleep;
use super::solid::{Arrived, Key, SolidGround, Stander, Wait, could_fall};
use super::state::{STEP, TERRAIN_ENTITY, World};

/// Steps between two looks at what is near.
const LOOK_EVERY: u32 = 6;
/// Seconds of movement that are loaded ahead.
const AHEAD: f32 = 2.0;
/// Whoever is faster, in metres per second, was put there and does not go on like that.
const LEAP: f32 = 300.0;
/// Whoever is put further away than this many metres may be where nothing is loaded.
const JUMP: f32 = 8.0;
/// Things to collide with that are nearer than this many metres have to be there before time goes
/// on, or somebody falls through them.
const NEAR: f32 = 48.0;
/// Time per frame for waking up and putting away. Physics needs about as much again for what came.
const BUDGET: Duration = Duration::from_millis(1);
/// Seconds of movement for which there is ground under things that could fall.
const SOON: f32 = 0.5;
/// Tiles of ground per step, besides those that something stands on.
const TILES_PER_STEP: usize = 2;
/// Events that wait for an entity that sleeps.
const MOST_EVENTS: usize = 16;
/// Slower than this counts as standing still, in metres per second.
const STILL: f32 = 0.01;

/// Scripts to start, some of which were there before.
pub type Scripts = Vec<(EntityId, ScriptBinding, Option<KeptScript>)>;

/// How a world that is loaded in parts does.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PartsReport {
    /// Groups of entities that are loaded, that sleep, and that are about to come.
    pub awake: usize,
    pub asleep: usize,
    pub coming: usize,
    /// How many have come and gone since the level began.
    pub woken: u64,
    pub put_away: u64,
    /// Groups that keep something the level does not know.
    pub kept: usize,
    /// Models in memory, and their bytes.
    pub models: usize,
    pub bytes: usize,
    /// Tiles of large ground that can be stood on.
    pub ground: usize,
    /// How often time had to stand still because something near was missing.
    pub held: u64,
    /// The longest time that one frame spent on this.
    pub longest: Duration,
    /// What the last frame spent on it.
    pub last: Duration,
}

/// Something that keeps its surroundings loaded.
#[derive(Clone, Copy, Debug)]
struct Source {
    at: Vec3,
    /// Where it will be soon.
    ahead: Vec3,
    reach: f32,
}

impl Source {
    fn away(&self, area: &Area) -> f32 {
        area.distance(self.at).min(area.distance(self.ahead))
    }
}

#[derive(Debug)]
struct Coming {
    root: EntityId,
    distance: f32,
    /// Whether it may be missing for a while even if it is near.
    can_wait: bool,
    /// Once it was looked up.
    group: Option<(Vec<ResolvedEntity>, Vec<Need>)>,
    /// Places where it has something that could fall, known by then too. Only for ground that
    /// comes in tiles.
    stands: Vec<Vec3>,
}

#[derive(Debug, Default)]
pub struct Stream {
    parts: Option<Parts>,
    /// Whether files may arrive later than they are needed far away. Otherwise everything waits for
    /// them, and the same input gives the same game.
    smooth: bool,
    pub layers: BTreeMap<String, bool>,
    /// Layers that were switched on a moment ago.
    fresh: BTreeSet<String>,
    /// Outermost entities of the groups that sleep.
    asleep: BTreeMap<EntityId, Home>,
    cells: BTreeMap<Cell, BTreeSet<EntityId>>,
    /// Those that sleep and belong to no square.
    others: BTreeSet<EntityId>,
    /// Groups in the world that may be put away.
    awake: BTreeSet<EntityId>,
    /// The prefabs of groups in the world that were spawned.
    spawned: BTreeMap<EntityId, String>,
    pub kept: BTreeMap<EntityId, Arc<Kept>>,
    events: BTreeMap<EntityId, Vec<Event>>,
    /// Groups of the level that were destroyed.
    pub gone: BTreeSet<EntityId>,
    /// Groups that are gone or not where they were, since somebody asked.
    pub changed: BTreeSet<EntityId>,
    /// Groups that could not be loaded, and why, each reason once.
    broken: BTreeSet<EntityId>,
    pub(super) told: BTreeSet<String>,
    pinned: BTreeSet<EntityId>,
    points: BTreeMap<String, (EntityId, LoadPoint)>,
    sources: Vec<Source>,
    /// Where the sources were at the last look.
    before: BTreeMap<Option<EntityId>, Vec3>,
    coming: Vec<Coming>,
    going: Vec<EntityId>,
    /// Where the next look at the groups in the world goes on.
    next: EntityId,
    steps: u32,
    /// Groups that the server sent and that wait for their files.
    pub held: usize,
    /// Something happened that should be looked at now.
    hurry: bool,
    /// All groups in the world have to be looked at, not only some.
    all: bool,
    spent: Duration,
    /// Of this, for tiles of large ground, until somebody asks.
    on_ground: Duration,
    report: PartsReport,
}

impl Stream {
    pub fn new(document: &LevelDocument, smooth: bool) -> Self {
        Self {
            parts: document.world.parts,
            smooth,
            layers: document.world.layers.clone(),
            hurry: true,
            ..Self::default()
        }
    }

    /// Somebody may need the world at another place at once.
    pub fn look_soon(&mut self) {
        self.hurry = true;
    }

    /// Something was put somewhere else.
    pub fn moved(&mut self, from: Vec3, to: Vec3) {
        self.hurry |= (to - from).length() > JUMP;
    }

    /// For a world that is told by another computer what is in it. Call it once in every step.
    pub fn is_time_to_look(&mut self) -> bool {
        self.steps += 1;
        self.hurry || self.steps.is_multiple_of(LOOK_EVERY)
    }

    /// What was spent on tiles of large ground since the last call.
    pub fn take_ground_time(&mut self) -> Duration {
        std::mem::take(&mut self.on_ground)
    }

    /// The places that keep their surroundings loaded, and how far.
    pub fn seen_from(&self) -> impl Iterator<Item = (Vec3, f32)> + '_ {
        let sources = self.sources.iter();
        sources.flat_map(|source| [source.at, source.ahead].map(|at| (at, source.reach)))
    }

    pub fn is_smooth(&self) -> bool {
        self.smooth
    }

    /// Everything is as it was. The groups are put into the world with the others.
    pub fn recall(&mut self, document: &LevelDocument, memory: &Memory) {
        for (name, on) in &memory.layers {
            if let Some(layer) = self.layers.get_mut(name) {
                *layer = *on;
            }
        }
        self.gone.clone_from(&memory.gone);
        for (root, kept) in &memory.groups {
            let exists = match &kept.prefab {
                Some(prefab) => document.prefabs.contains_key(prefab),
                None => document.entities.contains_key(root),
            };
            if !exists {
                continue;
            }
            self.kept.insert(*root, kept.clone());
            if kept.prefab.is_some() {
                let home = self.home(None, kept.at, kept.at);
                self.lay_down(*root, home);
            }
        }
    }

    /// Whether anything ever sleeps.
    fn is_active(&self) -> bool {
        self.parts.is_some() || !self.layers.is_empty()
    }

    pub fn is_on(&self, layer: Option<&String>) -> bool {
        layer.is_none_or(|layer| self.layers.get(layer) != Some(&false))
    }

    /// Where a group is that stands at a place now and had `home` in the level.
    fn home(&self, home: Option<Home>, from: Vec3, at: Vec3) -> Home {
        match (home, self.parts) {
            (Some(Home::Always), _) | (_, None) => Home::Always,
            (Some(Home::Wide(area)), _) => {
                let by = [at.x - from.x, at.z - from.z];
                let moved = |end: [f32; 2]| std::array::from_fn(|i| end[i] + by[i]);
                Home::Wide(Area {
                    low: moved(area.low),
                    high: moved(area.high),
                })
            }
            (_, Some(parts)) => Home::Cell(cell_of(at, parts.cell)),
        }
    }

    pub fn lay_down(&mut self, root: EntityId, home: Home) {
        self.asleep.insert(root, home);
        match home {
            Home::Cell(cell) => self.cells.entry(cell).or_default().insert(root),
            _ => self.others.insert(root),
        };
    }

    /// Where a group is that sleeps.
    pub fn home_of(&self, root: EntityId) -> Option<Home> {
        self.asleep.get(&root).copied()
    }

    pub fn asleep_in(&self, cell: Cell) -> impl Iterator<Item = EntityId> {
        self.cells.get(&cell).into_iter().flatten().copied()
    }

    pub fn sleeps_in(&self, cell: Cell) -> bool {
        self.cells.contains_key(&cell)
    }

    /// Whether a group sleeps that would be there if somebody were near.
    pub fn misses(&self, root: EntityId, map: &Map) -> bool {
        self.asleep.contains_key(&root) && !self.is_gone(root, map)
    }

    pub fn misses_in(&self, cell: Cell, map: &Map) -> bool {
        self.asleep_in(cell).any(|root| self.misses(root, map))
    }

    /// Whether a group is not there even for somebody near.
    pub fn is_gone(&self, root: EntityId, map: &Map) -> bool {
        let layer = map.group(root).and_then(|group| group.layer.as_ref());
        self.gone.contains(&root) || self.broken.contains(&root) || !self.is_on(layer)
    }

    /// Takes a group out of the lists of those that sleep.
    pub fn pick_up(&mut self, root: EntityId) {
        match self.asleep.remove(&root) {
            Some(Home::Cell(cell)) => {
                if let Some(all) = self.cells.get_mut(&cell) {
                    all.remove(&root);
                    if all.is_empty() {
                        self.cells.remove(&cell);
                    }
                }
            }
            Some(_) => {
                self.others.remove(&root);
            }
            None => {}
        }
    }

    pub fn new_frame(&mut self) {
        self.report.longest = self.report.longest.max(self.spent);
        self.spent = Duration::ZERO;
    }

    /// Everything is in the world from now on whoever is near.
    fn follow(&mut self, root: EntityId, home: Option<Home>, layered: bool) {
        if layered || (self.parts.is_some() && home != Some(Home::Always)) {
            self.awake.insert(root);
        }
    }

    pub fn was_spawned(&mut self, root: EntityId, prefab: &str) {
        self.spawned.insert(root, prefab.to_owned());
        self.follow(root, None, false);
    }

    /// An entity of the world was destroyed.
    pub fn destroyed(&mut self, id: EntityId, outermost: bool) {
        if !outermost {
            return;
        }
        if id < FIRST_RUNTIME_ENTITY_ID {
            self.gone.insert(id);
            self.changed.insert(id);
        }
        self.awake.remove(&id);
        self.spawned.remove(&id);
        self.pinned.remove(&id);
        self.points.retain(|_, (by, _)| *by != id);
    }
}

/// The ids of a copy that was spawned.
fn spawned_ids(document: &LevelDocument, root: EntityId, prefab: &str) -> std::ops::Range<u64> {
    let prefab = spawned_as(document, prefab);
    let count = document.prefabs.get(&*prefab).map_or(1, |p| p.nodes.len());
    root..root + count as u64
}

/// A copy of a prefab as `World::spawn` makes it, at the origin.
pub fn copy_of(
    document: &LevelDocument,
    root: EntityId,
    prefab: &str,
) -> Result<Vec<ResolvedEntity>, String> {
    let instance = PrefabInstance {
        prefab: spawned_as(document, prefab).into_owned(),
        overrides: BTreeMap::new(),
    };
    let mut next = root;
    let mut child_id = |_| {
        next += 1;
        next
    };
    let group = document.instantiate(&instance, root, &mut child_id, Transform::IDENTITY);
    let mut group = group.map_err(|e| e.to_string())?;
    for entity in &mut group {
        entity.prefab = Some(prefab.to_owned());
    }
    Ok(group)
}

/// What a group needs from files where it stands.
pub fn needs_of(group: &[ResolvedEntity]) -> Vec<Need> {
    let places = places(&group.iter().collect::<Vec<_>>());
    needs(group, |entity| {
        places.get(&entity.id).map_or(Vec3::ONE, |at| at.scale)
    })
}

/// Gives scripts to the runtime.
pub fn start_scripts(runtime: &mut ScriptRuntime, scripts: Scripts) {
    for (id, binding, kept) in scripts {
        match kept {
            Some(kept) => runtime.bring_back(id, binding, kept),
            None => runtime.attach(id, binding),
        }
    }
}

impl World {
    /// Puts the level into the world as far as it is always there, and everything else to sleep.
    pub(super) fn fill(&mut self) -> Result<Scripts, String> {
        let level = self.level.clone();
        self.add_ground(&level)?;
        let mut other = BTreeSet::new();
        let mut again = Vec::new();
        for (root, group) in level.map.groups() {
            let known = self.stream.gone.contains(&root) || self.stream.asleep.contains_key(&root);
            // What is in a layer comes to players from the server.
            let here = self.party.side.server || group.layer.is_none();
            let on = here && self.stream.is_on(group.layer.as_ref());
            let was = level
                .document
                .world
                .layers
                .get(group.layer.as_deref().unwrap_or_default());
            if known {
                other.insert(root);
            } else if group.home != Home::Always || !on {
                self.stream.lay_down(root, group.home);
                other.insert(root);
            } else if self.stream.kept.contains_key(&root) || was == Some(&false) {
                // Not as the level has it.
                other.insert(root);
                again.push(root);
            }
            if !other.contains(&root) || again.last() == Some(&root) {
                let layered = group.layer.is_some();
                self.stream.follow(root, Some(group.home), layered);
                if layered && !other.contains(&root) && self.party.tells() {
                    let woke = Sleep::Woke(root, None, BTreeSet::new());
                    self.party.news.sleep.push(woke);
                    self.party.news.changed.insert(root);
                }
            }
        }
        let start = if other.is_empty() {
            level.entities.clone()
        } else {
            let root = |entity: &&ResolvedEntity| {
                let root = level.map.root_of(&level.document, entity.id);
                root.is_none_or(|root| !other.contains(&root))
            };
            level.entities.iter().filter(root).cloned().collect()
        };
        let mut scripts = self.add(start)?;
        // Without parts, what was spawned is there from the start as well.
        let spawned = self.stream.asleep.range(FIRST_RUNTIME_ENTITY_ID..);
        let spawned = spawned.filter(|(_, home)| **home == Home::Always);
        again.extend(spawned.map(|(root, _)| *root));
        for root in again {
            let group = self.look_up(root)?;
            for need in &group.1 {
                self.assets.fetch(need)?;
            }
            scripts.extend(self.wake(root, group.0)?);
        }
        Ok(scripts)
    }

    /// How the world does that is loaded in parts.
    pub fn parts_report(&self) -> PartsReport {
        let stream = &self.stream;
        PartsReport {
            awake: stream.awake.len(),
            asleep: stream.asleep.len(),
            coming: stream.coming.len(),
            kept: stream.kept.len(),
            models: self.assets.models().count(),
            bytes: self.assets.bytes(),
            ground: self.solid.as_ref().map_or(0, SolidGround::len),
            longest: stream.report.longest.max(stream.spent),
            last: stream.spent,
            ..stream.report
        }
    }

    /// Begins counting again.
    pub fn reset_parts_report(&mut self) {
        self.stream.report = PartsReport::default();
        self.stream.spent = Duration::ZERO;
    }

    /// Wakes up what is near and puts away what is far. Returns whether time can go on: false if
    /// something near is still on its way.
    pub(super) fn stream(&mut self, scripts: &mut ScriptRuntime) -> bool {
        profiler::zone!("level parts");
        let active = self.stream.is_active();
        if !active && self.solid.is_none() {
            return true;
        }
        let begin = Instant::now();
        let limit = match self.stream.smooth {
            true => BUDGET.saturating_sub(self.stream.spent),
            false => Duration::MAX,
        };
        self.assets.collect();
        let looks = self.stream.hurry || self.stream.steps.is_multiple_of(LOOK_EVERY);
        if looks && active {
            self.look_around(scripts);
        }
        let wait = match self.stream.smooth {
            true => Wait::Never,
            false => Wait::Always,
        };
        let stands = self.follow_ground(scripts, looks, wait);
        self.stream.steps += 1;
        while begin.elapsed() < limit
            && let Some(root) = self.stream.going.pop()
        {
            // It may have been destroyed or have come back since.
            if self.entities.get(root).is_some() && self.is_far(root) {
                self.put_away(root, scripts);
            }
        }
        let mut missing = !stands;
        let mut later = Vec::new();
        for mut coming in std::mem::take(&mut self.stream.coming) {
            let near = coming.distance <= NEAR && !coming.can_wait;
            if !near && begin.elapsed() >= limit {
                later.push(coming);
                continue;
            }
            match self.bring(&mut coming) {
                Ok(true) => {
                    if let Some((group, _)) = coming.group.take() {
                        match self.wake(coming.root, group) {
                            Ok(new) => start_scripts(scripts, new),
                            Err(error) => self.give_up(coming.root, &error),
                        }
                    }
                }
                Ok(false) => {
                    let solid = coming.group.as_ref().is_some_and(|(group, _)| {
                        group
                            .iter()
                            .any(|entity| entity.components.collider.is_some())
                    });
                    missing |= near && solid;
                    later.push(coming);
                }
                Err(error) => self.give_up(coming.root, &error),
            }
        }
        self.stream.coming = later;
        self.assets.end_step();
        self.stream.report.held += u64::from(missing);
        self.stream.spent += begin.elapsed();
        !missing
    }

    /// Whether everything is there that a group needs.
    fn bring(&mut self, coming: &mut Coming) -> Result<bool, String> {
        if coming.group.is_none() {
            coming.group = Some(self.look_up(coming.root)?);
            if self.solid.is_some() {
                coming.stands = self.stands_of(coming.root)?;
            }
        }
        let Some((_, needs)) = &coming.group else {
            return Ok(false);
        };
        let ready = self.files_ready(needs)?;
        let mut stands = true;
        if let Some(solid) = &mut self.solid {
            for at in &coming.stands {
                stands &= solid.holds(*at, &self.crew);
            }
            if !stands && !self.stream.smooth {
                stands = self.settle_ground(Wait::Always);
            }
        }
        Ok(ready && stands)
    }

    /// Whether these are in memory. In a game that does not have to be smooth, they are then.
    pub(super) fn files_ready(&mut self, needs: &[Need]) -> Result<bool, String> {
        let mut ready = true;
        for need in needs {
            if self.stream.smooth {
                ready &= self.assets.ready(need)?;
            } else {
                self.assets.fetch(need)?;
            }
        }
        Ok(ready)
    }

    /// Where a group has something that could fall.
    fn stands_of(&self, root: EntityId) -> Result<Vec<Vec3>, String> {
        let group = self.as_kept(root)?;
        let places = places(&group.iter().collect::<Vec<_>>());
        let falls = group.iter().filter(|entity| {
            let collider = entity.components.collider.as_ref();
            collider.is_some_and(|collider| could_fall(collider.body))
        });
        let places = falls.filter_map(|entity| places.get(&entity.id));
        Ok(places.map(|at| at.translation).collect())
    }

    /// Keeps tiles of the ground around everybody who needs them. Returns whether there is enough
    /// to stand on.
    pub(super) fn follow_ground(
        &mut self,
        scripts: &ScriptRuntime,
        looks: bool,
        wait: Wait,
    ) -> bool {
        if self.solid.is_none() {
            return true;
        }
        let begin = Instant::now();
        if looks {
            // Computers of guests do not look around themselves.
            if !self.stream.is_active() || !self.party.side.server {
                self.stream.sources = self.sources(scripts);
                self.stream.hurry = false;
            }
            let sources = self.stream.sources.iter().map(|source| Stander {
                at: source.at,
                ahead: source.ahead,
                near: Some(NEAR),
            });
            let bodies = self.bodies.standers().map(|(at, velocity)| Stander {
                at,
                ahead: at + velocity * SOON,
                near: None,
            });
            let walkers = self.walk_standers().map(|at| Stander {
                at,
                ahead: at,
                near: None,
            });
            let standers: Vec<_> = sources.chain(bodies).chain(walkers).collect();
            let coming = self.stream.coming.iter().flat_map(|c| &c.stands);
            let waiting: Vec<_> = coming.copied().collect();
            if let Some(solid) = &mut self.solid {
                let gone = solid.look(&standers, &waiting, &self.crew);
                self.change_ground(&gone, &Vec::new());
            }
        }
        let enough = self.settle_ground(wait);
        self.stream.on_ground += begin.elapsed();
        enough
    }

    /// Takes tiles of the ground that are ready.
    fn settle_ground(&mut self, wait: Wait) -> bool {
        let Some(solid) = &mut self.solid else {
            return true;
        };
        let mut problems = Vec::new();
        let new = solid.take(TILES_PER_STEP, wait, &mut problems);
        let enough = solid.is_enough();
        self.change_ground(&[], &new);
        for problem in problems {
            self.complain(&format!("the ground: {problem}"));
        }
        enough
    }

    fn change_ground(&mut self, gone: &[Key], new: &Arrived) {
        if let Err(error) = self.bodies.change_ground(TERRAIN_ENTITY, gone, new) {
            self.complain(&format!("the ground: {error}"));
        }
    }

    /// The entities of a group that sleeps, and what they need.
    pub(super) fn look_up(
        &self,
        root: EntityId,
    ) -> Result<(Vec<ResolvedEntity>, Vec<Need>), String> {
        let group = self.left_of(root)?;
        let needs = needs_of(&group);
        Ok((group, needs))
    }

    /// The entities of a group that are still there, at the places where they began.
    fn left_of(&self, root: EntityId) -> Result<Vec<ResolvedEntity>, String> {
        let level = &self.level;
        let kept = self.stream.kept.get(&root);
        let mut group = match kept.and_then(|kept| kept.prefab.as_deref()) {
            Some(prefab) => copy_of(&level.document, root, prefab)?,
            None => level.map.resolve(&level.document, root)?,
        };
        if let Some(kept) = kept {
            group.retain(|entity| !kept.missing.contains(&entity.id));
        }
        Ok(group)
    }

    /// The same, at the places where they were when the group was put away.
    pub(super) fn as_kept(&self, root: EntityId) -> Result<Vec<ResolvedEntity>, String> {
        let group = self.left_of(root)?;
        Ok(match self.stream.kept.get(&root) {
            Some(kept) => group
                .into_iter()
                .map(|entity| placed(entity, kept))
                .collect(),
            None => group,
        })
    }

    /// A group cannot be loaded. The game goes on without it.
    fn give_up(&mut self, root: EntityId, error: &str) {
        self.stream.broken.insert(root);
        self.complain(error);
    }

    /// Says something that is wrong once.
    pub(super) fn complain(&mut self, error: &str) {
        if self.stream.told.insert(error.to_owned()) {
            self.log(LogLevel::Error, error);
        }
    }

    /// Says once what somebody may want to know who makes the level.
    pub(super) fn warn(&mut self, warning: &str) {
        if self.stream.told.insert(warning.to_owned()) {
            self.log(LogLevel::Warning, warning);
        }
    }

    /// Puts a group into the world that slept, as it was when it was put away.
    fn wake(&mut self, root: EntityId, group: Vec<ResolvedEntity>) -> Result<Scripts, String> {
        let kept = self.stream.kept.get(&root).cloned().unwrap_or_default();
        let mut starts = Vec::new();
        let group = group.into_iter().map(|entity| {
            let start = entity.transform;
            let entity = placed(entity, &kept);
            if entity.transform != start {
                starts.push((entity.id, start));
            }
            entity
        });
        let group = group.collect();
        let mut scripts = self.add(group)?;
        for (id, start) in starts {
            if let Some(entity) = self.entities.get_mut(id) {
                entity.set_start(start);
            }
        }
        for (id, member) in &kept.members {
            // A level that was changed since may have other pieces. Then it is whole again.
            if let Some(broken) = &member.broken {
                match self.bodies.restore_broken(*id, broken) {
                    Ok(()) => self.walk_broken(*id),
                    Err(why) => {
                        let text = format!("entity {id} is whole again: {why}");
                        self.log(LogLevel::Warning, &text);
                    }
                }
            }
            if let Some(joint) = &member.joint {
                self.restore_joint(*id, joint);
            }
            if member.tie.is_some() {
                let start = self.entities.get(*id).map(|entity| entity.local());
                let local = member.place.or(start).unwrap_or(Transform::IDENTITY);
                self.tie_as_told(*id, member.tie.as_ref(), local);
            }
            if let Some(limp) = &member.limp {
                self.restore_limp(*id, limp)?;
            }
            if let Some(sequence) = &member.sequence {
                self.restore_sequence(*id, sequence);
            }
            if let Some(ride) = &member.ride {
                self.rides.restore(*id, ride);
            }
            if let Some(goal) = &member.walk {
                self.walk_restore(*id, goal.clone());
            }
            let Some(entity) = self.entities.get_mut(*id) else {
                continue;
            };
            if let Some(properties) = &member.properties {
                entity.properties.clone_from(properties);
            }
            if let Some(velocity) = member.velocity {
                self.bodies.set_velocity(*id, velocity)?;
            }
            if let Some(spin) = member.spin {
                let velocity = member.velocity.unwrap_or_default();
                self.bodies.set_fall(*id, velocity, spin)?;
            }
            if let Some(pedals) = member.pedals {
                self.steer_vehicle(*id, pedals)?;
            }
            if let Some(steps) = member.life {
                self.lives.leave(*id, steps);
            }
            if let Some(rules) = &member.rules {
                self.party.rules.insert(*id, rules.clone());
            }
            if let Some(owner) = member.owner.filter(|o| self.party.players.contains_key(o)) {
                self.party.owners.insert(*id, owner);
            }
            if let Some(clip) = &member.clip {
                self.play_animation(*id, clip.clone())?;
            }
            if let Some((clip, time)) = &member.clip_time
                && let Some(animation) = self.animations.get_mut(id)
            {
                animation.set_clip_time(clip, *time);
            }
            for (name, value) in &member.graph_values {
                let value = self.look_again(*id, name, *value);
                self.set_graph_value(*id, name, value, true)?;
            }
            if let Some(graph) = &member.graph
                && let Some(animation) = self.animations.get_mut(id)
            {
                animation.go_on_from(graph)?;
            }
            if let Some(blows) = &member.blows {
                self.blows_again(*id, blows);
            }
            if let Some(balance) = &member.balance {
                self.balance_again(*id, balance)?;
            }
            for goal in &member.goals {
                self.goal_as_told(*id, goal.clone(), true, true);
            }
            if let Some(entry) = scripts.iter_mut().find(|(script, ..)| script == id) {
                entry.2.clone_from(&member.script);
            }
        }

        let stream = &mut self.stream;
        stream.pick_up(root);
        stream.kept.remove(&root);
        if let Some(prefab) = &kept.prefab {
            stream.spawned.insert(root, prefab.clone());
        }
        let known = self.level.map.group(root);
        let layered = known.is_some_and(|group| group.layer.is_some());
        stream.follow(root, known.map(|group| group.home), layered);
        stream.report.woken += 1;
        if self.party.tells() {
            let woke = Sleep::Woke(root, kept.prefab.clone(), kept.missing.clone());
            self.party.news.sleep.push(woke);
            let ids = self.entities.subtree(root);
            self.party.news.changed.extend(ids);
        }
        Ok(scripts)
    }

    /// Hands events over that waited for entities of a group.
    pub(super) fn deliver_kept(&mut self, scripts: &mut ScriptRuntime) {
        if self.stream.events.is_empty() {
            return;
        }
        let entities = &self.entities;
        self.stream.events.retain(|id, events| {
            let here = entities.get(*id).is_some();
            if here {
                for event in events.drain(..) {
                    scripts.send_event(Some(*id), event);
                }
            }
            !here
        });
    }

    /// What a group in the world has that the level does not know.
    pub(super) fn keep(
        &self,
        root: EntityId,
        mut script: impl FnMut(EntityId) -> Option<KeptScript>,
    ) -> Kept {
        let level = &self.level;
        let prefab = self.stream.spawned.get(&root).cloned();
        // Most of a level are things that nothing hangs on.
        let (alone, several);
        let ids: &[EntityId] = match &prefab {
            None if level.map.is_alone(root) => {
                alone = [root];
                &alone
            }
            None => {
                several = level.map.members(&level.document, root);
                &several
            }
            Some(prefab) => {
                several = spawned_ids(&level.document, root, prefab).collect();
                &several
            }
        };
        let mut kept = Kept {
            prefab,
            ..Kept::default()
        };
        for &id in ids {
            let Some(entity) = self.entities.get(id) else {
                kept.missing.insert(id);
                continue;
            };
            if id == root {
                kept.at = entity.world().translation;
            }
            // What only frames move is back at its start then.
            let local = self.place_at_last(id).unwrap_or_default();
            let tie = entity.tie().cloned();
            let moved = tie.is_some() || local != entity.start();
            let kind = self.bodies.kind(id);
            let velocity = match kind {
                _ if !self.bodies.may_move(id) => None,
                Some(Body::Kinematic) => Some(self.bodies.drive(id)),
                // Who keeps their balance has that in it.
                _ if self.bodies.is_lifted(id) || self.bodies.is_unsteady(id) => None,
                _ => self.bodies.velocity(id),
            };
            let falls = matches!(kind, Some(Body::Dynamic { .. })) && velocity.is_some();
            let spin = falls.then(|| self.bodies.fall(id)).flatten();
            let given = entity.components.properties.iter();
            let same = given.len() == entity.properties.len()
                && given
                    .zip(&entity.properties)
                    .all(|((a, first), (b, now))| a == b && *now == first.into());
            let has_graph = self.animation(id).is_some_and(Animation::has_graph);
            // Over a graph, a clip that does not repeat is over at some time.
            let clip = self.party.clips.get(&id).filter(|played| {
                played.request.clip.is_some() && (played.request.looping || !has_graph)
            });
            let values = self.party.graph_values.get(&id).into_iter().flatten();
            let values = values.filter(|(_, given)| given.value != GraphValue::Trigger);
            let values = values.filter_map(|(name, given)| {
                Some((name.clone(), self.kept_look(id, name, given.value)?))
            });
            let member = Member {
                place: moved.then_some(local),
                velocity: velocity.filter(|v| v.length() > STILL),
                spin: spin.map(|(_, spin)| spin).filter(|v| v.length() > STILL),
                pedals: self
                    .bodies
                    .vehicles
                    .pedals(id)
                    .filter(|pedals| *pedals != Pedals::default()),
                properties: (!same).then(|| entity.properties.clone()),
                script: script(id),
                clip: clip.map(|played| played.request.clone()),
                clip_time: self.animation(id).and_then(Animation::clip_time),
                graph_values: values.collect(),
                graph: self.animation(id).and_then(Animation::kept_graph),
                blows: self.animation(id).and_then(Animation::kept_blows),
                balance: self.kept_balance(id),
                goals: {
                    let goals = self.party.goals.get(&id).into_iter().flatten();
                    goals.map(|(_, (goal, _))| goal.clone()).collect()
                },
                owner: self.party.owners.get(&id).copied(),
                rules: self.party.rules.get(&id).cloned(),
                life: self.lives.left(id),
                walk: self.walk.goal(id),
                broken: self.bodies.broken_state(id),
                joint: self.kept_joint(id),
                limp: self.kept_limp(id),
                sequence: {
                    let starts = entity.components.sequence.as_ref();
                    self.sequences.kept(id, starts.is_some_and(|s| s.start))
                },
                ride: self.rides.kept(id, entity.components.rides.is_some()),
                tie,
            };
            if member != Member::default() {
                kept.members.insert(id, member);
            }
        }
        kept
    }

    /// Takes a group out of the world until somebody comes near again.
    fn put_away(&mut self, root: EntityId, scripts: &mut ScriptRuntime) {
        // What it carries goes with it, and finds it again when both are back.
        for guest in self.guests_of(root) {
            self.put_away(guest, scripts);
        }
        let ids = self.entities.subtree(root);
        let mut states = scripts.put_away(&ids);
        let kept = self.keep(root, |id| states.remove(&id));
        let known = self.level.map.group(root).map(|group| group.home);
        let entity = self.entities.get(root);
        let start = entity.map_or(Vec3::ZERO, |entity| entity.start().translation);
        let home = self.stream.home(known, start, kept.at);
        self.take_out(root);
        let stream = &mut self.stream;
        stream.awake.remove(&root);
        stream.spawned.remove(&root);
        stream.lay_down(root, home);
        let moved = kept.members.values().any(|member| member.place.is_some());
        if moved || kept.prefab.is_some() || !kept.missing.is_empty() {
            stream.changed.insert(root);
        }
        if kept.says_something() {
            stream.kept.insert(root, Arc::new(kept));
        }
        stream.report.put_away += 1;
        if self.party.tells() {
            self.party.news.sleep.push(Sleep::PutAway(root));
        }
    }

    // ------------------------------------------------------------ who is where

    /// Where those are who keep the world around them loaded.
    fn sources(&mut self, scripts: &ScriptRuntime) -> Vec<Source> {
        let usual = self.stream.parts.map_or(f32::INFINITY, |parts| parts.reach);
        let since = LOOK_EVERY as f32 * STEP as f32;
        let mut now = BTreeMap::new();
        for (_, id) in self.eyes(scripts) {
            if let Some(entity) = self.entities.get(id) {
                now.insert(Some(id), entity.world().translation);
            }
        }
        if self.party.side.shows
            && let Some(camera) = self.eye()
        {
            now.insert(None, camera.translation);
        }
        let before = std::mem::replace(&mut self.stream.before, now.clone());
        let mut out: Vec<Source> = now
            .into_iter()
            .map(|(key, at)| {
                let old = before.get(&key).copied().unwrap_or(at);
                let speed = (at - old) * (1.0 / since);
                let ahead = match speed.length() {
                    fast if fast > LEAP => Vec3::ZERO,
                    _ => speed * AHEAD,
                };
                let far = (usual / ahead.length().max(1e-6)).min(1.0);
                Source {
                    at,
                    ahead: at + ahead * far,
                    reach: usual,
                }
            })
            .collect();
        for (_, point) in self.stream.points.values() {
            let at = match point.at {
                LoadCenter::Place(at) => Some(at),
                LoadCenter::Entity(id) => self.place_of(id),
            };
            out.extend(at.map(|at| Source {
                at,
                ahead: at,
                reach: point.reach.unwrap_or(usual),
            }));
        }
        if out.is_empty() && self.party.side.shows {
            let at = self.level.map.start;
            out.push(Source {
                at,
                ahead: at,
                reach: usual,
            });
        }
        out
    }

    /// Whatever each player looks from: what they steer, or else the first thing they own.
    pub(super) fn eyes(&self, scripts: &ScriptRuntime) -> Vec<(PlayerId, EntityId)> {
        let me = self.party.me;
        let steered = scripts.steered().into_iter();
        let mut out: Vec<_> = steered
            .filter_map(|id| Some((self.owner(id).or(me)?, id)))
            .collect();
        for (id, player) in &self.party.owners {
            if !out.iter().any(|(has, _)| has == player) {
                out.push((*player, *id));
            }
        }
        out
    }

    /// Where an entity is, also if it sleeps.
    pub(super) fn place_of(&self, id: EntityId) -> Option<Vec3> {
        if let Some(entity) = self.entities.get(id) {
            return Some(entity.world().translation);
        }
        let root = self.sleeping_root(id)?;
        if let Some(kept) = self.stream.kept.get(&root) {
            return Some(kept.at);
        }
        let entity = self.level.document.entities.get(&root)?;
        Some(entity.transform.translation)
    }

    /// The outermost entity of something that sleeps.
    fn sleeping_root(&self, id: EntityId) -> Option<EntityId> {
        let document = &self.level.document;
        let root = if id < FIRST_RUNTIME_ENTITY_ID {
            self.level.map.root_of(document, id)?
        } else {
            let (root, _) = self.stream.asleep.range(..=id).next_back()?;
            let kept = self.stream.kept.get(root)?;
            let ids = spawned_ids(document, *root, kept.prefab.as_deref()?);
            ids.contains(&id).then_some(*root)?
        };
        let kept = self.stream.kept.get(&root);
        let lost = kept.is_some_and(|kept| kept.missing.contains(&id));
        (self.stream.asleep.contains_key(&root) && !lost).then_some(root)
    }

    /// Finds what has to come and what may go.
    fn look_around(&mut self, scripts: &ScriptRuntime) {
        self.stream.sources = self.sources(scripts);
        let stream = &self.stream;
        let mut found: BTreeMap<EntityId, f32> = BTreeMap::new();
        let mut add = |id: EntityId, distance: f32| {
            let group = self.level.map.group(id);
            let on = stream.is_on(group.and_then(|group| group.layer.as_ref()));
            if on && !stream.broken.contains(&id) {
                let least = found.entry(id).or_insert(distance);
                *least = least.min(distance);
            }
        };
        let flat = |a: Vec3, b: Vec3| (a.x - b.x).hypot(a.z - b.z);
        let nearest = |at: Vec3| {
            let all = stream.sources.iter().map(|source| flat(source.at, at));
            all.fold(f32::INFINITY, f32::min)
        };
        if let Some(parts) = stream.parts {
            for source in &stream.sources {
                for from in [source.at, source.ahead] {
                    for cell in Area::around(from, source.reach).cells(parts.cell) {
                        if Area::of_cell(cell, parts.cell).distance(from) > source.reach {
                            continue;
                        }
                        for id in stream.cells.get(&cell).into_iter().flatten() {
                            add(*id, self.place_of(*id).map_or(f32::INFINITY, nearest));
                        }
                    }
                    if source.at == source.ahead {
                        break;
                    }
                }
            }
        }
        for id in stream.others.iter().chain(&stream.pinned) {
            let distance = match stream.asleep.get(id) {
                None => continue,
                Some(Home::Wide(area)) if !stream.pinned.contains(id) => {
                    let near = |source: &&Source| source.away(area) <= source.reach;
                    if !stream.sources.iter().any(|source| near(&source)) {
                        continue;
                    }
                    let all = stream.sources.iter().map(|s| area.distance(s.at));
                    all.fold(f32::INFINITY, f32::min)
                }
                Some(_) => self.place_of(*id).map_or(f32::INFINITY, nearest),
            };
            add(*id, distance);
        }

        // What was looked up already does not have to be looked up again.
        let old = self.stream.coming.drain(..);
        let mut old: BTreeMap<EntityId, _> = old.map(|c| (c.root, (c.group, c.stands))).collect();
        let mut waits = BTreeSet::new();
        let mut coming: Vec<Coming> = found
            .into_iter()
            .map(|(root, distance)| {
                let known = self.level.map.group(root);
                let layer = known.and_then(|group| group.layer.as_ref());
                let layer = layer.filter(|layer| self.stream.fresh.contains(*layer));
                waits.extend(layer.cloned());
                let (group, stands) = old.remove(&root).unwrap_or_default();
                Coming {
                    root,
                    distance,
                    can_wait: layer.is_some(),
                    group,
                    stands,
                }
            })
            .collect();
        coming.sort_by(|a, b| a.distance.total_cmp(&b.distance).then(a.root.cmp(&b.root)));
        self.stream.coming = coming;
        self.stream.fresh = waits;

        // Not all at once, or many groups would make every look a long one.
        let whole = !self.stream.smooth || std::mem::take(&mut self.stream.all);
        self.stream.hurry = false;
        let count = if whole {
            usize::MAX
        } else {
            self.stream.awake.len() / 4 + 1
        };
        let next = self.stream.next;
        let slice: Vec<EntityId> = self
            .stream
            .awake
            .range(next..)
            .take(count)
            .copied()
            .collect();
        let end = slice.last().filter(|_| slice.len() == count);
        self.stream.next = end.map_or(0, |last| last + 1);
        let mut going: Vec<_> = slice.into_iter().filter(|id| self.is_far(*id)).collect();
        if whole && next != 0 {
            let first = self.stream.awake.range(..next).copied();
            going.extend(first.filter(|id| self.is_far(*id)));
        }
        self.stream.going.extend(going);
        if self.stream.smooth {
            self.stream.going.sort_unstable();
            self.stream.going.dedup();
        }
    }

    /// Whether a group in the world may be put away.
    fn is_far(&self, root: EntityId) -> bool {
        let stream = &self.stream;
        let known = self.level.map.group(root);
        if !stream.is_on(known.and_then(|group| group.layer.as_ref())) {
            return true;
        }
        let (Some(parts), Some(entity)) = (stream.parts, self.entities.get(root)) else {
            return false;
        };
        if stream.pinned.contains(&root) {
            return false;
        }
        if let Some(base) = entity.base() {
            // It stays as long as what carries it.
            return self.is_far(self.entities.outermost(base));
        }
        let known = known.map(|group| group.home);
        let (start, at) = (entity.start().translation, entity.world().translation);
        let area = match stream.home(known, start, at) {
            Home::Always => return false,
            Home::Cell(cell) => Area::of_cell(cell, parts.cell),
            Home::Wide(area) => area,
        };
        // A little further than what wakes it, so that nothing comes and goes all the time.
        let stays = |source: &Source| source.away(&area) <= source.reach + parts.cell / 2.0;
        !stream.sources.iter().any(stays)
    }

    // ------------------------------------------------------------ what scripts ask for

    pub(super) fn sleeps(&self, id: EntityId) -> bool {
        self.sleeping_root(id).is_some()
    }

    /// Destroys something that sleeps.
    pub(super) fn destroy_asleep(&mut self, id: EntityId) {
        let Some(root) = self.sleeping_root(id) else {
            return;
        };
        if id == root {
            self.stream.pick_up(root);
            self.stream.kept.remove(&root);
            self.stream.destroyed(root, true);
            self.stream.coming.retain(|coming| coming.root != root);
            return;
        }
        let Ok((group, _)) = self.look_up(root) else {
            return;
        };
        let mut lost = BTreeSet::from([id]);
        loop {
            let hangs = |entity: &&ResolvedEntity| entity.parent.is_some_and(|p| lost.contains(&p));
            let more: Vec<_> = group.iter().filter(hangs).map(|entity| entity.id).collect();
            let before = lost.len();
            lost.extend(more);
            if lost.len() == before {
                break;
            }
        }
        let at = self.place_of(root).unwrap_or(Vec3::ZERO);
        let kept = self.stream.kept.entry(root);
        let kept = Arc::make_mut(kept.or_insert_with(|| {
            Arc::new(Kept {
                at,
                ..Kept::default()
            })
        }));
        kept.members.retain(|member, _| !lost.contains(member));
        kept.missing.extend(lost);
        // It was looked up with what is gone now.
        for coming in &mut self.stream.coming {
            if coming.root == root {
                coming.group = None;
                coming.stands.clear();
            }
        }
    }

    pub(super) fn keep_for_later(&mut self, id: EntityId, event: &Event) -> bool {
        if !self.sleeps(id) {
            return false;
        }
        let waiting = self.stream.events.entry(id).or_default();
        if waiting.len() >= MOST_EVENTS {
            waiting.remove(0);
            let text = format!(
                "more than {MOST_EVENTS} events wait for entity {id}, which is not loaded; the oldest are lost"
            );
            if self.stream.told.insert(text.clone()) {
                self.log(LogLevel::Warning, &text);
            }
        }
        let waiting = self.stream.events.entry(id).or_default();
        waiting.push(event.clone());
        true
    }

    pub(super) fn set_point(&mut self, by: EntityId, name: &str, point: Option<LoadPoint>) {
        match point {
            Some(point) => {
                self.stream.points.insert(name.to_owned(), (by, point));
            }
            None => {
                self.stream.points.remove(name);
            }
        }
        self.stream.hurry = true;
    }

    pub(super) fn all_loaded(&self, at: Vec3, reach: f32) -> bool {
        let stream = &self.stream;
        if !self.party.side.server {
            // The server decides what there is. Here only files can be missing.
            return stream.held == 0;
        }
        let missing = |id: &EntityId| {
            let group = self.level.map.group(*id);
            stream.is_on(group.and_then(|group| group.layer.as_ref()))
                && !stream.broken.contains(id)
        };
        let Some(parts) = stream.parts else {
            return !stream.others.iter().any(missing);
        };
        let size = parts.cell;
        let mut cells = Area::around(at, reach).cells(size);
        !cells.any(|cell| {
            Area::of_cell(cell, size).distance(at) <= reach
                && stream
                    .cells
                    .get(&cell)
                    .is_some_and(|ids| ids.iter().any(missing))
        }) && !stream.others.iter().any(|id| match stream.asleep.get(id) {
            Some(Home::Wide(area)) => area.distance(at) <= reach && missing(id),
            _ => missing(id),
        })
    }

    pub(super) fn pin(&mut self, id: EntityId, keep: bool) -> Result<(), String> {
        let root = match self.entities.get(id) {
            Some(_) => self.entities.outermost(id),
            None => self
                .sleeping_root(id)
                .ok_or_else(|| format!("entity {id} no longer exists"))?,
        };
        match keep {
            true => self.stream.pinned.insert(root),
            false => self.stream.pinned.remove(&root),
        };
        self.stream.hurry = true;
        Ok(())
    }

    /// Whether a prefab could be spawned without waiting for files.
    pub(super) fn prefab_ready(&mut self, prefab: &str) -> Result<bool, String> {
        let needs = needs_of(&copy_of(&self.level.document, 1, prefab)?);
        let ready = self.files_ready(&needs)?;
        for need in &needs {
            self.assets.stay(&need.model);
        }
        Ok(ready)
    }

    pub(super) fn switch_layer(&mut self, name: &str, on: bool) -> Result<(), String> {
        let layer = self.stream.layers.get_mut(name);
        let layer = layer.ok_or_else(|| format!("the level has no layer `{name}`"))?;
        if *layer != on {
            *layer = on;
            if on {
                self.stream.fresh.insert(name.to_owned());
            }
            self.stream.all = true;
            self.stream.hurry = true;
        }
        Ok(())
    }
}

/// An entity where it was when it was put away.
fn placed(mut entity: ResolvedEntity, kept: &Kept) -> ResolvedEntity {
    let member = kept.members.get(&entity.id);
    if member.is_some_and(|member| member.tie.is_some()) {
        // It gets its place from what it hangs on.
        if entity.parent.is_none() {
            entity.transform.translation = kept.at;
        }
        return entity;
    }
    if let Some(place) = member.and_then(|member| member.place) {
        entity.transform = place;
    }
    entity
}
