//! The running level: the game as its scripts see it.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::sync::Arc;

use destruction_kit::Cause;
use foundation::hash::Fnv1a64Hasher;
use foundation::quat::Quat;
use foundation::transform::Transform;
use foundation::vec::Vec3;
use game_physics::VehicleMotion;
use game_script::space::{place, unplace};
use game_script::{
    AimHost, AnimationRequest, BreakCause, BreakEvent, BreakHost, Call, CallTarget, CarryHost,
    ClockHost, Contact, DecalHost, EffectRequest, EntityId, Event, FIRST_LOCAL_ID, GameHost,
    GraphMotion, GraphValue, JointBreak, JointHost, LevelRequest, LimpHost, LoadPoint, LogLevel,
    LookHost, MeetHost, Menu, MindHost, MusicRequest, NavHost, NetRules, PathHost, PlantHost,
    PlayerId, PlayerInfo, Ray, RayHit, ScreenOptions, ScreenText, ScriptBinding, ScriptRuntime,
    ScriptValue, SequenceHost, Shove, Side, SightHost, SoundRequest, Spawned, StingerRequest,
    WarpTo, WaterHost, WordHost,
};
use gpu::scene::{Quality, Smoothing};
use live_link::level_document::{
    self, AssetKind, Body, Collider, Components, FIRST_RUNTIME_ENTITY_ID, GroundLayer,
    ResolvedEntity, Shape,
};
use threads::Pool;

use super::assets::Assets;
use super::bank::MAX_PARAMS;
use super::bodies::Bodies;
use super::breaking::{News, Recipe};
use super::carry::Reach;
use super::clock::Clock;
use super::crew::Crew;
use super::decals::Decals;
use super::effects::{self, Effects};
use super::entities::{Entities, Entity};
use super::far::Far;
use super::input::{ActionState, Input};
use super::laid::MovedPaths;
use super::languages::Spoken;
use super::lives::Lives;
use super::look::{LOOK, Looks};
use super::looks::{self, Blurs};
use super::meet::Meet;
use super::memory::Memory;
use super::minds::Minds;
use super::models::{Animation, Animations, GraphEvent, GraphSaid, Mark, Rig};
use super::net::apart::Apart;
use super::net::party::{
    GivenValue, NewCall, NewEffect, NewMusic, NewSound, NewSoundParam, NewSoundState, Party,
    PlayedClip,
};
use super::net::past::Past;
use super::net::state::{Motion, MotionBody};
use super::planted::Planted;
use super::plants;
use super::project::{Files, LoadedLevel};
use super::rides::Rides;
use super::saves::Saves;
use super::screen::Screen;
use super::sequences::Sequences;
use super::sight::Sight;
use super::solid::{SolidGround, could_fall, lots};
use super::sound::Sounds;
use super::stream::{Scripts, Stream, copy_of, needs_of};
use super::touch::{felt, layer_at, surfaces};
use super::walk::{Tiles, Walk};
use super::water::Waters;

/// Shapes are kept and sent like the values of an animation graph, under names that begin with this
/// and that no graph has.
const SHAPE: &str = "\u{2}";
/// And a tag that a script gave or took away is one with this before it.
const TAG: &str = "\u{4}";

/// Length of a step in seconds.
pub const STEP: f64 = 1.0 / 60.0;

/// The terrain is an entity too, so that scripts can ask what they hit. No level uses this id.
pub const TERRAIN_ENTITY: EntityId = FIRST_RUNTIME_ENTITY_ID - 1;

/// Figures that one thread moves at once.
const TOGETHER: usize = 4;

/// Messages kept until someone reads them.
const MAX_LOG: usize = 1_000;

/// When scripts run.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Moment {
    Step,
    /// In a frame, this part of the way from the step before to the last one.
    Frame(f32),
}

#[derive(Debug)]
pub struct World {
    pub(super) level: Rc<LoadedLevel>,
    /// How many levels were there before, counting each time that one started over.
    entered: u32,
    pub(super) entities: Entities,
    pub(super) bodies: Bodies,
    pub(super) animations: Animations,
    pub(super) sequences: Sequences,
    pub(super) rides: Rides,
    pub(super) moved_paths: MovedPaths,
    pub(super) waters: Waters,
    pub(super) input: Input,
    pub(super) screen: Screen,
    pub(super) spoken: Spoken,
    pub(super) saves: Saves,
    pub(super) sounds: Sounds,
    /// What the player has chosen, for all levels.
    pub(super) quality: Quality,
    /// When a player has chosen one. Otherwise the quality says it.
    pub(super) smoothing: Option<Smoothing>,
    pub(super) blurs: Blurs,
    pub(super) gpu_ms: Option<f64>,
    pub(super) effects: Effects,
    pub(super) decals: Decals,
    pub(super) planted: Planted,
    pub(super) looks: Looks,
    pub(super) lives: Lives,
    pub(super) moment: Moment,
    /// The first win or loss.
    pub(super) outcome: Option<LevelRequest>,
    /// Another level, or this one again, once the step is over.
    pub(super) change: Option<LevelRequest>,
    /// Every level, with the reason if it cannot be played.
    pub(super) levels: BTreeMap<String, Option<String>>,
    pub(super) party: Party,
    pub(super) assets: Assets,
    pub(super) stream: Stream,
    /// Ground that comes in tiles.
    pub(super) solid: Option<SolidGround>,
    pub(super) far: Far,
    pub(super) walk: Walk,
    pub(super) minds: Minds,
    pub(super) files: Arc<Files>,
    pub(super) crew: Arc<Crew>,
    /// For what a step waits for.
    pub(super) pool: Pool,
    /// What scripts are still to hear about things that broke.
    pub(super) breaks: Vec<(EntityId, BreakEvent)>,
    /// What they are still to hear about joints that gave way.
    pub(super) joint_breaks: Vec<(EntityId, JointBreak)>,
    /// What moves along with something that is not here, and where it will be next to that.
    pub(super) waiting: BTreeMap<EntityId, (EntityId, Transform)>,
    /// What is on its way to its place next to what carries it.
    pub(super) reaching: BTreeMap<EntityId, Reach>,
    /// Broken things whose parts moved in the last step.
    stirred: BTreeSet<EntityId>,
    log: Vec<(LogLevel, String)>,
    pub(super) meet: Meet,
    pub(super) clock: Clock,
    pub(super) sight: Sight,
    next_id: EntityId,
    next_local: EntityId,
}

/// What a world has whichever level it is in.
#[derive(Debug)]
pub(super) struct Setup {
    /// Every level, with the reason if it cannot be played.
    pub levels: BTreeMap<String, Option<String>>,
    pub input: Input,
    pub saves: Saves,
    pub party: Party,
    pub files: Arc<Files>,
    pub crew: Arc<Crew>,
    /// See [`Stream`].
    pub smooth: bool,
    /// For what a sound leaves to chance.
    pub seed: u64,
    /// Who computes. The game is the same with any number of threads.
    pub pool: Pool,
    pub meet: Meet,
    pub spoken: Spoken,
    /// Where the tiles of walking surfaces are kept.
    pub tiles: Arc<Tiles>,
}

impl World {
    /// Sets up a level and returns the scripts to start.
    pub(super) fn new(level: Rc<LoadedLevel>, setup: Setup) -> Result<(Self, Scripts), String> {
        let Setup {
            levels,
            input,
            saves,
            party,
            files,
            crew,
            smooth,
            seed,
            pool,
            meet,
            spoken,
            tiles,
        } = setup;
        let mut world = Self {
            bodies: Bodies::new(
                Vec3::from_array(level.document.world.gravity),
                level.map.crowd,
                pool.clone(),
            )?,
            assets: Assets::new(files.clone(), crew.clone(), &level),
            stream: Stream::new(&level.document, smooth),
            solid: None,
            far: Far::new(level.document.world.parts, &level.map),
            walk: Walk::new(&level.document, pool.clone(), Some(tiles)),
            minds: Minds::new(seed),
            files,
            crew,
            pool,
            level,
            entered: 0,
            entities: Entities::default(),
            animations: Animations::new(),
            sequences: Sequences::default(),
            rides: Rides::default(),
            moved_paths: MovedPaths::default(),
            waters: Waters::default(),
            input,
            screen: Screen::default(),
            spoken,
            saves,
            sounds: Sounds::new(seed),
            quality: Quality::default(),
            smoothing: None,
            blurs: Blurs::default(),
            gpu_ms: Some(looks::GPU_MS),
            effects: Effects::default(),
            decals: Decals::default(),
            planted: Planted::default(),
            looks: Looks::default(),
            lives: Lives::default(),
            moment: Moment::Step,
            outcome: None,
            change: None,
            levels,
            party,
            breaks: Vec::new(),
            joint_breaks: Vec::new(),
            waiting: BTreeMap::new(),
            reaching: BTreeMap::new(),
            stirred: BTreeSet::new(),
            log: Vec::new(),
            meet,
            clock: Clock::default(),
            sight: Sight::default(),
            next_id: FIRST_RUNTIME_ENTITY_ID,
            next_local: FIRST_LOCAL_ID,
        };
        world.speak(world.spoken.first())?;
        world.screen.enter(&world.level)?;
        let scripts = world.recall_and_fill()?;
        world.walk_begin()?;
        Ok((world, scripts))
    }

    /// How many levels were there before this one, counting each time that one started over.
    pub(super) const fn entered(&self) -> u32 {
        self.entered
    }

    /// Particles go on by one step.
    pub(super) fn step_effects(&mut self) {
        profiler::zone!("particles");
        let air = effects::air(&self.level.document.world);
        let (entities, bodies) = (&self.entities, &self.bodies);
        (self.effects).step(STEP as f32, entities, bodies, &air, &self.pool);
    }

    /// Goes to a level, or back to the start of this one. Input, saves and the log stay.
    pub(super) fn enter(&mut self, level: Rc<LoadedLevel>, past: Past) -> Result<Scripts, String> {
        self.party.forget_entities(past);
        self.entered = self.entered.wrapping_add(1);
        self.stream = Stream::new(&level.document, self.stream.is_smooth());
        self.far = Far::new(level.document.world.parts, &level.map);
        let tiles = self.walk.kept().cloned();
        self.walk = Walk::new(&level.document, self.pool.clone(), tiles);
        self.minds.restart();
        self.assets = Assets::new(self.files.clone(), self.crew.clone(), &level);
        self.bodies = Bodies::new(
            Vec3::from_array(level.document.world.gravity),
            level.map.crowd,
            self.pool.clone(),
        )?;
        self.level = level;
        if self.level.instead() != self.files.instead() {
            // It was read before the player chose another language.
            self.level = Rc::new(self.level.with_files(&self.files)?);
        }
        self.entities = Entities::default();
        self.animations.clear();
        self.sequences.clear();
        self.rides.clear();
        self.moved_paths = MovedPaths::default();
        self.waters = Waters::default();
        self.screen.enter(&self.level)?;
        self.sounds.restart();
        self.effects.restart();
        self.decals.restart();
        self.looks.clear();
        self.lives.clear();
        self.clock.restart();
        self.sight = Sight::default();
        self.breaks.clear();
        self.joint_breaks.clear();
        self.waiting.clear();
        self.stirred.clear();
        self.outcome = None;
        self.change = None;
        self.next_id = FIRST_RUNTIME_ENTITY_ID;
        self.next_local = FIRST_LOCAL_ID;
        let scripts = self.recall_and_fill()?;
        self.walk_begin()?;
        Ok(scripts)
    }

    /// Makes the level, as the saved game knows it.
    fn recall_and_fill(&mut self) -> Result<Scripts, String> {
        self.recall();
        let scripts = self.fill()?;
        if self.remembers()
            && let Some(memory) = self.saves.level(&self.level.name)
        {
            let marks = memory.marks.clone();
            self.put_back_marks(&marks);
        }
        Ok(scripts)
    }

    /// Whether the saved game keeps what this level is like.
    pub(super) fn remembers(&self) -> bool {
        self.level.document.world.remember && self.party.side.server
    }

    /// Puts what the level is like now into the saved game. What players own is left out, because
    /// they get it when they come.
    pub(super) fn remember(&mut self, scripts: &ScriptRuntime) {
        if !self.remembers() {
            return;
        }
        let mut groups = self.stream.kept.clone();
        for (root, entity) in self.entities.iter() {
            let other = root == TERRAIN_ENTITY || root >= FIRST_LOCAL_ID;
            if other || entity.parent.is_some() || self.party.owners.contains_key(&root) {
                continue;
            }
            let kept = self.keep(root, |id| scripts.kept(id));
            if kept.says_something() {
                groups.insert(root, Arc::new(kept));
            }
        }
        let marks = self.kept_marks();
        let memory = Memory {
            next: self.next_id,
            marks,
            daylight: self.sight.daylight,
            layers: self.stream.layers.clone(),
            gone: self.stream.gone.clone(),
            felled: self.planted.felled.clone(),
            groups,
        };
        self.saves.keep_level(&self.level.name, Some(memory));
    }

    /// Prepares a new level to be as the saved game has it.
    fn recall(&mut self) {
        let mut felled = Vec::new();
        if let Some(memory) = self
            .saves
            .level(&self.level.name)
            .filter(|_| self.remembers())
        {
            self.next_id = memory.next.max(FIRST_RUNTIME_ENTITY_ID);
            self.stream.recall(&self.level.document, memory);
            felled.clone_from(&memory.felled);
            self.sight.daylight = memory.daylight;
        }
        self.planted = Planted::new(&self.level, felled);
    }

    pub(super) fn add_ground(&mut self, level: &LoadedLevel) -> Result<(), String> {
        if level.ground.is_some() || level.land.is_some() {
            let entity = ResolvedEntity {
                id: TERRAIN_ENTITY,
                name: "Terrain".to_owned(),
                parent: None,
                transform: Transform::IDENTITY,
                components: Components::default(),
                prefab: None,
            };
            self.entities.add(vec![entity]);
            let terrain = level.document.terrain.as_ref();
            let layers = felt(terrain, &level.materials);
            let added = match (&level.ground, &level.land) {
                (Some(ground), _) => {
                    self.bodies
                        .add_ground(TERRAIN_ENTITY, ground, terrain, &layers)
                }
                (None, Some(land)) => {
                    let size = terrain.map_or(1.0, |t| t.size);
                    let grove = self.planted.grove.clone();
                    let solid = SolidGround::new(land.clone(), size, grove);
                    self.solid = Some(solid.with_surfaces(surfaces(&layers)));
                    self.bodies.add_wide_ground(TERRAIN_ENTITY)
                }
                (None, None) => Ok(()),
            };
            let added = added.and_then(|()| match self.solid {
                Some(_) => Ok(()),
                None => self.replant_solid(&plants::Area::ALL),
            });
            added.map_err(|e| format!("the terrain: {e}"))?;
        }
        Ok(())
    }

    /// Puts what stands in the way in an area into the physics again.
    pub(super) fn replant_solid(&mut self, area: &plants::Area) -> Result<(), String> {
        let Some(grove) = &self.planted.grove else {
            return Ok(());
        };
        if let Some(solid) = &mut self.solid {
            for (key, posts, at) in solid.replant(grove.clone(), area, &self.crew)? {
                self.bodies.put_posts(TERRAIN_ENTITY, key, &posts, at)?;
            }
            return Ok(());
        }
        for (key, _, lot) in lots(grove.size(), area) {
            let posts = grove.posts(&lot)?;
            (self.bodies).put_posts(TERRAIN_ENTITY, key, &posts, Vec3::ZERO)?;
        }
        Ok(())
    }

    /// Adds entities with everything that belongs to them, or nothing at all.
    pub(super) fn add(&mut self, group: Vec<ResolvedEntity>) -> Result<Scripts, String> {
        let ids: Vec<EntityId> = group.iter().map(|entity| entity.id).collect();
        self.entities.add(group);
        let mut scripts = Vec::new();
        let equipped = ids
            .iter()
            .try_for_each(|&id| self.equip(id, &mut scripts).map_err(|error| (id, error)));
        if let Err((id, error)) = equipped.and_then(|()| self.hang_at_start(&ids)) {
            let name = self.name(id).unwrap_or_default();
            let error = format!("entity {id} `{name}`: {error}");
            for id in ids {
                self.take_out(id);
            }
            return Err(error);
        }
        if !self.level.materials.is_empty() {
            ids.iter().for_each(|&id| self.hold_tyres(id));
        }
        self.walk_added(&ids);
        self.fall_at_start(&ids)?;
        self.carry_waiting(&ids);
        Ok(scripts)
    }

    /// Starts the components of a new entity.
    fn equip(&mut self, id: EntityId, scripts: &mut Scripts) -> Result<(), String> {
        let level = &self.level;
        let Some(entity) = self.entities.get(id) else {
            return Ok(());
        };
        let parts = &entity.components;
        for model in models_of(parts) {
            self.assets.hold(model);
        }
        if let Some(falling) = parts.falling {
            self.bodies.falls.insert(id, falling);
        }
        if let Some(collider) = &parts.collider {
            let assets = &self.assets;
            let mesh = |name: &str| assets.model(name).map(|model| &model.solid);
            if self.is_lifted(id, collider) {
                self.bodies.lift(id);
            } else {
                let collider = self.role(id, collider);
                self.bodies.add(id, &collider, entity.world(), mesh)?;
            }
            if self.solid.is_some() && could_fall(collider.body) {
                // There may be no ground under it yet.
                self.stream.look_soon();
            }
        }
        if let Some(recipe) = Recipe::of(parts, entity.world().scale)
            && let Some(model) = &parts.model
        {
            let name = recipe.name(&model.asset);
            let pieces = self.assets.model(&name).cloned();
            let pieces = pieces.ok_or("the pieces it breaks into are not loaded")?;
            self.assets.hold(&name);
            let led = !self.party.side.server && !self.is_local(id);
            self.bodies.add_pieces(id, &name, pieces, led);
        }
        if parts.vehicle.is_some() {
            self.bodies.vehicles.add(id);
        }
        self.waters.add(id, parts, entity.world());
        if self.thinks(id) {
            self.minds.add(id, parts);
        }
        let joint = parts.joint.clone();
        let sequence = parts.sequence.clone();
        let rides = parts.rides.clone();
        let model = parts.model.as_ref();
        let animation = match model.and_then(|model| model.animation.as_ref()) {
            Some(level_document::Animation::Clip(clip)) => {
                Some(start_clip(&self.assets, entity, clip, true, 1.0)?)
            }
            Some(level_document::Animation::Graph(graph)) => {
                Some(start_graph(&self.assets, entity, graph)?)
            }
            None => None,
        };
        if let Some(animation) = animation {
            self.animations.insert(id, animation);
        }
        if let Some(sound) = parts.sound.as_ref().filter(|sound| sound.autoplay) {
            self.sounds.carry(id, sound, &entity.world());
        }
        if let Some(effect) = parts.effect.as_ref().filter(|_| self.party.side.shows) {
            let loaded = level.effects.get(&effect.asset);
            let loaded = loaded.ok_or_else(|| format!("there is no effect `{}`", effect.asset))?;
            let request = EffectRequest {
                effect: effect.asset.clone(),
                entity: Some(id),
                at: Vec3::ZERO,
                rotation: Quat::IDENTITY,
                amount: effect.amount,
                size: effect.size,
                speed: effect.speed,
                tint: effect.tint,
                everyone: false,
            };
            let air = effects::air(&level.document.world);
            self.effects
                .play_own(loaded, &request, &self.entities, &air);
        }
        if let Some(script) = &parts.script {
            let asset = level.document.assets.get(&script.asset);
            let asset = asset.ok_or_else(|| format!("there is no script `{}`", script.asset))?;
            let params = script.params.iter().map(|(k, v)| (k.clone(), v.into()));
            let binding = ScriptBinding {
                script: asset.path.clone(),
                params: params.collect(),
            };
            scripts.push((id, binding, None));
        }
        if let Some(joint) = joint {
            self.add_joint(id, joint);
        }
        if let Some(sequence) = sequence {
            self.sequence_at_start(id, &sequence)?;
        }
        if let Some(rides) = rides {
            self.ride_at_start(id, &rides);
        }
        Ok(())
    }

    /// What the server moves is only shown by the computers of players, where it pushes others but
    /// does not fall or walk by itself.
    pub(super) fn role<'a>(&self, id: EntityId, collider: &'a Collider) -> Cow<'a, Collider> {
        if self.moves_here(id) && !self.sequences.is_led(id)
            || matches!(collider.body, Body::Static | Body::Sensor | Body::Kinematic)
        {
            return Cow::Borrowed(collider);
        }
        Cow::Owned(Collider {
            body: Body::Kinematic,
            ..collider.clone()
        })
    }

    /// Whether physics and scripts of this computer decide where an entity goes.
    pub(super) fn moves_here(&self, id: EntityId) -> bool {
        self.party.side.server
            || self.is_local(id)
            || self.party.predicted.contains(&id)
            || self.party.pushed.contains(&id)
    }

    /// Whether an entity falls by itself wherever it is calculated.
    pub(super) fn falls(&self, id: EntityId) -> bool {
        let entity = self.entities.get(id);
        entity.is_some_and(|entity| matches!(body(entity), Some(Body::Dynamic { .. })))
    }

    /// Whether an entity is a body of its own that nothing holds, on wheels or not. Where the parts
    /// of something broken or limp go, and what is carried or held by a joint, only the server
    /// knows. What a cutscene leads goes where the cutscene says.
    pub(super) fn is_free(&self, id: EntityId) -> bool {
        let held = self.is_carried(id) || self.bodies.is_held(id);
        self.bodies.is_whole(id) && !held && !self.sequences.is_led(id)
    }

    /// Lets something of the server fall here as well, or not any more.
    pub(super) fn let_fall(&mut self, id: EntityId, here: bool) -> Result<(), String> {
        let changed = match here {
            true => self.party.pushed.insert(id),
            false => self.party.pushed.remove(&id),
        };
        match changed {
            true => self.fit_body(id),
            false => Ok(()),
        }
    }

    /// Says whether this computer moves an entity ahead of the server from now on.
    pub(super) fn predict(&mut self, id: EntityId, ahead: bool) -> Result<(), String> {
        let changed = match ahead {
            true => self.party.predicted.insert(id),
            false => self.party.predicted.remove(&id),
        };
        match changed {
            true => self.fit_body(id),
            false => Ok(()),
        }
    }

    /// Gives an entity the kind of body for whoever moves it now.
    pub(super) fn fit_body(&mut self, id: EntityId) -> Result<(), String> {
        let Some(entity) = self.entities.get(id) else {
            return Ok(());
        };
        let Some(collider) = &entity.components.collider else {
            return Ok(());
        };
        if self.is_lifted(id, collider) {
            return Ok(());
        }
        let collider = self.role(id, collider);
        if self.bodies.kind(id) == Some(collider.body) {
            return Ok(());
        }
        let assets = &self.assets;
        let mesh = |name: &str| assets.model(name).map(|model| &model.solid);
        self.bodies.change(id, &collider, entity.world(), mesh)
    }

    /// Puts an entity next to what it moves along with, for places that come from the server.
    /// `jump` leaves out the way between.
    pub(super) fn put(&mut self, id: EntityId, local: Transform, jump: bool) -> Result<(), String> {
        if let Some((_, waits)) = self.waiting.get_mut(&id) {
            *waits = local;
            return Ok(());
        }
        let Some(old) = self.entities.get(id) else {
            return Ok(());
        };
        let resized = old.local().scale != local.scale;
        let fits = |s: f32| (1e-6..1e6).contains(&s.abs());
        if resized && !local.scale.to_array().into_iter().all(fits) {
            // Before anything has changed: a body of no size cannot be made later either.
            let mut along = self.entities.riders(id).into_iter();
            if along.any(|id| self.bodies.kind(id).is_some() || self.bodies.is_lifted(id)) {
                return Err(format!("nothing solid can have the size {:?}", local.scale));
            }
        }
        let mut changed = Vec::new();
        self.entities.place_next(id, local, &mut changed);
        if jump {
            self.entities.arrive(id);
        }
        for id in changed {
            let Some(at) = self.entities.get(id).map(Entity::world) else {
                continue;
            };
            if resized {
                self.bodies.resize(id, at.scale)?;
            }
            if jump || resized {
                self.bodies.jump(id, at)?;
            } else {
                self.bodies.place(id, at)?;
            }
        }
        Ok(())
    }

    /// The same for what a server says. A size that nothing can have does not end the game.
    pub(super) fn put_as_told(&mut self, id: EntityId, local: Transform, jump: bool) {
        if let Err(why) = self.put(id, local, jump) {
            self.complain(&format!("entity {id} cannot be there: {why}"));
        }
    }

    /// Whether something falls by itself now, or an error if it never does.
    fn can_push(&self, id: EntityId) -> Result<bool, String> {
        let found = self.known(id)?;
        let collider = found.components.collider.as_ref();
        if !collider.is_some_and(|c| matches!(c.body, Body::Dynamic { .. })) {
            let name = &found.name;
            return Err(format!(
                "`{name}` cannot be pushed; it needs a dynamic collider"
            ));
        }
        let led = self.sequences.is_led(id) || self.bodies.is_broken(id);
        let falls = matches!(self.bodies.kind(id), Some(Body::Dynamic { .. }));
        Ok(falls && !led && !self.is_carried(id) && self.bodies.is_whole(id))
    }

    /// How an entity that a player steers moves.
    pub(super) fn motion(&self, id: EntityId) -> Option<Motion> {
        let entity = self.entities.get(id)?;
        let body = match self.bodies.kind(id) {
            Some(Body::Character { .. }) => {
                let motion = self.bodies.motion(id)?;
                let ground = motion.ground.filter(|ground| {
                    let fixed = matches!(self.bodies.kind(*ground), None | Some(Body::Static));
                    !fixed
                });
                let ride = ground
                    .and_then(|ground| self.bodies.stand(ground))
                    .map(|ground| {
                        let at = Transform::new(motion.position, Quat::IDENTITY, Vec3::ONE);
                        unplace(ground, at).translation
                    });
                MotionBody::Character { motion, ride }
            }
            Some(Body::Kinematic) => MotionBody::Kinematic {
                velocity: self.bodies.drive(id),
            },
            Some(Body::Dynamic { .. }) => {
                let (velocity, spin) = self.bodies.fall(id)?;
                MotionBody::Loose {
                    velocity,
                    spin,
                    pedals: self.bodies.vehicles.pedals(id),
                    rolls: self.bodies.physics.vehicle_motion(id).cloned(),
                }
            }
            _ => MotionBody::None,
        };
        let local = entity.local();
        Some(Motion { local, body })
    }

    /// Puts an entity back into a motion, on top of the ground as it is here.
    pub(super) fn set_motion(&mut self, id: EntityId, motion: &Motion) -> Result<(), String> {
        let mut local = motion.local;
        let mut body = motion.body.clone();
        if let MotionBody::Character { motion, ride } = &mut body
            && let Some(ride) = ride
            && let Some(ground) = motion.ground.and_then(|ground| self.bodies.stand(ground))
        {
            let next = Transform::new(*ride, Quat::IDENTITY, Vec3::ONE);
            let there = place(ground, next).translation;
            // It hangs on nothing, or its place next to the parent would not follow from this.
            if self.parent(id).is_none() {
                local.translation = there;
            }
            motion.position = there;
        }
        self.put(id, local, true)?;
        match body {
            MotionBody::Character { motion, .. } => {
                // Its ground may be something that this computer does not have.
                if self.bodies.motion(id).is_some() {
                    self.bodies.set_motion(id, &motion)?;
                }
            }
            MotionBody::Kinematic { velocity } => {
                if matches!(self.bodies.kind(id), Some(Body::Kinematic)) {
                    self.bodies.set_velocity(id, velocity)?;
                }
            }
            MotionBody::Loose {
                velocity,
                spin,
                pedals,
                rolls,
            } => {
                if matches!(self.bodies.kind(id), Some(Body::Dynamic { .. })) {
                    self.bodies.set_fall(id, velocity, spin)?;
                }
                if let Some(pedals) = pedals.filter(|_| self.bodies.vehicles.has(id)) {
                    self.steer_vehicle(id, pedals)?;
                }
                if let Some(here) = self.bodies.physics.vehicle_motion(id) {
                    let (count, gear, shift) = (here.wheels.len(), here.gear, here.shift);
                    let mut rolls = rolls.unwrap_or(VehicleMotion {
                        wheels: Vec::new(),
                        gear,
                        shift,
                    });
                    // Nobody says how fast the wheels of others turn, and one may not have come yet.
                    if rolls.wheels.len() != count {
                        rolls.wheels.clear();
                    }
                    let physics = &mut self.bodies.physics;
                    let set = physics.set_vehicle_motion(id, &rolls);
                    set.map_err(|e| e.to_string())?;
                }
            }
            MotionBody::None => {}
        }
        Ok(())
    }

    /// Remembers where moving things are, for shots of players who see them later.
    pub(super) fn record_past(&mut self, step: super::net::state::Step) {
        let moved = self.entities.moved();
        let solid = moved.filter(|(id, _)| self.bodies.kind(*id).is_some());
        let ways = solid.map(|(id, entity)| (id, entity.before(), entity.world()));
        self.party.past.record(step, ways);
    }

    /// What the animation graphs say of all that this computer moves ahead of the server.
    pub(super) fn predicted_graphs(&self) -> BTreeMap<EntityId, GraphSaid> {
        let said = |id: &EntityId| Some((*id, self.animations.get(id)?.said()?));
        self.party.predicted.iter().filter_map(said).collect()
    }

    /// Notes that others may have to hear about an entity.
    pub(super) fn note(&mut self, id: EntityId) {
        if self.party.tells() && !self.is_local(id) {
            self.party.news.changed.insert(id);
        }
    }

    /// Plays one step of all animation graphs, and returns what their clips mark.
    pub(super) fn step_graphs(&mut self) -> Result<Vec<(EntityId, GraphEvent)>, String> {
        self.rise_when_free()?;
        self.pose_limp()?;
        if self.party.side.server {
            self.looks.clock += 1.0;
        }
        let all = self.animations.iter_mut();
        let mut all: Vec<_> = all.map(|(id, it)| (*id, it, Ok(()))).collect();
        self.pool
            .change(&mut all, TOGETHER, |(_, animation, done)| {
                animation.advance(STEP);
                *done = animation.step(STEP);
            });
        let mut events = Vec::new();
        for (id, animation, done) in all {
            done.map_err(|e| format!("the animation graph of entity {id}: {e}"))?;
            events.extend(animation.take_events().into_iter().map(|event| (id, event)));
        }
        self.carry()?;
        self.follow_goals()?;
        Ok(events)
    }

    /// Everything counts as having arrived, and the controls are read.
    pub(super) fn begin_step(&mut self) {
        self.note_pace();
        self.entities.begin_step();
        for animation in self.animations.values_mut() {
            animation.begin_step();
        }
        self.input.begin_step(self.screen.has_input());
    }

    /// Moves everything by one step and returns what began or stopped touching.
    pub(super) fn simulate(&mut self) -> Result<Vec<Contact>, String> {
        profiler::zone!("physics");
        self.mend_joints();
        self.mend_vehicles();
        self.float()?;
        let contacts = self.bodies.step(STEP as f32)?;
        let mut moved: Vec<(usize, EntityId, Transform)> = Vec::new();
        // Most of what a player's computer has goes where the server says.
        for (id, at) in self.bodies.moved(|id| self.moves_here(id)) {
            let Some(entity) = self.entities.get(id) else {
                continue;
            };
            let old = entity.world();
            // Characters stand upright whichever way they face.
            let rotation = if is_character(entity) {
                old.rotation
            } else {
                at.rotation
            };
            let new = Transform::new(at.translation, rotation, old.scale);
            if new != old {
                moved.push((self.depth(id), id, new));
            }
        }
        for (id, to) in self.lying() {
            let Some(entity) = self.entities.get(id) else {
                continue;
            };
            let old = entity.world();
            let new = Transform::new(to, old.rotation, old.scale);
            if new != old {
                moved.push((self.depth(id), id, new));
            }
        }
        // What hangs on something else comes first, so that its own way is not lost when it is
        // carried along.
        moved.sort_by_key(|(depth, id, _)| (std::cmp::Reverse(*depth), *id));
        let mut changed = Vec::new();
        for (_, id, new) in moved {
            changed.clear();
            // Falling things do not hang on anything.
            let bodies = &self.bodies;
            let free = |id: EntityId, entity: &Entity| bodies.goes_alone(id, entity);
            self.entities.place(id, new, free, &mut changed);
            self.note(id);
            for child in changed.iter().filter(|child| **child != id) {
                if let Some(entity) = self.entities.get(*child) {
                    self.bodies.place(*child, entity.world())?;
                }
            }
        }
        self.come_apart();
        self.part_joints();
        self.turn_wheels();
        if self.party.tells() {
            let now = self.bodies.stirring();
            // Whatever has just come to rest moved a little before that.
            let before = std::mem::replace(&mut self.stirred, now.clone());
            for id in now.union(&before) {
                self.note(*id);
            }
        }
        Ok(contacts)
    }

    /// Breaks something like the server did. `before` is what was known until now, and `old` says
    /// that this is no news any more.
    pub(super) fn come_apart_as_told(
        &mut self,
        id: EntityId,
        now: &Apart,
        before: Option<&Apart>,
        old: bool,
    ) -> Result<(), String> {
        if self.bodies.broken_share(id).is_none() {
            return Ok(());
        }
        let news = News {
            joints: now.joints(),
            gone: now.gone(),
            main: now.main.map(|piece| piece as usize),
            guided: &now.guided(),
            blast: now.new_blast(before),
            old,
        };
        if let Err(why) = self.bodies.follow(id, news) {
            // The game goes on, with something whole where the others see it broken.
            self.log(LogLevel::Error, &why);
        }
        Ok(())
    }

    /// Dust, sound and news for scripts from what broke in this step.
    fn come_apart(&mut self) {
        for broke in self.bodies.take_broke() {
            let id = broke.entity;
            let Some(entity) = self.entities.get(id) else {
                continue;
            };
            let Some(breakable) = &entity.components.breakable else {
                continue;
            };
            if let Some(sound) = &breakable.sound {
                let request = SoundRequest {
                    sound: sound.clone(),
                    at: Some(broke.at),
                    on: None,
                    // A square metre is as loud as it gets.
                    volume: (0.2 + broke.area.sqrt()).min(1.0),
                    pitch: 1.0,
                    looping: false,
                    start: 0.0,
                    params: Vec::new(),
                    states: Vec::new(),
                    seed: 0,
                    everyone: false,
                };
                self.sounds.play(request, None);
            }
            let dust = breakable.dust.as_ref().filter(|_| self.party.side.shows);
            if let Some(name) = dust
                && let Some(loaded) = self.level.effects.get(name)
            {
                let air = effects::air(&self.level.document.world);
                for (at, way, area) in &broke.spots {
                    let request = EffectRequest {
                        effect: name.clone(),
                        entity: None,
                        at: *at,
                        rotation: up_to(*way),
                        amount: (area * 4.0).clamp(0.2, 1.0),
                        size: 1.0,
                        speed: 1.0,
                        tint: [1.0; 4],
                        everyone: false,
                    };
                    self.effects.play(loaded, &request, &self.entities, &air);
                }
            }
            let event = BreakEvent {
                position: broke.at,
                strength: broke.strength,
                area: broke.area,
                share: broke.share,
                cause: match broke.cause {
                    Cause::Impact => BreakCause::Impact,
                    Cause::Blast => BreakCause::Blast,
                    Cause::Script => BreakCause::Script,
                    Cause::Load => BreakCause::Load,
                },
            };
            if self.party.side.server || self.is_local(id) {
                self.breaks.push((id, event));
            }
            self.walk_broken(id);
            self.note(id);
        }
    }

    pub(super) fn depth(&self, id: EntityId) -> usize {
        self.entities.depth(id)
    }

    /// Whether there is a level of this name without anything wrong.
    /// How many seconds a clip of an entity's figure takes.
    pub(super) fn clip_length(&self, id: EntityId, clip: &str) -> Result<f64, String> {
        let (asset, rig) = rig_of(&self.assets, self.known(id)?)?;
        let length = rig.clip_length(clip);
        length.ok_or_else(|| format!("model `{asset}` has no clip `{clip}`"))
    }

    pub(super) fn can_play(&self, name: &str) -> Result<(), String> {
        match self.levels.get(name) {
            None => Err(format!("there is no level `{name}`")),
            Some(Some(problem)) => Err(format!("level `{name}` cannot be played: {problem}")),
            Some(None) => Ok(()),
        }
    }

    pub fn entities(&self) -> &Entities {
        &self.entities
    }

    pub(super) fn screen_mut(&mut self) -> &mut Screen {
        &mut self.screen
    }

    pub fn screen(&self) -> &Screen {
        &self.screen
    }

    pub fn input(&self) -> &Input {
        &self.input
    }

    fn input_state(&self, action: &str) -> Result<ActionState, String> {
        let state = match self.moment {
            Moment::Step => self.input.state(action),
            Moment::Frame(_) => self.input.frame_state(action),
        };
        state.ok_or_else(|| no_action(action))
    }

    pub fn input_mut(&mut self) -> &mut Input {
        &mut self.input
    }

    pub fn saved(&self, key: &str) -> Option<&ScriptValue> {
        self.saves.get(key)
    }

    /// The animation of an entity.
    pub fn animation(&self, id: EntityId) -> Option<&Animation> {
        self.animations.get(&id)
    }

    /// Everything scripts wrote, and every fault, since the last call.
    pub fn take_log(&mut self) -> Vec<(LogLevel, String)> {
        std::mem::take(&mut self.log)
    }

    /// Differs as soon as places, movement or properties differ. What frames move is left out,
    /// because computers draw at different speeds.
    pub(super) fn hash(&self, hash: &mut Fnv1a64Hasher) {
        hash.update(&self.bodies.checksum().to_le_bytes());
        for (id, entity) in self.entities.iter() {
            hash.update(&id.to_le_bytes());
            if !entity.placed_by_frame() {
                let at = entity.world();
                let parts = [at.translation, at.scale]
                    .into_iter()
                    .flat_map(Vec3::to_array);
                for x in parts.chain(at.rotation.to_xyzw()) {
                    hash.update(&x.to_bits().to_le_bytes());
                }
            }
            for (key, value) in &entity.properties {
                ScriptValue::Text(key.clone()).add_to_hash(hash);
                value.add_to_hash(hash);
            }
        }
        self.walk.hash(hash);
        self.sequences.hash(hash);
        self.rides.hash(hash);
    }

    fn can_break(&self, id: EntityId) -> Result<(), String> {
        let entity = self.known(id)?;
        match self.bodies.broken_share(id) {
            Some(_) => Ok(()),
            None => Err(format!("`{}` is not breakable", entity.name)),
        }
    }

    pub(super) fn known(&self, id: EntityId) -> Result<&Entity, String> {
        let entity = self.entities.get(id);
        entity.ok_or_else(|| self.missing(id))
    }

    pub(super) fn missing(&self, id: EntityId) -> String {
        if self.sleeps(id) {
            format!("entity {id} is in a part of the world that is not loaded")
        } else {
            format!("entity {id} no longer exists")
        }
    }

    fn has_sound(&self, name: &str) -> bool {
        let asset = self.level.document.assets.get(name);
        asset.is_some_and(|asset| asset.kind == AssetKind::Sound)
    }

    /// Removes an entity and what hangs on it, without a word to anybody.
    pub(super) fn take_out(&mut self, entity: EntityId) {
        self.drop_riders(&self.entities.subtree(entity));
        for id in self.entities.subtree(entity) {
            if let Some(entity) = self.entities.get(id) {
                for model in models_of(&entity.components) {
                    self.assets.release(model);
                }
                if let Some(pieces) = self.bodies.pieces_of(id) {
                    self.assets.release(pieces);
                }
            }
        }
        let above = self.entities.get(entity).and_then(|entity| entity.parent);
        if let Some(above) = above {
            // It may have been a wheel.
            self.bodies.vehicles.touched(above);
        }
        for id in self.entities.remove(entity) {
            self.party.forget(id);
            self.remove_joint(id);
            self.waiting.remove(&id);
            self.bodies.vehicles.remove(id);
            self.bodies.falls.remove(&id);
            self.bodies.remove(id);
            self.animations.remove(&id);
            self.sequences.entity_gone(id);
            self.rides.entity_gone(id);
            self.waters.entity_gone(id);
            self.sounds.entity_gone(id);
            self.effects.entity_gone(id);
            self.looks.forget(id);
            let _ = self.bodies.physics.set_grip(id, None);
            self.lives.forget(id);
            self.minds.forget(id);
            self.walk_removed(id);
        }
    }
}

/// The models that an entity uses, to look at and to collide with.
fn models_of(parts: &Components) -> impl Iterator<Item = &str> {
    let look = parts.model.iter().map(|model| model.asset.as_str());
    let solid = parts.collider.iter().filter_map(|c| match &c.shape {
        Shape::Mesh(asset) => Some(asset.as_str()),
        _ => None,
    });
    look.chain(solid)
}

fn body(entity: &Entity) -> Option<Body> {
    entity
        .components
        .collider
        .as_ref()
        .map(|collider| collider.body)
}

pub(super) fn is_character(entity: &Entity) -> bool {
    matches!(body(entity), Some(Body::Character { .. }))
}

fn rig_of<'a>(assets: &'a Assets, entity: &'a Entity) -> Result<(&'a str, &'a Arc<Rig>), String> {
    let model = entity.components.model.as_ref();
    let asset = &model
        .ok_or_else(|| format!("`{}` has no model to animate", entity.name))?
        .asset;
    let model = assets
        .model(asset)
        .ok_or_else(|| format!("there is no model `{asset}`"))?;
    let rig = model.rig.as_ref();
    let rig = rig.ok_or_else(|| format!("nothing in model `{asset}` can move"))?;
    Ok((asset, rig))
}

fn start_clip(
    assets: &Assets,
    entity: &Entity,
    clip: &str,
    looping: bool,
    speed: f32,
) -> Result<Animation, String> {
    let (asset, rig) = rig_of(assets, entity)?;
    Animation::new(rig.clone(), clip, looping, speed).map_err(|e| format!("model `{asset}`: {e}"))
}

fn start_graph(assets: &Assets, entity: &Entity, graph: &str) -> Result<Animation, String> {
    let (asset, _) = rig_of(assets, entity)?;
    let ready = assets.graph(graph, asset);
    let ready = ready.ok_or_else(|| format!("there is no animation graph `{graph}`"))?;
    Animation::with_graph(ready).map_err(|e| format!("animation graph `{graph}`: {e}"))
}

impl GameHost for World {
    fn navigation(&mut self) -> Option<&mut dyn NavHost> {
        Some(self)
    }

    fn minds(&mut self) -> Option<&mut dyn MindHost> {
        Some(self)
    }

    fn meeting(&mut self) -> Option<&mut dyn MeetHost> {
        Some(self)
    }

    fn looks(&mut self) -> Option<&mut dyn LookHost> {
        Some(self)
    }

    fn words(&mut self) -> Option<&mut dyn WordHost> {
        Some(self)
    }

    fn clock(&mut self) -> Option<&mut dyn ClockHost> {
        Some(self)
    }

    fn sight(&mut self) -> Option<&mut dyn SightHost> {
        Some(self)
    }

    fn breaking(&mut self) -> Option<&mut dyn BreakHost> {
        Some(self)
    }

    fn limp(&mut self) -> Option<&mut dyn LimpHost> {
        Some(self)
    }

    fn aiming(&mut self) -> Option<&mut dyn AimHost> {
        Some(self)
    }

    fn decals(&mut self) -> Option<&mut dyn DecalHost> {
        Some(self)
    }

    fn plants(&mut self) -> Option<&mut dyn PlantHost> {
        Some(self)
    }

    fn carrying(&mut self) -> Option<&mut dyn CarryHost> {
        Some(self)
    }

    fn paths(&mut self) -> Option<&mut dyn PathHost> {
        Some(self)
    }

    fn water(&mut self) -> Option<&mut dyn WaterHost> {
        Some(self)
    }

    fn sequences(&mut self) -> Option<&mut dyn SequenceHost> {
        Some(self)
    }

    fn joints(&mut self) -> Option<&mut dyn JointHost> {
        Some(self)
    }

    fn exists(&self, entity: EntityId) -> bool {
        self.entities.get(entity).is_some()
    }

    fn name(&self, entity: EntityId) -> Option<String> {
        Some(self.entities.get(entity)?.name.clone())
    }

    fn set_tag(&mut self, entity: EntityId, tag: &str, on: bool) -> Result<(), String> {
        let known = self.known(entity)?;
        if known.components.tags.contains(tag) == on {
            return Ok(());
        }
        self.set_graph_value(entity, &format!("{TAG}{tag}"), GraphValue::Switch(on), true)
    }

    fn has_tag(&self, entity: EntityId, tag: &str) -> bool {
        let entity = self.entities.get(entity);
        entity.is_some_and(|entity| entity.components.tags.contains(tag))
    }

    fn parent(&self, entity: EntityId) -> Option<EntityId> {
        self.entities.get(entity)?.parent
    }

    fn find_by_name(&self, name: &str) -> Option<EntityId> {
        self.entities.first_named(name)
    }

    fn find_by_tag(&self, tag: &str) -> Vec<EntityId> {
        self.entities.tagged(tag).collect()
    }

    fn subtree(&self, entity: EntityId) -> Vec<EntityId> {
        self.entities.subtree(entity)
    }

    /// In a frame this is the place where the entity is drawn, so that a camera that follows it
    /// moves as smoothly as it does.
    fn transform(&self, entity: EntityId) -> Option<Transform> {
        let entity = self.entities.get(entity)?;
        Some(match self.moment {
            Moment::Step => entity.world(),
            Moment::Frame(part) => entity.drawn(part),
        })
    }

    fn set_transform(&mut self, entity: EntityId, transform: Transform) -> Result<(), String> {
        let old = self.known(entity)?.world();
        if self.sequences.is_led(entity) {
            // It goes where the cutscene says.
            return Ok(());
        }
        if let Moment::Frame(part) = self.moment {
            // For the eye only: colliders stay where the steps put them.
            self.entities.place_drawn(entity, transform, part);
            return Ok(());
        }
        if transform != old
            && let Some(why) = self.stuck(entity)
        {
            return Err(why);
        }
        let mut changed = Vec::new();
        let mut raised = Vec::new();
        self.entities
            .place(entity, transform, |_, _| false, &mut changed);
        self.stream.moved(old.translation, transform.translation);
        self.note(entity);
        for id in changed {
            let Some(part) = self.entities.get(id) else {
                continue;
            };
            let at = part.world();
            self.bodies.place(id, at)?;
            if transform.scale != old.scale
                && let Some(feet) = self.bodies.resize(id, at.scale)?
                && feet != at.translation
            {
                raised.push((id, Transform::new(feet, at.rotation, at.scale)));
            }
        }
        for (id, at) in raised {
            let mut above = Vec::new();
            self.entities.place(id, at, |_, _| false, &mut above);
            self.note(id);
            for child in above.into_iter().filter(|child| *child != id) {
                if let Some(child_at) = self.entities.get(child).map(Entity::world) {
                    self.bodies.place(child, child_at)?;
                }
            }
        }
        Ok(())
    }

    fn velocity(&self, entity: EntityId) -> Option<Vec3> {
        self.bodies.velocity(entity)
    }

    fn set_velocity(&mut self, entity: EntityId, velocity: Vec3) -> Result<(), String> {
        let found = self.known(entity)?;
        if self.bodies.velocity(entity).is_none() {
            return Err(format!(
                "`{}` cannot have a velocity; it needs a dynamic, kinematic or character collider",
                found.name
            ));
        }
        if self.sequences.is_led(entity) {
            return Ok(());
        }
        self.bodies.set_velocity(entity, velocity)
    }

    fn spin(&self, entity: EntityId) -> Option<Vec3> {
        match self.bodies.kind(entity)? {
            Body::Dynamic { .. } => self.bodies.fall(entity).map(|(_, spin)| spin),
            _ => None,
        }
    }

    fn mass(&self, entity: EntityId) -> Option<f32> {
        match self.bodies.kind(entity)? {
            Body::Dynamic { mass } => Some(self.bodies.physics.mass(entity).unwrap_or(mass)),
            Body::Character { mass } => Some(mass),
            _ => None,
        }
    }

    fn set_spin(&mut self, entity: EntityId, spin: Vec3) -> Result<(), String> {
        if !self.can_push(entity)? {
            return Ok(());
        }
        let (velocity, _) = self.bodies.fall(entity).unwrap_or_default();
        self.bodies.set_fall(entity, velocity, spin)
    }

    fn push(&mut self, entity: EntityId, push: &Shove) -> Result<(), String> {
        if !self.can_push(entity)? {
            return Ok(());
        }
        self.bodies.push(entity, push)
    }

    fn property(&self, entity: EntityId, key: &str) -> Option<ScriptValue> {
        self.entities.get(entity)?.properties.get(key).cloned()
    }

    fn set_property(
        &mut self,
        entity: EntityId,
        key: &str,
        value: Option<ScriptValue>,
    ) -> Result<(), String> {
        self.known(entity)?;
        let Some(found) = self.entities.get_mut(entity) else {
            return Ok(());
        };
        let known = found.properties.get_mut(key);
        if known.as_deref() != value.as_ref() {
            self.minds.changed(entity, key);
        }
        match (known, value) {
            (Some(known), Some(value)) => *known = value,
            (None, Some(value)) => {
                found.properties.insert(key.to_owned(), value);
            }
            (_, None) => {
                found.properties.remove(key);
            }
        }
        self.note(entity);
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
        let mut group = copy_of(&self.level.document, root, prefab)?;
        if let Some(first) = group.first_mut() {
            first.transform = transform;
        }
        let next = root + group.len() as EntityId;
        *next_id = next;
        for need in needs_of(&group) {
            // `world.preload` does this ahead of time.
            self.assets.fetch(&need)?;
        }
        let scripts = self.add(group)?;
        let scripts = scripts.into_iter().map(|(id, binding, _)| (id, binding));
        self.say_floating(prefab);
        if everyone {
            self.stream.was_spawned(root, prefab);
        }
        if self.party.tells() && everyone {
            self.party.news.spawned.push((root, prefab.to_owned()));
            self.party.news.changed.extend(root..next);
        }
        if let Some(root) = self.entities.get_mut(root) {
            root.properties.extend(properties);
        }
        Ok(Spawned {
            root,
            scripts: scripts.collect(),
        })
    }

    fn set_lifetime(&mut self, entity: EntityId, seconds: f32) {
        self.lives.give(entity, seconds);
    }

    fn destroy(&mut self, entity: EntityId) {
        let Some(found) = self.entities.get(entity) else {
            self.destroy_asleep(entity);
            return;
        };
        self.stream.destroyed(entity, found.parent.is_none());
        for id in self.entities.subtree(entity) {
            self.release(id);
        }
        if self.party.tells() && !self.is_local(entity) && self.exists(entity) {
            let root = self.entities.outermost(entity);
            self.party.news.gone.push((entity, root));
        }
        // On a guest it may only have gone out of sight.
        if self.party.side.server || self.is_local(entity) {
            for id in self.entities.subtree(entity) {
                self.decals.entity_gone(id);
            }
        }
        self.take_out(entity);
    }

    fn raycast(&self, ray: Ray) -> Option<RayHit> {
        let ignored = ray.ignore.map(|id| self.own_things(id));
        self.bodies.raycast(ray, &ignored.unwrap_or_default())
    }

    fn ground_material(&self, at: Vec3, of: Option<EntityId>) -> Option<GroundLayer> {
        if let Some(entity) = of.filter(|entity| *entity != TERRAIN_ENTITY) {
            return self.feel_of(entity);
        }
        let level = &self.level;
        let terrain = level.document.terrain.as_ref()?;
        let (ground, land) = (level.ground.as_ref(), level.land.as_ref());
        let mut layer = layer_at(terrain, ground, land, at, of.is_some())?.clone();
        let worn = layer.material.as_ref();
        if let Some(material) = worn.and_then(|name| level.materials.get(name)) {
            material.fill(&mut layer);
        }
        Some(layer)
    }

    fn play_sound(&mut self, request: SoundRequest) -> Result<u64, String> {
        if !self.has_sound(&request.sound) && !self.level.banks.has_event(&request.sound) {
            return Err(format!(
                "the level has no sound or event `{}`",
                request.sound
            ));
        }
        if request.params.len().max(request.states.len()) > MAX_PARAMS {
            return Err(format!(
                "a sound can have {MAX_PARAMS} parameters and states"
            ));
        }
        let of = match request.on {
            Some(id) => Some(self.known(id)?.world()),
            None => None,
        };
        let is_loop = request.looping || self.level.banks.event_loops(&request.sound);
        if !(self.party.tells() && request.everyone) {
            return Ok(self.sounds.play(request, of.as_ref()));
        }
        // Whoever steers has heard it from their own computer.
        let except = self.party.guest().filter(|_| self.party.steering);
        let mut request = request;
        request.seed = self.sounds.next_seed(request.seed);
        let handle = self.sounds.play(request.clone(), of.as_ref());
        let mut net_request = request;
        if net_request.at.is_none() {
            net_request.at = of.map(|of| of.translation);
        }
        self.party.news.sounds.push(NewSound {
            handle,
            request: net_request,
            is_loop,
            except,
        });
        Ok(handle)
    }

    fn stop_sound(&mut self, handle: u64, fade: Option<f32>) {
        if self.party.tells() {
            self.party.news.silenced.push((handle, fade));
        }
        self.sounds.stop(handle, fade);
    }

    fn set_sound_param(
        &mut self,
        name: &str,
        value: f32,
        handle: Option<u64>,
        everyone: bool,
    ) -> Result<(), String> {
        if self.party.tells() && everyone {
            let except = self.party.guest().filter(|_| self.party.steering);
            self.party.news.sound_params.push(NewSoundParam {
                name: name.to_owned(),
                value,
                handle,
                except,
            });
        }
        self.sounds.set_param(name.to_owned(), value, handle);
        Ok(())
    }

    fn set_sound_state(
        &mut self,
        name: &str,
        value: &str,
        handle: Option<u64>,
        everyone: bool,
    ) -> Result<(), String> {
        if self.party.tells() && everyone {
            let except = self.party.guest().filter(|_| self.party.steering);
            self.party.news.sound_states.push(NewSoundState {
                name: name.to_owned(),
                value: value.to_owned(),
                handle,
                except,
            });
        }
        self.sounds
            .set_state(name.to_owned(), value.to_owned(), handle);
        Ok(())
    }

    fn play_music(&mut self, request: MusicRequest) -> Result<(), String> {
        if !self.level.banks.has_music_target(&request.name) {
            return Err(format!(
                "the level has no music segment, playlist or state `{}`",
                request.name
            ));
        }
        if self.party.tells() && request.everyone {
            self.party.news.music.push(NewMusic::Play(request.clone()));
        }
        self.sounds.music(request);
        Ok(())
    }

    fn stop_music(&mut self, fade: Option<f32>, everyone: bool) -> Result<(), String> {
        if self.party.tells() && everyone {
            self.party.news.music.push(NewMusic::Stop(fade));
        }
        self.sounds.stop_music(fade);
        Ok(())
    }

    fn play_stinger(&mut self, request: StingerRequest) -> Result<(), String> {
        if !self.has_sound(&request.sound) {
            return Err(format!(
                "the level has no stinger sound `{}`",
                request.sound
            ));
        }
        if self.party.tells() && request.everyone {
            self.party.news.stingers.push(request.clone());
        }
        self.sounds.stinger(request);
        Ok(())
    }

    fn set_bus_volume(&mut self, bus: &str, volume: f32, fade: Option<f32>) -> Result<(), String> {
        const KNOWN: [&str; 5] = ["master", "music", "effects", "voice", "interface"];
        let lower = bus.to_ascii_lowercase();
        if !KNOWN.contains(&lower.as_str()) {
            return Err(format!(
                "unknown audio bus `{bus}` (expected {})",
                KNOWN.join(", ")
            ));
        }
        self.sounds.bus_volume(lower, volume, fade);
        Ok(())
    }

    fn set_quality(&mut self, level: &str) -> Result<(), String> {
        self.quality = Quality::named(level).ok_or_else(|| {
            let known = Quality::LEVELS.map(|(name, _)| name).join(", ");
            format!("unknown quality `{level}` (expected {known})")
        })?;
        Ok(())
    }

    fn set_smoothing(&mut self, way: Option<&str>) -> Result<(), String> {
        self.smoothing = way.map(looks::smoothing).transpose()?;
        Ok(())
    }

    fn set_blur(&mut self, what: &str, on: Option<bool>) -> Result<(), String> {
        match what {
            "motion" => self.blurs.motion = on,
            "focus" => self.blurs.focus = on,
            _ => return Err(format!("unknown blur `{what}` (expected motion or focus)")),
        }
        Ok(())
    }

    fn set_gpu_time(&mut self, ms: Option<f64>) -> Result<(), String> {
        self.gpu_ms = looks::checked(ms)?;
        Ok(())
    }

    fn apply_snapshot(&mut self, name: &str, fade: Option<f32>) -> Result<(), String> {
        if !self.level.banks.snapshots.contains_key(name) {
            return Err(format!("the level has no audio snapshot `{name}`"));
        }
        self.sounds.snapshot(name.to_owned(), fade);
        Ok(())
    }

    fn play_effect(&mut self, request: EffectRequest) -> Result<u64, String> {
        let effect = self.level.effects.get(&request.effect);
        let effect =
            effect.ok_or_else(|| format!("the level has no effect `{}`", request.effect))?;
        if let Some(entity) = request.entity {
            self.known(entity)?;
        }
        let handle = match self.party.side.shows {
            true => {
                let air = effects::air(&self.level.document.world);
                (self.effects).play(effect, &request, &self.entities, &air)
            }
            false => self.effects.unseen(),
        };
        if self.party.tells() && request.everyone {
            let goes_on = effect.goes_on();
            // Whoever steers has seen it on their own computer.
            let except = self.party.guest().filter(|_| self.party.steering);
            self.party.news.effects.push(NewEffect {
                handle,
                request,
                goes_on,
                except,
            });
        }
        Ok(handle)
    }

    fn stop_effect(&mut self, handle: u64) {
        if self.party.tells() {
            self.party.news.ended.push(handle);
        }
        self.effects.stop(handle);
    }

    fn play_animation(
        &mut self,
        entity: EntityId,
        request: AnimationRequest,
    ) -> Result<(), String> {
        let AnimationRequest {
            clip,
            looping,
            speed,
            blend,
            ..
        } = &request;
        match (clip, self.animations.get_mut(&entity)) {
            (Some(clip), Some(animation)) => {
                if animation.goes_on(clip, *looping, *speed) {
                    return Ok(());
                }
                animation.play(clip, *looping, *speed, *blend)?;
            }
            (Some(clip), None) => {
                let known = self.known(entity)?;
                let animation = start_clip(&self.assets, known, clip, *looping, *speed)?;
                self.animations.insert(entity, animation);
            }
            (None, Some(animation)) if animation.has_graph() => {
                if animation.follows_graph() {
                    return Ok(());
                }
                animation.resume(*blend);
            }
            (None, _) => {
                let name = &self.known(entity)?.name;
                return Err(format!("`{name}` has no animation graph to go back to"));
            }
        }
        if self.party.side.server && request.everyone {
            let played = PlayedClip {
                request,
                start: self.party.step,
                steered: self.party.steering,
            };
            self.party.clips.insert(entity, played);
            self.note(entity);
        }
        Ok(())
    }

    fn set_graph_value(
        &mut self,
        entity: EntityId,
        name: &str,
        value: GraphValue,
        everyone: bool,
    ) -> Result<(), String> {
        let known = self.entities.get(entity);
        let known = known.ok_or_else(|| format!("entity {entity} no longer exists"))?;
        let animation = self.animations.get_mut(&entity);
        if let Some(look) = name.strip_prefix(LOOK) {
            self.wear(entity, look, value)?;
        } else if let Some(tag) = name.strip_prefix(TAG) {
            let on = value == GraphValue::Switch(true);
            self.entities.set_tag(entity, tag, on);
        } else if let Some(shape) = name.strip_prefix(SHAPE) {
            let weight = match value {
                GraphValue::Number(weight) => Some(weight as f32),
                _ => None,
            };
            if let Some(animation) = animation {
                animation.set_shape(shape, weight)?;
            } else {
                let (_, rig) = rig_of(&self.assets, known)?;
                let mut still = Animation::still(rig.clone());
                still.set_shape(shape, weight)?;
                self.animations.insert(entity, still);
            }
        } else {
            let animation = animation.filter(|animation| animation.has_graph());
            let animation =
                animation.ok_or_else(|| format!("`{}` has no animation graph", known.name))?;
            animation.set(name, value)?;
        }
        if self.party.side.server && everyone {
            let given = GivenValue {
                value,
                at: self.party.step,
                // Only the server gives tags, also in `control`.
                steered: self.party.steering && !name.starts_with(TAG),
            };
            let values = self.party.graph_values.entry(entity).or_default();
            let same = values.get(name).is_some_and(|old| {
                old.value == value && old.steered == given.steered && value != GraphValue::Trigger
            });
            if !same {
                values.insert(name.to_owned(), given);
                self.note(entity);
            }
        }
        Ok(())
    }

    fn set_shape(
        &mut self,
        entity: EntityId,
        name: &str,
        weight: Option<f32>,
        everyone: bool,
    ) -> Result<(), String> {
        let value = weight.map_or(GraphValue::Switch(false), |weight| {
            GraphValue::Number(weight.into())
        });
        self.set_graph_value(entity, &format!("{SHAPE}{name}"), value, everyone)
    }

    fn shapes(&self, entity: EntityId) -> Result<BTreeMap<String, f32>, String> {
        let known = self.known(entity)?;
        let still;
        let animation = match self.animations.get(&entity) {
            Some(animation) => animation,
            None => match rig_of(&self.assets, known) {
                Ok((_, rig)) => {
                    still = Animation::still(rig.clone());
                    &still
                }
                Err(_) => return Ok(BTreeMap::new()),
            },
        };
        let shapes = animation.shapes().into_iter();
        Ok(shapes.map(|(name, v)| (name.to_owned(), v)).collect())
    }

    fn graph_state(&self, entity: EntityId, machine: &str) -> Result<Option<String>, String> {
        let known = &self.known(entity)?.name;
        let animation = self.animations.get(&entity);
        let animation = animation.filter(|animation| animation.has_graph());
        let animation = animation.ok_or_else(|| format!("`{known}` has no animation graph"))?;
        let state = match self.party.said.get(&entity) {
            Some(said) => said.state(machine),
            None => animation.state(machine),
        };
        Ok(state.map(str::to_owned))
    }

    fn warp(&mut self, entity: EntityId, name: &str, to: Option<WarpTo>) -> Result<(), String> {
        let known = self.known(entity)?.name.clone();
        let mark = to.map(|WarpTo { place, facing }| Mark {
            place,
            facing: facing.map(f32::to_radians),
        });
        let animation = self.animations.get_mut(&entity);
        let done = match animation {
            Some(animation) => animation.warp(name, mark),
            None => Err("it has no animation graph".to_owned()),
        };
        done.map_err(|e| format!("`{known}`: {e}"))
    }

    fn graph_motion(&self, entity: EntityId) -> Option<GraphMotion> {
        let at = self.entities.get(entity)?.world();
        let (way, turn) = match self.party.said.get(&entity) {
            Some(said) => said.motion(at),
            None => self.animations.get(&entity)?.said()?.motion(at),
        };
        let way = Vec3::new(way.x * at.scale.x, way.y * at.scale.y, way.z * at.scale.z);
        Some(GraphMotion {
            velocity: at.rotation.rotate_vec(way) * (1.0 / STEP as f32),
            turn: turn / STEP as f32,
        })
    }

    fn action(&self, action: &str) -> Result<f32, String> {
        let here = self.input_state(action)?.now;
        Ok(self.party.action(action).map_or(here, |(now, _)| now))
    }

    fn previous_action(&self, action: &str) -> Result<f32, String> {
        let here = self.input_state(action)?.before;
        Ok(self.party.action(action).map_or(here, |(_, before)| before))
    }

    fn show_text(&mut self, id: &str, text: ScreenText) {
        self.screen.show_text(id, text);
    }

    fn clear_text(&mut self, id: Option<&str>) {
        self.screen.clear_text(id);
    }

    fn show_menu(&mut self, id: &str, menu: Menu) {
        self.screen.show_menu(id, menu);
    }

    fn close_menu(&mut self, id: &str) {
        self.screen.close_menu(id);
    }

    fn show_screen(
        &mut self,
        name: &str,
        node: game_ui::Node,
        options: ScreenOptions,
    ) -> Result<(), String> {
        self.screen
            .show(name, node, options, &self.level, &self.files)
    }

    fn close_screen(&mut self, name: &str) {
        self.screen.close(name);
    }

    fn screen_file(&self, asset: &str) -> Result<Arc<game_ui::ScreenDef>, String> {
        let screen = self.level.screens.get(asset).cloned();
        screen.ok_or_else(|| format!("the level has no screen `{asset}`"))
    }

    fn hold_mouse(&mut self, held: bool) {
        self.screen.hold_mouse(held);
    }

    fn save_value(&mut self, key: &str, value: Option<ScriptValue>) -> Result<(), String> {
        self.saves.set(key, value)
    }

    fn load_value(&self, key: &str) -> Option<ScriptValue> {
        self.saves.get(key).cloned()
    }

    fn level_request(&mut self, request: LevelRequest) -> Result<(), String> {
        match &request {
            LevelRequest::Win(_) | LevelRequest::Lose(_) => {
                // Whoever touches the exit and an enemy at once gets what came first.
                self.outcome.get_or_insert(request);
            }
            LevelRequest::Load(name) => {
                self.can_play(name)?;
                self.change = Some(request);
            }
            LevelRequest::Restart => self.change = Some(request),
        }
        Ok(())
    }

    fn log(&mut self, level: LogLevel, text: &str) {
        if self.log.len() >= MAX_LOG {
            self.log.drain(..MAX_LOG / 2);
        }
        self.log.push((level, text.to_owned()));
    }

    fn is_asleep(&self, entity: EntityId) -> bool {
        self.sleeps(entity)
    }

    fn keep_event(&mut self, entity: EntityId, event: &Event) -> bool {
        self.keep_for_later(entity, event)
    }

    fn load_around(
        &mut self,
        by: EntityId,
        name: &str,
        around: Option<LoadPoint>,
    ) -> Result<(), String> {
        self.set_point(by, name, around);
        Ok(())
    }

    fn is_loaded(&self, at: Vec3, reach: f32) -> bool {
        self.all_loaded(at, reach)
    }

    fn keep_loaded(&mut self, entity: EntityId, keep: bool) -> Result<(), String> {
        self.pin(entity, keep)
    }

    fn preload(&mut self, prefab: &str) -> Result<bool, String> {
        self.prefab_ready(prefab)
    }

    fn layer(&self, name: &str) -> Result<bool, String> {
        let layer = self.stream.layers.get(name).copied();
        layer.ok_or_else(|| format!("the level has no layer `{name}`"))
    }

    fn set_layer(&mut self, name: &str, on: bool) -> Result<(), String> {
        self.switch_layer(name, on)
    }

    fn side(&self) -> Side {
        self.party.side
    }

    fn local_player(&self) -> Option<PlayerId> {
        self.party.me
    }

    fn players(&self) -> Vec<PlayerId> {
        self.party.players.keys().copied().collect()
    }

    fn player(&self, player: PlayerId) -> Option<PlayerInfo> {
        self.party.players.get(&player).cloned()
    }

    fn owner(&self, entity: EntityId) -> Option<PlayerId> {
        let above = |id: &EntityId| self.entities.get(*id).and_then(|entity| entity.parent);
        std::iter::successors(Some(entity), above)
            .find_map(|id| self.party.owners.get(&id).copied())
    }

    fn set_owner(&mut self, entity: EntityId, player: Option<PlayerId>) -> Result<(), String> {
        self.known(entity)?;
        let owners = &mut self.party.owners;
        let before = match player {
            Some(player) if !self.party.players.contains_key(&player) => {
                return Err(format!("there is no player {player}"));
            }
            Some(player) => owners.insert(entity, player),
            None => owners.remove(&entity),
        };
        if before != player {
            self.stream.look_soon();
            // Children belong to the same player, who gets to see more of them.
            for id in self.entities.subtree(entity) {
                self.note(id);
            }
        }
        Ok(())
    }

    fn set_net_rules(&mut self, entity: EntityId, rules: NetRules) -> Result<(), String> {
        let found = self.known(entity)?;
        if found.parent.is_some() {
            return Err(format!(
                "`{}` hangs on another entity and is sent together with it; set the rules there",
                found.name
            ));
        }
        self.party.rules.insert(entity, rules);
        self.note(entity);
        Ok(())
    }

    fn raycast_seen_by(&self, player: Option<PlayerId>, late: u32, ray: Ray) -> Option<RayHit> {
        let player = player.filter(|_| self.party.side.server);
        let known = player.and_then(|player| Some((player, self.party.sights.get(&player)?)));
        let Some((player, sight)) = known else {
            return self.raycast(ray);
        };
        let ignored = ray.ignore.map(|id| self.own_things(id));
        let mut sight = *sight;
        sight.step -= f64::from(late);
        let mut moved = self.party.past.poses(sight);
        let rivals = self.party.rivals.get(&player);
        if let Some(rivals) = rivals.filter(|rivals| !rivals.is_empty()) {
            // Those are on the screen of the player where they are when the shot falls, and so is
            // whoever sits in them.
            moved.retain_mut(|(id, pose)| {
                let mut above = Some(*id);
                while let Some(up) = above.filter(|up| !rivals.contains(up)) {
                    above = self.entities.get(up).and_then(Entity::base);
                }
                if above.is_none() {
                    return true;
                }
                let then = self.party.past.before(*id, late);
                then.is_some_and(|then| {
                    *pose = then;
                    true
                })
            });
        }
        self.bodies
            .raycast_moved(ray, &ignored.unwrap_or_default(), &moved)
    }

    fn send_call(
        &mut self,
        call: &Call,
        to: CallTarget,
        reliable: bool,
        max_bytes: usize,
    ) -> Result<(), String> {
        if !self.party.linked {
            return Ok(());
        }
        let mut length = game_net::BitWriter::new();
        super::net::wire::write_args(&mut length, &call.args);
        let length = length.len().div_ceil(8);
        if length > max_bytes {
            return Err(format!(
                "call `{}` has {length} bytes, more than its {max_bytes}",
                call.name
            ));
        }
        let call = call.clone();
        self.party.news.calls.push(NewCall { call, to, reliable });
        Ok(())
    }
}

impl BreakHost for World {
    fn strike(
        &mut self,
        entity: EntityId,
        impulse: f32,
        at: Option<Vec3>,
        reach: Option<f32>,
    ) -> Result<(), String> {
        let at = at.unwrap_or(self.known(entity)?.world().translation);
        self.can_break(entity)?;
        self.bodies.strike(entity, Some((at, impulse, reach)))
    }

    fn shatter(&mut self, entity: EntityId) -> Result<(), String> {
        self.can_break(entity)?;
        self.bodies.strike(entity, None)
    }

    fn blast(&mut self, at: Vec3, radius: f32, impulse: f32, speed: f32) -> Result<(), String> {
        self.bodies.blast(at, radius, impulse, speed)
    }

    fn broken(&self, entity: EntityId) -> Option<f32> {
        self.bodies.broken_share(entity)
    }

    fn take_breaks(&mut self) -> Vec<(EntityId, BreakEvent)> {
        std::mem::take(&mut self.breaks)
    }
}

/// The turn that takes the way up to another one.
fn up_to(way: Vec3) -> Quat {
    let axis = Vec3::Y.cross(way);
    match axis.try_normalize_scaled() {
        Some(axis) => Quat::from_axis_angle(axis, way.y.clamp(-1.0, 1.0).acos()),
        None if way.y < 0.0 => Quat::from_axis_angle(Vec3::X, std::f32::consts::PI),
        None => Quat::IDENTITY,
    }
}

pub(super) fn no_action(action: &str) -> String {
    format!(
        "there is no input action `{action}`; add it to `{}`",
        super::input::INPUT_FILE
    )
}

/// Turns the -Z axis, which cameras and lights look along, into a direction.
pub(super) fn forward(rotation: Quat) -> Vec3 {
    rotation.rotate_vec(Vec3::new(0.0, 0.0, -1.0))
}
