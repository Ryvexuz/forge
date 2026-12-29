//! A small complete game in memory: levels, scripts, simple movement, no window and no sound
//! device. Tests play whole levels with it, and tools check scripts with it.
//!
//! Physics is only as good as that needs. Every collider acts as an axis-aligned box, dynamic
//! bodies stop at solid ones, kinematic bodies go where they are told, and terrain is ignored.
//! Mesh colliders are refused rather than guessed.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use foundation::hash::Fnv1a64Hasher;
use foundation::quat::Quat;
use foundation::transform::Transform;
use foundation::vec::Vec3;
use game_ui::{Node, ScreenDef, When};
use live_link::level_document::{
    AssetKind, Body, Camera, Collider, Components, FIRST_RUNTIME_ENTITY_ID, LevelDocument,
    LightKind, PrefabInstance, ResolvedEntity, Shape,
};

use crate::clock::ClockHost;
use crate::decals::{DecalHost, DecalRequest, TrackRequest};
use crate::host::{
    AnimationRequest, EffectRequest, EntityId, FIRST_LOCAL_ID, GameHost, GraphMotion, GraphValue,
    LevelRequest, LogLevel, Menu, MusicRequest, Ray, RayHit, ScreenOptions, ScreenText,
    ScriptBinding, SoundRequest, Spawned, StingerRequest, WarpTo,
};
use crate::language::{LanguageInfo, WordHost};
use crate::look::{EffectChange, LightNow, Look, LookHost};
use crate::meet::MeetHost;
use crate::minds::{MindHost, Sensed};
use crate::nav::NavHost;
use crate::net::{Call, CallTarget, PlayerId, Side};
use crate::plants::{PlantFound, PlantHost};
use crate::runtime::{Contact, ContactKind, Event, ScriptRuntime};
use crate::shared::ScriptLimits;
use crate::space::{place, scaled, unplace};
use crate::value::ScriptValue;

mod nav;

/// Length of a fixed step in seconds.
pub const STEP: f64 = 1.0 / 60.0;
/// Boxes this close count as touching.
const TOUCH: f32 = 0.002;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Playing,
    Won(String),
    Lost(String),
}

/// One entity of the running level.
#[derive(Clone, Debug)]
struct Thing {
    name: String,
    parent: Option<EntityId>,
    /// Relative to the parent.
    local: Transform,
    components: Arc<Components>,
    properties: BTreeMap<String, ScriptValue>,
    velocity: Vec3,
}

#[derive(Clone, Copy, Debug)]
struct Bounds {
    center: Vec3,
    half: Vec3,
}

impl Bounds {
    /// How far the boxes overlap along each axis. Negative values are gaps.
    fn overlap(&self, other: &Self) -> [f32; 3] {
        let gap = (self.center - other.center).abs() - (self.half + other.half);
        [-gap.x, -gap.y, -gap.z]
    }
}

/// Where a track is, which way is up there, and how strong it is.
pub type TrackPoint = (Vec3, Vec3, f32);

/// The host side of [`HeadlessGame`]: the level, the screen, saved values and the log.
#[derive(Debug)]
pub struct World {
    level_name: String,
    level: LevelDocument,
    level_names: BTreeSet<String>,
    things: BTreeMap<EntityId, Thing>,
    next_id: EntityId,
    next_sound: u64,
    next_effect: u64,
    next_decal: u64,
    /// Now and at the step before.
    actions: BTreeMap<String, (f32, f32)>,
    contacts: BTreeSet<(EntityId, EntityId)>,
    outcome: Option<LevelRequest>,
    change: Option<LevelRequest>,
    pub texts: BTreeMap<String, ScreenText>,
    pub menus: BTreeMap<String, Menu>,
    pub screens: BTreeMap<String, (Node, ScreenOptions)>,
    /// Screen files of the level by asset name. Their pictures and fonts are named as they are
    /// in the files.
    pub screen_files: BTreeMap<String, Arc<ScreenDef>>,
    pub mouse_held: bool,
    /// Scripts stopped the time.
    pub paused: bool,
    /// Scripts want the program to end.
    pub ended: bool,
    /// Answers `net.host`, `net.join` and the like.
    pub desk: Option<Box<dyn MeetHost>>,
    /// Sounds that were started and not stopped, by handle.
    pub sounds: BTreeMap<u64, SoundRequest>,
    /// Global sound parameters set by scripts.
    pub sound_params: BTreeMap<String, f32>,
    /// The words of the player's language.
    pub words: words::Reader,
    /// Global switch states set by scripts.
    pub sound_states: BTreeMap<String, String>,
    /// Last music request, or `None` if stopped.
    pub music: Option<MusicRequest>,
    /// Musical stingers requested since the level started.
    pub stingers: Vec<StingerRequest>,
    /// Bus volumes set by scripts.
    pub bus_volumes: BTreeMap<String, f32>,
    /// Last applied mixer snapshot.
    pub snapshot: Option<String>,
    /// Effects that were started and not stopped, by handle.
    pub effects: BTreeMap<u64, EffectRequest>,
    /// Marks that were placed and not removed, by handle.
    pub decals: BTreeMap<u64, DecalRequest>,
    /// What grows there.
    pub plants: Vec<PlantFound>,
    /// Noises since the start: where, how far they carry, and whose they are.
    pub noises: Vec<(Vec3, f32, Option<EntityId>)>,
    /// Whom entities were told to notice, with the place they had then.
    pub noticed: Vec<(EntityId, EntityId, Vec3)>,
    /// Minds that scripts gave to entities.
    pub minds: BTreeMap<EntityId, String>,
    /// Tracks with their places, how strong they are there, and whether they are finished.
    pub tracks: BTreeMap<u64, (TrackRequest, Vec<TrackPoint>, bool)>,
    /// Looks that scripts gave to entities, and whether everybody is to see them.
    pub looks: Vec<(EntityId, Look, bool)>,
    pub effect_changes: Vec<(u64, EffectChange, bool)>,
    /// The last animation each entity was told to play.
    pub animations: BTreeMap<EntityId, AnimationRequest>,
    /// The last value of each kind that each entity gave its animation graph.
    pub graph_values: BTreeMap<(EntityId, String), GraphValue>,
    /// What scripts made of the shapes of models.
    pub shapes: BTreeMap<(EntityId, String), f32>,
    /// Survives restarts and level changes.
    pub saved: BTreeMap<String, ScriptValue>,
    pub log: Vec<(LogLevel, String)>,
    /// What this computer is. Tests can make it one that only shows a game.
    pub side: Side,
    pub player: Option<PlayerId>,
    pub owners: BTreeMap<EntityId, PlayerId>,
    /// Calls to other computers, with whether they have to arrive.
    pub sent: Vec<(Call, CallTarget, bool)>,
    next_local: EntityId,
    /// Steps that are left, by entity.
    lives: BTreeMap<EntityId, u32>,
    walks: nav::Walks,
}

/// Levels, scripts and the state of one running game.
pub struct HeadlessGame {
    levels: BTreeMap<String, LevelDocument>,
    /// By path.
    screens: BTreeMap<String, Arc<ScreenDef>>,
    world: World,
    scripts: ScriptRuntime,
    seed: u64,
}

impl HeadlessGame {
    /// Reads every `levels/*.bslevel` of a project folder and the scripts these levels list, with
    /// their hashes checked. A level is known by its file name without the ending.
    pub fn from_folder(
        root: &Path,
        first: &str,
        actions: &[&str],
        limits: ScriptLimits,
        seed: u64,
    ) -> Result<Self, String> {
        let folder = root.join("levels");
        let shown = |path: &Path, error: String| format!("{}: {error}", path.display());
        let mut levels = BTreeMap::new();
        let mut scripts = BTreeMap::new();
        let mut screens = BTreeMap::new();
        for entry in std::fs::read_dir(&folder).map_err(|e| shown(&folder, e.to_string()))? {
            let path = entry.map_err(|e| shown(&folder, e.to_string()))?.path();
            if path.extension().is_none_or(|ending| ending != "bslevel") {
                continue;
            }
            let level =
                LevelDocument::load_from_path(&path).map_err(|e| shown(&path, e.to_string()))?;
            for (name, asset) in &level.assets {
                let bytes = level
                    .read_asset(root, name)
                    .map_err(|e| shown(&path, e.to_string()))?;
                let text = || {
                    let text = String::from_utf8(bytes);
                    text.map_err(|_| format!("{} is not UTF-8 text", asset.path))
                };
                match asset.kind {
                    AssetKind::Script => {
                        scripts.insert(asset.path.clone(), text()?);
                    }
                    AssetKind::Screen => {
                        let screen = ScreenDef::from_json(&text()?);
                        let screen = screen.map_err(|e| format!("{}: {e}", asset.path))?;
                        screens.insert(asset.path.clone(), Arc::new(screen));
                    }
                    _ => {}
                }
            }
            let name = path.file_stem().unwrap_or_default().to_string_lossy();
            levels.insert(name.into_owned(), level);
        }
        let folder = root.join("words");
        let book = words::Book::open(&folder)?;
        let mut game = Self::with_screens(levels, &scripts, screens, first, actions, limits, seed)?;
        game.world.words = words::Reader::new(Arc::new(book), None);
        Ok(game)
    }

    /// `scripts` maps paths to source text. `actions` are the input actions scripts may ask for.
    pub fn new(
        levels: BTreeMap<String, LevelDocument>,
        scripts: &BTreeMap<String, String>,
        first: &str,
        actions: &[&str],
        limits: ScriptLimits,
        seed: u64,
    ) -> Result<Self, String> {
        let screens = BTreeMap::new();
        Self::with_screens(levels, scripts, screens, first, actions, limits, seed)
    }

    fn with_screens(
        levels: BTreeMap<String, LevelDocument>,
        scripts: &BTreeMap<String, String>,
        screens: BTreeMap<String, Arc<ScreenDef>>,
        first: &str,
        actions: &[&str],
        limits: ScriptLimits,
        seed: u64,
    ) -> Result<Self, String> {
        let mut runtime = ScriptRuntime::new(limits, seed);
        for (path, source) in scripts {
            runtime
                .add_script(path, source)
                .map_err(|fault| fault.to_string())?;
        }
        let mut game = Self {
            world: World {
                level_names: levels.keys().cloned().collect(),
                actions: actions
                    .iter()
                    .map(|action| ((*action).to_owned(), (0.0, 0.0)))
                    .collect(),
                ..World::new(first, LevelDocument::new(first))
            },
            levels,
            screens,
            scripts: runtime,
            seed,
        };
        game.start_level(first)?;
        Ok(game)
    }

    /// Starts a level from its file state. Saved values stay.
    pub fn start_level(&mut self, name: &str) -> Result<(), String> {
        let level = self
            .levels
            .get(name)
            .ok_or_else(|| format!("there is no level `{name}`"))?
            .clone();
        let entities = level.resolve().map_err(|e| format!("{name}: {e}"))?;
        self.scripts.restart(self.seed);
        let old = &mut self.world;
        self.world = World {
            level_names: std::mem::take(&mut old.level_names),
            actions: std::mem::take(&mut old.actions),
            saved: std::mem::take(&mut old.saved),
            words: std::mem::take(&mut old.words),
            log: std::mem::take(&mut old.log),
            side: old.side,
            player: old.player,
            ..World::new(name, level)
        };
        let assets = self.world.level.assets.iter();
        let screens = assets.filter_map(|(name, asset)| {
            let screen = self.screens.get(&asset.path)?;
            Some((name.clone(), screen.clone()))
        });
        self.world.screen_files = screens.collect();
        for (id, binding) in self.world.add(entities)? {
            self.scripts.attach(id, binding);
        }
        if let Some(player) = self.world.player.filter(|_| self.world.side.server) {
            self.scripts.player_changed(player, true);
        }
        Ok(())
    }

    /// Holds an input action at a value until it is changed again.
    pub fn set_action(&mut self, action: &str, value: f32) {
        if let Some(state) = self.world.actions.get_mut(action) {
            state.0 = value;
        }
    }

    /// Plays one fixed step and one frame, then carries out what the scripts asked of the level.
    pub fn step(&mut self) -> Result<(), String> {
        if self.world.paused {
            self.scripts.stand_still(&mut self.world);
            self.scripts.frame_update(&mut self.world, 0.0, STEP);
            return self.go_on();
        }
        let time = self.scripts.time() + STEP;
        let ids: Vec<EntityId> = self.world.things.keys().copied().collect();
        for id in ids {
            let owner = GameHost::owner(&self.world, id);
            if owner.is_none() || owner == self.world.player {
                self.scripts
                    .control(&mut self.world, id, (time, STEP), false);
            }
        }
        self.world.walk(STEP as f32);
        let contacts = self.world.simulate(STEP as f32);
        for id in self.world.grow_old() {
            self.scripts.destroy(id);
        }
        self.scripts.fixed_update(&mut self.world, STEP, &contacts);
        self.scripts.frame_update(&mut self.world, STEP, STEP);
        self.go_on()
    }

    /// The end of a step: input grows old, and another level may begin.
    fn go_on(&mut self) -> Result<(), String> {
        for state in self.world.actions.values_mut() {
            state.1 = state.0;
        }
        match self.world.change.take() {
            Some(LevelRequest::Restart) => {
                let name = self.world.level_name.clone();
                self.start_level(&name)
            }
            Some(LevelRequest::Load(name)) => self.start_level(&name),
            _ => Ok(()),
        }
    }

    /// Picks item `choice`, counted from 1, of a menu on the screen.
    pub fn choose(&mut self, menu: &str, choice: usize) -> Result<(), String> {
        let shown = self
            .world
            .menus
            .get(menu)
            .ok_or_else(|| format!("no menu `{menu}` is open"))?;
        if choice == 0 || choice > shown.items.len() {
            return Err(format!("menu `{menu}` has {} items", shown.items.len()));
        }
        let data = BTreeMap::from([
            ("menu".to_owned(), ScriptValue::Text(menu.to_owned())),
            ("choice".to_owned(), ScriptValue::Number(choice as f64)),
        ]);
        let event = Event {
            name: "menu".to_owned(),
            data: Some(ScriptValue::Map(data)),
            sender: None,
            everywhere: false,
        };
        self.scripts.send_event(None, event);
        Ok(())
    }

    /// Uses the part `key` of a screen, as a player does. `value` is for controls.
    pub fn use_screen(
        &mut self,
        screen: &str,
        key: &str,
        when: When,
        value: Option<ScriptValue>,
    ) -> Result<(), String> {
        fn find<'a>(node: &'a Node, key: &str) -> Option<&'a Node> {
            if node.key.as_deref() == Some(key) {
                return Some(node);
            }
            node.children.iter().find_map(|child| find(child, key))
        }
        let shown = self.world.screens.get(screen);
        let (root, _) = shown.ok_or_else(|| format!("no screen `{screen}` is open"))?;
        let node = find(root, key).ok_or_else(|| format!("`{screen}` has no part `{key}`"))?;
        let handler = node.handlers.iter().find(|(known, _)| *known == when);
        let (_, handler) =
            handler.ok_or_else(|| format!("`{key}` in `{screen}` does not listen to that"))?;
        self.scripts.screen_used(*handler, value);
        Ok(())
    }

    /// The first win or loss since the level started.
    pub fn outcome(&self) -> Outcome {
        let words = &self.world.words;
        match &self.world.outcome {
            Some(LevelRequest::Win(message)) => Outcome::Won(words.show(message).into_owned()),
            Some(LevelRequest::Lose(message)) => Outcome::Lost(words.show(message).into_owned()),
            _ => Outcome::Playing,
        }
    }

    pub fn level_name(&self) -> &str {
        &self.world.level_name
    }

    pub fn world(&self) -> &World {
        &self.world
    }

    pub fn scripts(&self) -> &ScriptRuntime {
        &self.scripts
    }

    pub fn scripts_mut(&mut self) -> &mut ScriptRuntime {
        &mut self.scripts
    }

    /// The script runtime together with its host, for calls that need both.
    pub fn parts(&mut self) -> (&mut ScriptRuntime, &mut World) {
        (&mut self.scripts, &mut self.world)
    }

    /// Differs as soon as scripts, positions, velocities or properties differ.
    pub fn checksum(&self) -> u64 {
        let mut hash = Fnv1a64Hasher::new();
        hash.update(&self.scripts.checksum().to_le_bytes());
        for (id, thing) in &self.world.things {
            hash.update(&id.to_le_bytes());
            let t = &thing.local;
            for part in [t.translation, t.scale, thing.velocity] {
                for x in part.to_array() {
                    hash.update(&x.to_bits().to_le_bytes());
                }
            }
            for x in t.rotation.to_xyzw() {
                hash.update(&x.to_bits().to_le_bytes());
            }
            ScriptValue::Map(thing.properties.clone()).add_to_hash(&mut hash);
        }
        hash.finish()
    }
}

/// Half the size of the upright box around a turned box.
fn turned_half(half: Vec3, rotation: Quat) -> Vec3 {
    let axis = |v: Vec3| rotation.rotate_vec(v).abs();
    axis(Vec3::X * half.x) + axis(Vec3::Y * half.y) + axis(Vec3::Z * half.z)
}

const fn moves(collider: &Collider) -> bool {
    matches!(
        collider.body,
        Body::Dynamic { .. } | Body::Kinematic | Body::Character { .. }
    )
}

fn unit(axis: usize, sign: f32) -> Vec3 {
    let mut out = [0.0; 3];
    out[axis] = sign;
    Vec3::from_array(out)
}

impl World {
    fn new(name: &str, level: LevelDocument) -> Self {
        Self {
            level_name: name.to_owned(),
            level,
            level_names: BTreeSet::new(),
            things: BTreeMap::new(),
            next_id: FIRST_RUNTIME_ENTITY_ID,
            next_sound: 0,
            next_effect: 0,
            next_decal: 0,
            actions: BTreeMap::new(),
            contacts: BTreeSet::new(),
            outcome: None,
            change: None,
            texts: BTreeMap::new(),
            menus: BTreeMap::new(),
            screens: BTreeMap::new(),
            screen_files: BTreeMap::new(),
            mouse_held: false,
            paused: false,
            ended: false,
            desk: None,
            sounds: BTreeMap::new(),
            sound_params: BTreeMap::new(),
            words: words::Reader::default(),
            sound_states: BTreeMap::new(),
            music: None,
            stingers: Vec::new(),
            bus_volumes: BTreeMap::new(),
            snapshot: None,
            effects: BTreeMap::new(),
            decals: BTreeMap::new(),
            plants: Vec::new(),
            noises: Vec::new(),
            noticed: Vec::new(),
            minds: BTreeMap::new(),
            tracks: BTreeMap::new(),
            looks: Vec::new(),
            effect_changes: Vec::new(),
            animations: BTreeMap::new(),
            graph_values: BTreeMap::new(),
            shapes: BTreeMap::new(),
            saved: BTreeMap::new(),
            log: Vec::new(),
            side: Side {
                server: true,
                shows: true,
            },
            player: Some(1),
            owners: BTreeMap::new(),
            sent: Vec::new(),
            next_local: FIRST_LOCAL_ID,
            lives: BTreeMap::new(),
            walks: nav::Walks::default(),
        }
    }

    /// Adds entities, parents before or after children, and returns their scripts.
    fn add(
        &mut self,
        entities: Vec<ResolvedEntity>,
    ) -> Result<Vec<(EntityId, ScriptBinding)>, String> {
        let mut scripts = Vec::new();
        for entity in &entities {
            let collider = entity.components.collider.as_ref();
            if collider.is_some_and(|c| matches!(c.shape, Shape::Mesh(_))) {
                return Err(format!(
                    "entity {} `{}` has a mesh collider, which the headless game cannot simulate",
                    entity.id, entity.name
                ));
            }
            if let Some(script) = &entity.components.script {
                let asset = self.level.assets.get(&script.asset);
                let path = &asset
                    .ok_or_else(|| format!("there is no script asset `{}`", script.asset))?
                    .path;
                let params = script.params.iter().map(|(k, v)| (k.clone(), v.into()));
                let binding = ScriptBinding {
                    script: path.clone(),
                    params: params.collect(),
                };
                scripts.push((entity.id, binding));
            }
        }
        for entity in entities {
            let properties = entity.components.properties.iter();
            let thing = Thing {
                name: entity.name,
                parent: entity.parent,
                local: entity.transform,
                properties: properties.map(|(k, v)| (k.clone(), v.into())).collect(),
                components: entity.components,
                velocity: Vec3::ZERO,
            };
            self.things.insert(entity.id, thing);
        }
        Ok(scripts)
    }

    fn decal(&self, name: &str) -> Result<(), String> {
        let asset = self.level.assets.get(name);
        match asset.is_some_and(|asset| asset.kind == AssetKind::Decal) {
            true => Ok(()),
            false => Err(format!("the level has no decal `{name}`")),
        }
    }

    fn thing(&mut self, id: EntityId) -> Result<&mut Thing, String> {
        self.things
            .get_mut(&id)
            .ok_or_else(|| format!("entity {id} no longer exists"))
    }

    fn seen(&self, id: EntityId) -> Result<&Thing, String> {
        let thing = self.things.get(&id);
        thing.ok_or_else(|| format!("entity {id} no longer exists"))
    }

    fn bounds(&self, id: EntityId) -> Option<Bounds> {
        let collider = self.things.get(&id)?.components.collider.as_ref()?;
        let world = self.transform(id)?;
        let half = match &collider.shape {
            Shape::Box([x, y, z]) => turned_half(
                scaled(Vec3::new(*x, *y, *z) * 0.5, world.scale.abs()),
                world.rotation,
            ),
            Shape::Sphere { radius } => world.scale.abs() * *radius,
            Shape::Capsule { radius, height } => turned_half(
                scaled(Vec3::new(*radius, height * 0.5, *radius), world.scale.abs()),
                world.rotation,
            ),
            Shape::Mesh(_) => return None,
        };
        Some(Bounds {
            center: world.transform_point(Vec3::from_array(collider.offset)),
            half,
        })
    }

    fn body(&self, id: EntityId) -> Option<Body> {
        Some(self.things.get(&id)?.components.collider.as_ref()?.body)
    }

    /// Entities whose collider passes `filter`, with its box.
    fn colliders(&self, filter: impl Fn(&Collider) -> bool) -> Vec<(EntityId, Bounds)> {
        self.things
            .iter()
            .filter(|(_, thing)| thing.components.collider.as_ref().is_some_and(&filter))
            .filter_map(|(id, _)| Some((*id, self.bounds(*id)?)))
            .collect()
    }

    /// Moves everything by one step and returns new and ended contacts.
    fn simulate(&mut self, dt: f32) -> Vec<Contact> {
        let gravity = Vec3::from_array(self.level.world.gravity);
        let movers: Vec<EntityId> = self.colliders(moves).iter().map(|(id, _)| *id).collect();
        let mut speeds = BTreeMap::new();
        for id in movers {
            let dynamic = matches!(
                self.body(id),
                Some(Body::Dynamic { .. } | Body::Character { .. })
            );
            let Some(thing) = self.things.get_mut(&id) else {
                continue;
            };
            if dynamic {
                thing.velocity += gravity * dt;
            }
            speeds.insert(id, thing.velocity);
            self.move_one(id, dt, dynamic);
        }
        self.find_contacts(&speeds)
    }

    fn move_one(&mut self, id: EntityId, dt: f32, blocked: bool) {
        let Some(thing) = self.things.get(&id) else {
            return;
        };
        let mut velocity = thing.velocity.to_array();
        let bounce = thing.components.collider.as_ref().map_or(0.0, |c| c.bounce);
        let (Some(mut me), Some(mut world)) = (self.bounds(id), self.transform(id)) else {
            return;
        };
        let start = me.center;
        let solids = match blocked {
            true => self.colliders(|c| !matches!(c.body, Body::Sensor)),
            false => Vec::new(),
        };
        for axis in 0..3 {
            let mut way = velocity[axis] * dt;
            if way == 0.0 {
                continue;
            }
            let sign = way.signum();
            for (other, bounds) in &solids {
                let overlap = me.overlap(bounds);
                let beside = (0..3).any(|a| a != axis && overlap[a] <= TOUCH * 0.5);
                let ahead = (bounds.center.to_array()[axis] - me.center.to_array()[axis]) * sign;
                if *other == id || beside || ahead <= 0.0 {
                    continue;
                }
                // A body that already overlaps may not go deeper, but it may leave.
                let room = (-overlap[axis]).max(0.0);
                if way.abs() > room {
                    way = room * sign;
                    velocity[axis] = -velocity[axis] * bounce;
                }
            }
            me.center += unit(axis, way);
        }
        world.translation += me.center - start;
        // The entity was there a moment ago, so this cannot fail.
        let _ = self.set_transform(id, world);
        if let Some(thing) = self.things.get_mut(&id) {
            thing.velocity = Vec3::from_array(velocity);
        }
    }

    fn find_contacts(&mut self, speeds: &BTreeMap<EntityId, Vec3>) -> Vec<Contact> {
        let mut out = Vec::new();
        let mut now = BTreeSet::new();
        let movers = self.colliders(moves);
        let all = self.colliders(|_| true);
        for (a, mover) in &movers {
            for (b, other) in &all {
                let sensor = matches!(self.body(*b), Some(Body::Sensor));
                let both_move = speeds.contains_key(b);
                if a == b || (both_move && b < a) {
                    continue;
                }
                let overlap = mover.overlap(other);
                let least = if sensor { 0.0 } else { -TOUCH };
                if overlap.iter().any(|depth| *depth <= least) {
                    continue;
                }
                now.insert((*a, *b));
                if self.contacts.contains(&(*a, *b)) {
                    continue;
                }
                let kind = if sensor {
                    ContactKind::TriggerEnter
                } else {
                    let axis = (0..3)
                        .min_by(|x, y| overlap[*x].total_cmp(&overlap[*y]))
                        .unwrap_or(1);
                    let between = mover.center - other.center;
                    let sign = if between.to_array()[axis] < 0.0 {
                        -1.0
                    } else {
                        1.0
                    };
                    let normal = unit(axis, sign);
                    let speed = |id| speeds.get(id).copied().unwrap_or(Vec3::ZERO);
                    let mass = match self.body(*a) {
                        Some(Body::Dynamic { mass } | Body::Character { mass }) => mass,
                        _ => 1.0,
                    };
                    ContactKind::Collision {
                        point: mover.center - scaled(normal, mover.half),
                        normal,
                        impulse: (-(speed(a) - speed(b)).dot(normal)).max(0.0) * mass,
                    }
                };
                out.push(Contact { a: *a, b: *b, kind });
            }
        }
        for (a, b) in self.contacts.difference(&now) {
            let sensor = self
                .body(*b)
                .is_none_or(|body| matches!(body, Body::Sensor));
            if sensor {
                out.push(Contact {
                    a: *a,
                    b: *b,
                    kind: ContactKind::TriggerExit,
                });
            }
        }
        self.contacts = now;
        out
    }

    /// The names of living entities with a tag, for tests.
    pub fn names_with_tag(&self, tag: &str) -> Vec<&str> {
        let all = self.things.values();
        all.filter(|thing| thing.components.tags.contains(tag))
            .map(|thing| thing.name.as_str())
            .collect()
    }
}

impl World {
    /// One step passes. Returns whose time is over.
    pub fn grow_old(&mut self) -> Vec<EntityId> {
        let mut over = Vec::new();
        self.lives.retain(|id, left| {
            *left -= 1;
            if *left == 0 {
                over.push(*id);
            }
            *left > 0
        });
        over
    }
}

/// Looks are written down and not shown.
impl LookHost for World {
    fn set_look(&mut self, entity: EntityId, look: Look, everyone: bool) -> Result<(), String> {
        self.thing(entity)?;
        if let Look::Material {
            asset: Some(name), ..
        } = &look
            && !name.is_empty()
        {
            let asset = self.level.assets.get(name);
            if asset.is_none_or(|asset| asset.kind != AssetKind::Material) {
                return Err(format!("the level has no material `{name}`"));
            }
        }
        self.looks.push((entity, look, everyone));
        Ok(())
    }

    fn is_visible(&self, entity: EntityId) -> Result<bool, String> {
        self.seen(entity)?;
        let mut looks = self.looks.iter().rev();
        let last = looks.find_map(|(id, look, _)| match look {
            Look::Visible(visible) if *id == entity => Some(*visible),
            _ => None,
        });
        Ok(last.unwrap_or(true))
    }

    /// As the level has it.
    fn light(&self, entity: EntityId) -> Result<Option<LightNow>, String> {
        let light = self.seen(entity)?.components.light.as_ref();
        Ok(light.map(|light| LightNow {
            on: true,
            color: light.color,
            intensity: light.intensity,
            range: match light.kind {
                LightKind::Directional => None,
                LightKind::Point { range } | LightKind::Spot { range, .. } => Some(range),
            },
        }))
    }

    fn camera(&self, entity: EntityId) -> Result<Option<Camera>, String> {
        Ok(self.seen(entity)?.components.camera)
    }

    fn change_effect(&mut self, handle: u64, change: EffectChange, everyone: bool) {
        self.effect_changes.push((handle, change, everyone));
    }
}

impl ClockHost for World {
    fn pause(&mut self, on: bool) -> bool {
        self.paused = on;
        on
    }

    fn is_paused(&self) -> bool {
        self.paused
    }

    /// Every step is as long as the others here.
    fn set_speed(&mut self, _speed: f32) -> bool {
        false
    }

    fn speed(&self) -> f32 {
        if self.paused { 0.0 } else { 1.0 }
    }

    fn quit(&mut self) {
        self.ended = true;
    }
}

impl WordHost for World {
    fn show(&mut self, text: &str) -> String {
        self.words.show(text).into_owned()
    }

    fn has(&mut self, key: &str) -> bool {
        self.words.has(key)
    }

    fn language(&self) -> String {
        self.words.language().to_string()
    }

    fn languages(&mut self) -> Vec<LanguageInfo> {
        let book = self.words.book();
        let info = |language: &words::Language| LanguageInfo {
            code: language.to_string(),
            name: book.name(language).to_owned(),
            done: book.done(language),
        };
        book.languages().into_iter().map(info).collect()
    }

    /// The language of the computer is that of the source here, so that every run is the same.
    fn set_language(&mut self, code: Option<&str>) -> Result<(), String> {
        let book = self.words.book().clone();
        let language = code.map(|code| book.language(code)).transpose()?;
        self.words = words::Reader::new(book, language);
        Ok(())
    }
}

impl DecalHost for World {
    fn place_decal(&mut self, request: DecalRequest) -> Result<u64, String> {
        self.decal(&request.decal)?;
        if let Some(entity) = request.entity {
            self.thing(entity)?;
        }
        self.next_decal += 1;
        self.decals.insert(self.next_decal, request);
        Ok(self.next_decal)
    }

    fn remove_decal(&mut self, handle: u64) {
        self.decals.remove(&handle);
        self.tracks.remove(&handle);
    }

    fn start_track(&mut self, request: TrackRequest) -> Result<u64, String> {
        self.decal(&request.decal)?;
        self.next_decal += 1;
        self.tracks
            .insert(self.next_decal, (request, Vec::new(), false));
        Ok(self.next_decal)
    }

    fn extend_track(&mut self, handle: u64, at: Vec3, normal: Vec3, strength: f32) {
        if let Some((_, places, false)) = self.tracks.get_mut(&handle) {
            places.push((at, normal, strength));
        }
    }

    fn finish_track(&mut self, handle: u64) {
        if let Some((.., finished)) = self.tracks.get_mut(&handle) {
            *finished = true;
        }
    }
}

impl MindHost for World {
    fn make_noise(&mut self, at: Vec3, loud: f32, by: Option<EntityId>) -> Result<(), String> {
        self.noises.push((at, loud, by));
        Ok(())
    }

    fn notice(&mut self, entity: EntityId, other: EntityId) -> Result<(), String> {
        self.thing(entity)?;
        self.thing(other)?;
        let at = GameHost::transform(self, other).map_or(Vec3::ZERO, |at| at.translation);
        self.noticed.push((entity, other, at));
        Ok(())
    }

    fn sensed(&self, entity: EntityId) -> Vec<Sensed> {
        let own = self.noticed.iter().filter(|(who, ..)| *who == entity);
        own.map(|&(_, entity, at)| Sensed {
            entity,
            seen: true,
            at,
            ago: 0.0,
        })
        .collect()
    }

    fn use_mind(&mut self, entity: EntityId, mind: Option<&str>) -> Result<(), String> {
        self.thing(entity)?;
        match mind {
            Some(mind) => self.minds.insert(entity, mind.to_owned()),
            None => self.minds.remove(&entity),
        };
        Ok(())
    }

    fn doing(&self, entity: EntityId) -> Vec<String> {
        self.minds.get(&entity).cloned().into_iter().collect()
    }
}

impl PlantHost for World {
    fn plants_near(
        &mut self,
        at: Vec3,
        radius: f32,
        kind: Option<&str>,
    ) -> Result<Vec<PlantFound>, String> {
        let away = |plant: &PlantFound| (plant.at.x - at.x).hypot(plant.at.z - at.z);
        let near = self
            .plants
            .iter()
            .filter(|plant| away(plant) < radius && kind.is_none_or(|kind| kind == plant.kind));
        let mut near: Vec<_> = near.cloned().collect();
        near.sort_by(|a, b| away(a).total_cmp(&away(b)));
        Ok(near)
    }

    fn clear_plants(
        &mut self,
        at: Vec3,
        radius: f32,
        kind: Option<&str>,
    ) -> Result<Vec<PlantFound>, String> {
        let gone = self.plants_near(at, radius, kind)?;
        self.plants.retain(|plant| !gone.contains(plant));
        Ok(gone)
    }
}

impl GameHost for World {
    fn words(&mut self) -> Option<&mut dyn WordHost> {
        Some(self)
    }

    fn plants(&mut self) -> Option<&mut dyn PlantHost> {
        Some(self)
    }

    fn minds(&mut self) -> Option<&mut dyn MindHost> {
        Some(self)
    }

    fn decals(&mut self) -> Option<&mut dyn DecalHost> {
        Some(self)
    }

    fn looks(&mut self) -> Option<&mut dyn LookHost> {
        Some(self)
    }

    fn clock(&mut self) -> Option<&mut dyn ClockHost> {
        Some(self)
    }

    fn meeting(&mut self) -> Option<&mut dyn MeetHost> {
        Some(self.desk.as_mut()?.as_mut())
    }

    fn navigation(&mut self) -> Option<&mut dyn NavHost> {
        Some(self)
    }

    fn side(&self) -> Side {
        self.side
    }

    fn local_player(&self) -> Option<PlayerId> {
        self.player
    }

    fn owner(&self, entity: EntityId) -> Option<PlayerId> {
        let up = |id: &EntityId| self.things.get(id)?.parent;
        std::iter::successors(Some(entity), up).find_map(|id| self.owners.get(&id).copied())
    }

    fn set_owner(&mut self, entity: EntityId, player: Option<PlayerId>) -> Result<(), String> {
        self.thing(entity)?;
        match player {
            Some(player) => self.owners.insert(entity, player),
            None => self.owners.remove(&entity),
        };
        Ok(())
    }

    fn send_call(
        &mut self,
        call: &Call,
        to: CallTarget,
        reliable: bool,
        _max_bytes: usize,
    ) -> Result<(), String> {
        self.sent.push((call.clone(), to, reliable));
        Ok(())
    }

    fn exists(&self, entity: EntityId) -> bool {
        self.things.contains_key(&entity)
    }

    fn name(&self, entity: EntityId) -> Option<String> {
        Some(self.things.get(&entity)?.name.clone())
    }

    fn set_tag(&mut self, entity: EntityId, tag: &str, on: bool) -> Result<(), String> {
        let tags = &mut Arc::make_mut(&mut self.thing(entity)?.components).tags;
        match on {
            true => tags.insert(tag.to_owned()),
            false => tags.remove(tag),
        };
        Ok(())
    }

    fn has_tag(&self, entity: EntityId, tag: &str) -> bool {
        let thing = self.things.get(&entity);
        thing.is_some_and(|thing| thing.components.tags.contains(tag))
    }

    fn parent(&self, entity: EntityId) -> Option<EntityId> {
        self.things.get(&entity)?.parent
    }

    fn find_by_name(&self, name: &str) -> Option<EntityId> {
        let mut all = self.things.iter();
        all.find(|(_, thing)| thing.name == name).map(|(id, _)| *id)
    }

    fn find_by_tag(&self, tag: &str) -> Vec<EntityId> {
        let all = self.things.iter();
        all.filter(|(_, thing)| thing.components.tags.contains(tag))
            .map(|(id, _)| *id)
            .collect()
    }

    fn subtree(&self, entity: EntityId) -> Vec<EntityId> {
        let mut found = BTreeSet::from([entity]);
        loop {
            let children: Vec<EntityId> = self
                .things
                .iter()
                .filter(|(id, thing)| {
                    !found.contains(*id) && thing.parent.is_some_and(|p| found.contains(&p))
                })
                .map(|(id, _)| *id)
                .collect();
            if children.is_empty() {
                return found.into_iter().collect();
            }
            found.extend(children);
        }
    }

    fn transform(&self, entity: EntityId) -> Option<Transform> {
        let thing = self.things.get(&entity)?;
        let Some(parent) = thing.parent.and_then(|parent| self.transform(parent)) else {
            return Some(thing.local);
        };
        Some(place(parent, thing.local))
    }

    fn set_transform(&mut self, entity: EntityId, transform: Transform) -> Result<(), String> {
        let parent = self
            .parent(entity)
            .and_then(|parent| self.transform(parent));
        self.thing(entity)?.local = match parent {
            Some(parent) => unplace(parent, transform),
            None => transform,
        };
        Ok(())
    }

    fn velocity(&self, entity: EntityId) -> Option<Vec3> {
        let thing = self.things.get(&entity)?;
        let moves = thing.components.collider.as_ref().is_some_and(moves);
        moves.then_some(thing.velocity)
    }

    fn set_velocity(&mut self, entity: EntityId, velocity: Vec3) -> Result<(), String> {
        let thing = self.thing(entity)?;
        if !thing.components.collider.as_ref().is_some_and(moves) {
            return Err(format!(
                "`{}` cannot have a velocity; it needs a dynamic, kinematic or character collider",
                thing.name
            ));
        }
        thing.velocity = velocity;
        Ok(())
    }

    fn property(&self, entity: EntityId, key: &str) -> Option<ScriptValue> {
        self.things.get(&entity)?.properties.get(key).cloned()
    }

    fn set_property(
        &mut self,
        entity: EntityId,
        key: &str,
        value: Option<ScriptValue>,
    ) -> Result<(), String> {
        let properties = &mut self.thing(entity)?.properties;
        match value {
            Some(value) => properties.insert(key.to_owned(), value),
            None => properties.remove(key),
        };
        Ok(())
    }

    fn spawn(
        &mut self,
        prefab: &str,
        transform: Transform,
        properties: BTreeMap<String, ScriptValue>,
        everyone: bool,
    ) -> Result<Spawned, String> {
        let next_id = match everyone {
            true => &mut self.next_id,
            false => &mut self.next_local,
        };
        let root = *next_id;
        let mut next = root + 1;
        let instance = PrefabInstance {
            prefab: prefab.to_owned(),
            overrides: BTreeMap::new(),
        };
        let mut child_id = |_| {
            next += 1;
            next - 1
        };
        let entities = self
            .level
            .instantiate(&instance, root, &mut child_id, transform)
            .map_err(|e| e.to_string())?;
        *next_id = next;
        let scripts = self.add(entities)?;
        self.thing(root)?.properties.extend(properties);
        Ok(Spawned { root, scripts })
    }

    fn set_lifetime(&mut self, entity: EntityId, seconds: f32) {
        let steps = (f64::from(seconds) / STEP).round().max(1.0);
        self.lives.insert(entity, steps as u32);
    }

    fn destroy(&mut self, entity: EntityId) {
        for id in self.subtree(entity) {
            self.things.remove(&id);
            self.walks.forget(id);
            self.animations.remove(&id);
            self.graph_values.retain(|(entity, _), _| *entity != id);
            self.shapes.retain(|(entity, _), _| *entity != id);
        }
    }

    fn raycast(&self, ray: Ray) -> Option<RayHit> {
        let Ray {
            origin,
            direction,
            max_distance,
            ignore,
        } = ray;
        let ignored = ignore.map(|id| self.subtree(id)).unwrap_or_default();
        let mut nearest: Option<RayHit> = None;
        for (id, bounds) in self.colliders(|c| !matches!(c.body, Body::Sensor)) {
            if ignored.contains(&id) {
                continue;
            }
            let Some((distance, normal)) = ray_box(origin, direction, &bounds) else {
                continue;
            };
            if distance <= max_distance && nearest.is_none_or(|hit| distance < hit.distance) {
                nearest = Some(RayHit {
                    entity: id,
                    point: origin + direction * distance,
                    normal,
                    distance,
                });
            }
        }
        nearest
    }

    fn play_sound(&mut self, request: SoundRequest) -> Result<u64, String> {
        let asset = self.level.assets.get(&request.sound);
        let has_bank = self
            .level
            .assets
            .values()
            .any(|asset| asset.kind == AssetKind::SoundBank);
        if asset.is_none_or(|asset| asset.kind != AssetKind::Sound) && !has_bank {
            return Err(format!("the level has no sound `{}`", request.sound));
        }
        self.next_sound += 1;
        self.sounds.insert(self.next_sound, request);
        Ok(self.next_sound)
    }

    fn stop_sound(&mut self, handle: u64, _fade: Option<f32>) {
        self.sounds.remove(&handle);
    }

    fn set_sound_param(
        &mut self,
        name: &str,
        value: f32,
        handle: Option<u64>,
        _everyone: bool,
    ) -> Result<(), String> {
        if let Some(handle) = handle {
            if let Some(sound) = self.sounds.get_mut(&handle) {
                if let Some((_, slot)) = sound.params.iter_mut().find(|(k, _)| k == name) {
                    *slot = value;
                } else {
                    sound.params.push((name.to_owned(), value));
                }
            }
        } else {
            self.sound_params.insert(name.to_owned(), value);
        }
        Ok(())
    }

    fn set_sound_state(
        &mut self,
        name: &str,
        value: &str,
        handle: Option<u64>,
        _everyone: bool,
    ) -> Result<(), String> {
        if let Some(handle) = handle {
            if let Some(sound) = self.sounds.get_mut(&handle) {
                if let Some((_, slot)) = sound.states.iter_mut().find(|(k, _)| k == name) {
                    *slot = value.to_owned();
                } else {
                    sound.states.push((name.to_owned(), value.to_owned()));
                }
            }
        } else {
            self.sound_states.insert(name.to_owned(), value.to_owned());
        }
        Ok(())
    }

    fn play_music(&mut self, request: MusicRequest) -> Result<(), String> {
        self.music = Some(request);
        Ok(())
    }

    fn stop_music(&mut self, _fade: Option<f32>, _everyone: bool) -> Result<(), String> {
        self.music = None;
        Ok(())
    }

    fn play_stinger(&mut self, request: StingerRequest) -> Result<(), String> {
        self.stingers.push(request);
        Ok(())
    }

    fn set_bus_volume(&mut self, bus: &str, volume: f32, _fade: Option<f32>) -> Result<(), String> {
        self.bus_volumes.insert(bus.to_owned(), volume);
        Ok(())
    }

    fn apply_snapshot(&mut self, name: &str, _fade: Option<f32>) -> Result<(), String> {
        self.snapshot = Some(name.to_owned());
        Ok(())
    }

    fn play_effect(&mut self, request: EffectRequest) -> Result<u64, String> {
        let asset = self.level.assets.get(&request.effect);
        if asset.is_none_or(|asset| asset.kind != AssetKind::Effect) {
            return Err(format!("the level has no effect `{}`", request.effect));
        }
        if let Some(entity) = request.entity {
            self.thing(entity)?;
        }
        self.next_effect += 1;
        self.effects.insert(self.next_effect, request);
        Ok(self.next_effect)
    }

    fn stop_effect(&mut self, handle: u64) {
        self.effects.remove(&handle);
    }

    fn play_animation(
        &mut self,
        entity: EntityId,
        request: AnimationRequest,
    ) -> Result<(), String> {
        let thing = self.thing(entity)?;
        if thing.components.model.is_none() {
            return Err(format!("`{}` has no model to animate", thing.name));
        }
        self.animations.insert(entity, request);
        Ok(())
    }

    fn set_graph_value(
        &mut self,
        entity: EntityId,
        name: &str,
        value: GraphValue,
        _everyone: bool,
    ) -> Result<(), String> {
        self.thing(entity)?;
        self.graph_values.insert((entity, name.to_owned()), value);
        Ok(())
    }

    fn set_shape(
        &mut self,
        entity: EntityId,
        name: &str,
        weight: Option<f32>,
        _everyone: bool,
    ) -> Result<(), String> {
        self.thing(entity)?;
        let key = (entity, name.to_owned());
        match weight {
            Some(weight) => self.shapes.insert(key, weight),
            None => self.shapes.remove(&key),
        };
        Ok(())
    }

    fn shapes(&self, entity: EntityId) -> Result<BTreeMap<String, f32>, String> {
        if !self.exists(entity) {
            return Err(format!("entity {entity} no longer exists"));
        }
        let of = self.shapes.iter().filter(|((of, _), _)| *of == entity);
        Ok(of.map(|((_, name), v)| (name.clone(), *v)).collect())
    }

    fn graph_state(&self, entity: EntityId, _machine: &str) -> Result<Option<String>, String> {
        if self.exists(entity) {
            Ok(None)
        } else {
            Err(format!("entity {entity} no longer exists"))
        }
    }

    fn warp(&mut self, entity: EntityId, _name: &str, _to: Option<WarpTo>) -> Result<(), String> {
        self.thing(entity).map(|_| ())
    }

    fn graph_motion(&self, _entity: EntityId) -> Option<GraphMotion> {
        None
    }

    fn action(&self, action: &str) -> Result<f32, String> {
        let state = self.actions.get(action);
        Ok(state
            .ok_or_else(|| format!("there is no input action `{action}`"))?
            .0)
    }

    fn previous_action(&self, action: &str) -> Result<f32, String> {
        let state = self.actions.get(action);
        Ok(state
            .ok_or_else(|| format!("there is no input action `{action}`"))?
            .1)
    }

    fn show_text(&mut self, id: &str, text: ScreenText) {
        self.texts.insert(id.to_owned(), text);
    }

    fn clear_text(&mut self, id: Option<&str>) {
        match id {
            Some(id) => {
                self.texts.remove(id);
            }
            None => self.texts.clear(),
        }
    }

    fn show_menu(&mut self, id: &str, menu: Menu) {
        self.menus.insert(id.to_owned(), menu);
    }

    fn close_menu(&mut self, id: &str) {
        self.menus.remove(id);
    }

    fn show_screen(
        &mut self,
        name: &str,
        node: Node,
        options: ScreenOptions,
    ) -> Result<(), String> {
        self.screens.insert(name.to_owned(), (node, options));
        Ok(())
    }

    fn close_screen(&mut self, name: &str) {
        self.screens.remove(name);
    }

    fn screen_file(&self, asset: &str) -> Result<Arc<ScreenDef>, String> {
        let file = self.screen_files.get(asset).cloned();
        file.ok_or_else(|| format!("the level has no screen `{asset}`"))
    }

    fn hold_mouse(&mut self, held: bool) {
        self.mouse_held = held;
    }

    fn save_value(&mut self, key: &str, value: Option<ScriptValue>) -> Result<(), String> {
        match value {
            Some(value) => self.saved.insert(key.to_owned(), value),
            None => self.saved.remove(key),
        };
        Ok(())
    }

    fn load_value(&self, key: &str) -> Option<ScriptValue> {
        self.saved.get(key).cloned()
    }

    fn level_request(&mut self, request: LevelRequest) -> Result<(), String> {
        match &request {
            LevelRequest::Win(_) | LevelRequest::Lose(_) => {
                // Whoever touches the exit and an enemy at once gets what came first.
                self.outcome.get_or_insert(request);
            }
            LevelRequest::Load(name) if !self.level_names.contains(name) => {
                return Err(format!("there is no level `{name}`"));
            }
            LevelRequest::Load(_) | LevelRequest::Restart => self.change = Some(request),
        }
        Ok(())
    }

    fn log(&mut self, level: LogLevel, text: &str) {
        self.log.push((level, text.to_owned()));
    }
}

/// Distance and surface direction where a ray enters a box. A ray that starts inside misses.
fn ray_box(origin: Vec3, direction: Vec3, bounds: &Bounds) -> Option<(f32, Vec3)> {
    let (origin, direction) = (origin.to_array(), direction.to_array());
    let (center, half) = (bounds.center.to_array(), bounds.half.to_array());
    let mut enter = f32::NEG_INFINITY;
    let mut leave = f32::INFINITY;
    let mut normal = Vec3::ZERO;
    for axis in 0..3 {
        let offset = center[axis] - origin[axis];
        if direction[axis] == 0.0 {
            if offset.abs() > half[axis] {
                return None;
            }
            continue;
        }
        let sign = direction[axis].signum();
        let near = (offset - half[axis] * sign) / direction[axis];
        let far = (offset + half[axis] * sign) / direction[axis];
        if near > enter {
            enter = near;
            normal = unit(axis, -sign);
        }
        leave = leave.min(far);
    }
    (enter >= 0.0 && enter <= leave).then_some((enter, normal))
}
