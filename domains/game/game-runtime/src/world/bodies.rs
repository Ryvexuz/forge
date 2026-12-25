//! The colliders of a level in the physics world, under the ids of their entities.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use foundation::quat::Quat;
use foundation::transform::Transform;
use foundation::vec::Vec3;
use game_physics::{
    BodySpec, BodyState, BodyType, CharacterMotion, CharacterSpec, Config, ContactEvent, Hit, Mesh,
    QueryFilter, Shape as Solid, World as Physics,
};
use game_script::{Contact, ContactKind, EntityId, Ray, RayHit};
use live_link::level_document::{Body, Collider, Shape};

use super::breaking::{Breaking, Broke, BrokenState, CHARACTERS, CRUMBS, News, Outline};
use super::ground::Ground;
use super::models::{Model, Rows};
use super::solid::{Arrived, Key, could_fall};

pub struct Bodies {
    physics: Physics,
    kinds: BTreeMap<EntityId, Body>,
    /// Velocities that kinematic bodies were given. Physics reports how they really move.
    drives: BTreeMap<EntityId, Vec3>,
    /// Where kinematic bodies were put since the last step.
    puts: BTreeMap<EntityId, Transform>,
    breaking: Breaking,
}

impl std::fmt::Debug for Bodies {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Bodies({})", self.kinds.len())
    }
}

impl Bodies {
    /// `room` is how many there will be, as far as anybody knows.
    pub fn new(gravity: Vec3, room: usize) -> Result<Self, String> {
        let mut config = Config {
            gravity,
            room,
            ..Config::default()
        };
        config.layers.set(CRUMBS, CHARACTERS, false);
        Ok(Self {
            physics: Physics::new(config).map_err(|e| e.to_string())?,
            kinds: BTreeMap::new(),
            drives: BTreeMap::new(),
            puts: BTreeMap::new(),
            breaking: Breaking::default(),
        })
    }

    /// Adds the terrain, which belongs to an entity of its own.
    pub fn add_ground(&mut self, id: EntityId, ground: &Ground) -> Result<(), String> {
        let shape = Solid::Heightfield {
            heights: ground.heights.clone(),
            columns: ground.columns,
            size: Vec3::new(ground.size, 1.0, ground.size),
        };
        let spec = BodySpec::new(shape, BodyType::Static, Vec3::ZERO);
        self.physics.add(id, &spec).map_err(|e| e.to_string())?;
        self.kinds.insert(id, Body::Static);
        Ok(())
    }

    /// The same for ground that comes in tiles.
    pub fn add_wide_ground(&mut self, id: EntityId) -> Result<(), String> {
        self.physics.add_ground(id).map_err(|e| e.to_string())?;
        self.kinds.insert(id, Body::Static);
        Ok(())
    }

    /// Changes the tiles of such ground.
    pub fn change_ground(
        &mut self,
        id: EntityId,
        gone: &[Key],
        new: &Arrived,
    ) -> Result<(), String> {
        let shown = |e: game_physics::Error| e.to_string();
        for key in gone {
            self.physics.take_ground_tile(id, *key).map_err(shown)?;
        }
        for (key, tile, at) in new {
            let put = self.physics.put_ground_tile(id, *key, tile, *at);
            put.map_err(shown)?;
        }
        Ok(())
    }

    /// Place and velocity of everything that would fall without ground, pieces of broken things
    /// among it.
    pub fn standers(&self) -> impl Iterator<Item = (Vec3, Vec3)> {
        let kinds = self.kinds.iter().filter(|(_, kind)| could_fall(**kind));
        let whole = kinds.filter_map(|(id, _)| self.physics.body(*id));
        whole
            .chain(self.breaking.falling(&self.physics))
            .map(|state| (state.transform.translation, state.velocity))
    }

    /// `mesh` finds the shape of a model.
    pub fn add<'a>(
        &mut self,
        id: EntityId,
        collider: &Collider,
        at: Transform,
        mesh: impl Fn(&str) -> Option<&'a Arc<Mesh>>,
    ) -> Result<(), String> {
        let offset = Vec3::from_array(collider.offset);
        if let (Body::Character { mass }, Shape::Capsule { radius, height }) =
            (collider.body, &collider.shape)
        {
            let spec = CharacterSpec {
                radius: *radius,
                height: *height,
                offset,
                mass,
                layer: CHARACTERS,
                ..CharacterSpec::default()
            };
            let added = self.physics.add_character(id, &spec, at.translation);
            let scaled = added.and_then(|()| self.physics.set_scale(id, at.scale));
            // Scaling keeps the feet where they are, but here the entity has its place.
            let placed =
                scaled.and_then(|()| self.physics.teleport(id, at.translation, Quat::IDENTITY));
            if let Err(error) = placed {
                let _ = self.physics.remove(id);
                return Err(error.to_string());
            }
        } else {
            let shape = match &collider.shape {
                Shape::Box(size) => Solid::Box(Vec3::from_array(*size)),
                Shape::Sphere { radius } => Solid::Sphere { radius: *radius },
                Shape::Capsule { radius, height } => Solid::Capsule {
                    radius: *radius,
                    height: *height,
                },
                Shape::Mesh(asset) => {
                    let mesh = mesh(asset);
                    let mesh = mesh.ok_or_else(|| format!("there is no model `{asset}`"))?;
                    Solid::Mesh(mesh.clone())
                }
            };
            let body = match collider.body {
                Body::Static => BodyType::Static,
                Body::Dynamic { mass } => BodyType::Dynamic { mass },
                Body::Kinematic => BodyType::Kinematic,
                Body::Sensor => BodyType::Sensor,
                // Levels are checked for this when they load.
                Body::Character { .. } => return Err("a character needs a capsule".to_owned()),
            };
            let spec = BodySpec {
                transform: at,
                offset,
                friction: collider.friction,
                bounce: collider.bounce,
                ..BodySpec::new(shape, body, at.translation)
            };
            self.physics.add(id, &spec).map_err(|e| e.to_string())?;
        }
        self.kinds.insert(id, collider.body);
        Ok(())
    }

    pub fn remove(&mut self, id: EntityId) {
        if self.kinds.remove(&id).is_some() {
            if !self.breaking.remove(id, &mut self.physics) {
                // It is there: both lists change together.
                let _ = self.physics.remove(id);
            }
            self.drives.remove(&id);
            self.puts.remove(&id);
        }
    }

    /// Lets an entity come apart into the pieces of `model`, which has this name. `led` says that a
    /// server decides when.
    pub fn add_pieces(&mut self, id: EntityId, name: &str, model: Arc<Model>, led: bool) {
        self.breaking.add(id, name, model, led);
    }

    /// Makes an entity something else for physics, at the same place. What is broken stays as it is.
    pub fn change<'a>(
        &mut self,
        id: EntityId,
        collider: &Collider,
        at: Transform,
        mesh: impl Fn(&str) -> Option<&'a Arc<Mesh>>,
    ) -> Result<(), String> {
        if self.breaking.is_broken(id) {
            return Ok(());
        }
        let pieces = self.breaking.take(id);
        self.remove(id);
        self.add(id, collider, at, mesh)?;
        if let Some(pieces) = pieces {
            self.breaking.give(id, pieces);
        }
        Ok(())
    }

    /// How a broken entity is for others, see [`Breaking::outline`].
    pub fn outline(&mut self, id: EntityId) -> Option<Outline> {
        let carried = !matches!(
            self.kinds.get(&id),
            None | Some(Body::Static | Body::Sensor)
        );
        self.breaking.outline(id, carried, &self.physics)
    }

    /// Broken entities with parts that move or vanish.
    pub fn stirring(&self) -> BTreeSet<EntityId> {
        self.breaking.stirring(&self.physics)
    }

    /// Breaks an entity like the server did, see [`Breaking::follow`].
    pub fn follow(&mut self, id: EntityId, news: News<'_>) -> Result<(), String> {
        self.breaking.follow(id, news, &mut self.physics)
    }

    /// Moves parts like the server did, see [`Breaking::guide`].
    pub fn guide(
        &mut self,
        id: EntityId,
        parts: &BTreeMap<usize, (Transform, bool)>,
    ) -> Result<(), String> {
        self.breaking.guide(id, parts, &mut self.physics)
    }

    /// The name of the pieces that an entity can break into.
    pub fn pieces_of(&self, id: EntityId) -> Option<&str> {
        self.breaking.name(id)
    }

    /// Which parts of a broken entity are at rest, see [`Breaking::resting`].
    pub fn resting(&self, id: EntityId) -> Vec<u64> {
        self.breaking.resting(id, &self.physics)
    }

    /// The convex shapes of some parts, see [`Breaking::hulls`].
    pub fn hulls(&self, id: EntityId, parts: &[u64]) -> Vec<Vec<Vec3>> {
        self.breaking.hulls(id, parts, &self.physics)
    }

    /// How a broken entity is, see [`Breaking::state`].
    pub fn broken_state(&self, id: EntityId) -> Option<BrokenState> {
        self.breaking.state(id, &self.physics)
    }

    /// Breaks an entity the way it was, see [`Breaking::restore`].
    pub fn restore_broken(&mut self, id: EntityId, state: &BrokenState) -> Result<(), String> {
        self.breaking.restore(id, state, &mut self.physics)
    }

    /// Whether something has broken off an entity.
    pub fn is_broken(&self, id: EntityId) -> bool {
        self.breaking.is_broken(id)
    }

    /// How much of the joints of an entity has given way, or `None` if it cannot break.
    pub fn broken_share(&self, id: EntityId) -> Option<f32> {
        self.breaking.share(id)
    }

    /// What came apart since the last call.
    pub fn take_broke(&mut self) -> Vec<Broke> {
        self.breaking.take_broke()
    }

    /// Broken entities as models with a joint for each piece, see [`Breaking::shown`].
    pub fn pieces(&self, part: f32) -> BTreeMap<EntityId, (&str, Vec<Rows>)> {
        self.breaking.shown(&self.physics, part)
    }

    /// Strikes a breakable entity with some newton seconds in the next step. `None` breaks it
    /// completely.
    pub fn strike(
        &mut self,
        id: EntityId,
        blow: Option<(Vec3, f32, Option<f32>)>,
    ) -> Result<(), String> {
        self.breaking.strike(id, blow, &mut self.physics)
    }

    /// An explosion: breaks what can break and throws what is loose outwards, at up to `speed`.
    pub fn blast(&mut self, at: Vec3, radius: f32, impulse: f32, speed: f32) -> Result<(), String> {
        let reach = Solid::Sphere { radius };
        let all = QueryFilter::default();
        let near = self.physics.overlap(&reach, at, Quat::IDENTITY, &all);
        let near = near.map_err(|e| e.to_string())?;
        for id in &near {
            let (Some(Body::Dynamic { mass }), false) =
                (self.kinds.get(id), self.breaking.is_broken(*id))
            else {
                continue;
            };
            let Some(state) = self.physics.body(*id) else {
                continue;
            };
            let away = state.transform.translation - at;
            // It may be hit at its edge, with its middle outside.
            let weight = (1.0 - away.length() / radius).max(0.1);
            let way = away.try_normalize_scaled().unwrap_or(Vec3::Y);
            let gained = (impulse / mass).min(speed) * weight;
            let thrown = self
                .physics
                .set_velocity(*id, state.velocity + way * gained);
            thrown.map_err(|e| e.to_string())?;
        }
        (self.breaking).blast((at, radius), (impulse, speed), &near, &mut self.physics)
    }

    /// What an entity is for physics.
    pub fn kind(&self, id: EntityId) -> Option<Body> {
        self.kinds.get(&id).copied()
    }

    /// Puts something there without the way in between, whatever it is.
    pub fn jump(&mut self, id: EntityId, at: Transform) -> Result<(), String> {
        let turn = match self.kinds.get(&id) {
            None => return Ok(()),
            Some(Body::Character { .. }) => Quat::IDENTITY,
            Some(_) => at.rotation,
        };
        self.puts.remove(&id);
        let Some(id) = self.breaking.body(id) else {
            return Ok(());
        };
        let placed = self.physics.teleport(id, at.translation, turn);
        placed.map_err(|e| e.to_string())
    }

    /// Where a body is. A script may have sent its entity on already, to arrive after the next
    /// step.
    pub fn stand(&self, id: EntityId) -> Option<Transform> {
        let body = self.physics.body(self.breaking.body(id)?);
        body.map(|body| body.transform)
    }

    pub fn motion(&self, id: EntityId) -> Option<CharacterMotion> {
        self.physics.motion(id)
    }

    pub fn set_motion(&mut self, id: EntityId, motion: &CharacterMotion) -> Result<(), String> {
        self.physics
            .set_motion(id, motion)
            .map_err(|e| e.to_string())
    }

    /// The velocity that a kinematic body was given.
    pub fn drive(&self, id: EntityId) -> Vec3 {
        self.drives.get(&id).copied().unwrap_or(Vec3::ZERO)
    }

    /// How everything that falls by itself moves, to put it back later.
    pub fn loose(&self) -> Vec<(EntityId, BodyState)> {
        let kinds = self.kinds.iter();
        kinds
            .filter(|(id, kind)| {
                matches!(kind, Body::Dynamic { .. }) && !self.breaking.is_broken(**id)
            })
            .filter_map(|(id, _)| Some((*id, self.physics.body(*id)?)))
            .chain(self.breaking.loose(&self.physics))
            .collect()
    }

    pub fn put_back(&mut self, loose: &[(EntityId, BodyState)]) -> Result<(), String> {
        let physics = &mut self.physics;
        let there: Vec<_> = (loose.iter())
            .filter(|(id, state)| !state.sleeping && physics.contains(*id))
            .collect();
        let mut put = |id: EntityId, state: &BodyState| {
            let at = state.transform;
            physics.teleport(id, at.translation, at.rotation)?;
            physics.set_velocity(id, state.velocity)?;
            physics.set_angular_velocity(id, state.angular_velocity)
        };
        for (id, state) in there {
            put(*id, state).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// Velocity and spin of something that falls by itself, zero once it sleeps.
    pub fn fall(&self, id: EntityId) -> Option<(Vec3, Vec3)> {
        let state = self.physics.body(id)?;
        Some(match state.sleeping {
            true => (Vec3::ZERO, Vec3::ZERO),
            false => (state.velocity, state.angular_velocity),
        })
    }

    pub fn set_fall(&mut self, id: EntityId, velocity: Vec3, spin: Vec3) -> Result<(), String> {
        let physics = &mut self.physics;
        physics
            .set_velocity(id, velocity)
            .and_then(|()| physics.set_angular_velocity(id, spin))
            .map_err(|e| e.to_string())
    }

    /// Whether something falls, rolls or slides.
    pub fn is_awake(&self, id: EntityId) -> bool {
        self.physics.body(id).is_some_and(|body| !body.sleeping)
    }

    /// Everything whose bounds come within `reach` of those of an entity.
    pub fn near(&self, id: EntityId, reach: f32) -> Vec<EntityId> {
        self.physics.near(id, reach)
    }

    /// All pairs of solid things that touch now.
    pub fn touching(&self) -> impl Iterator<Item = (EntityId, EntityId)> + '_ {
        self.physics.touching()
    }

    /// The nearest solid thing when some bodies are not where they are now but at `moved`.
    pub fn raycast_moved(
        &self,
        ray: Ray,
        ignore: &[EntityId],
        moved: &[(EntityId, (Vec3, Quat))],
    ) -> Option<RayHit> {
        // The parts of something broken are only known where they are now.
        let moved = moved.iter().filter(|(id, _)| !self.breaking.is_broken(*id));
        let mut others = ignore.to_vec();
        others.extend(moved.clone().map(|(id, _)| *id));
        let mut nearest = self.raycast(ray, &others);
        for (id, (position, turn)) in moved {
            let turn = match self.kinds.get(id) {
                None | Some(Body::Sensor) => continue,
                Some(Body::Character { .. }) => Quat::IDENTITY,
                Some(_) => *turn,
            };
            if ignore.contains(id) {
                continue;
            }
            let reach = nearest.map_or(ray.max_distance, |hit| hit.distance);
            let pose = (*position, turn);
            let hit = self
                .physics
                .raycast_moved(*id, pose, ray.origin, ray.direction, reach);
            nearest = hit.map(found).or(nearest);
        }
        nearest
    }

    /// Follows an entity that the game or its parent moved. Kinematic bodies travel there in the
    /// next step and push what is in the way, the others jump.
    pub fn place(&mut self, id: EntityId, at: Transform) -> Result<(), String> {
        match self.kinds.get(&id) {
            None => return Ok(()),
            Some(Body::Kinematic) => {
                self.puts.insert(id, at);
                return Ok(());
            }
            // Turning a character changes nothing for physics.
            Some(Body::Character { .. }) => {
                let state = self.physics.character(id);
                if state.is_some_and(|state| state.position == at.translation) {
                    return Ok(());
                }
            }
            Some(_) => {}
        }
        let Some(id) = self.breaking.body(id) else {
            return Ok(());
        };
        let placed = self.physics.set_transform(id, at.translation, at.rotation);
        placed.map_err(|e| e.to_string())
    }

    /// Gives a body another size. A character keeps its feet where they are, so it may end up at
    /// another place, which is returned.
    pub fn resize(&mut self, id: EntityId, scale: Vec3) -> Result<Option<Vec3>, String> {
        let Some(kind) = self.kinds.get(&id) else {
            return Ok(None);
        };
        if self.breaking.name(id).is_some() {
            return Err("what is breakable keeps the size that it was cut in".to_owned());
        }
        let resized = self.physics.set_scale(id, scale);
        resized.map_err(|e| e.to_string())?;
        let state = matches!(kind, Body::Character { .. }).then(|| self.physics.character(id));
        Ok(state.flatten().map(|state| state.position))
    }

    /// `None` for things that physics does not move.
    pub fn velocity(&self, id: EntityId) -> Option<Vec3> {
        self.physics.velocity(self.breaking.body(id)?)
    }

    pub fn set_velocity(&mut self, id: EntityId, velocity: Vec3) -> Result<(), String> {
        if let Some(body) = self.breaking.body(id) {
            let set = self.physics.set_velocity(body, velocity);
            set.map_err(|e| e.to_string())?;
        }
        if let Some(Body::Kinematic) = self.kinds.get(&id) {
            self.drives.insert(id, velocity);
        }
        Ok(())
    }

    /// Walks a character along the ground. Falling and jumping go on as before.
    pub fn walk(&mut self, id: EntityId, velocity: Vec3) -> Result<(), String> {
        self.physics.walk(id, velocity).map_err(|e| e.to_string())
    }

    /// The nearest solid thing.
    pub fn raycast(&self, ray: Ray, ignore: &[EntityId]) -> Option<RayHit> {
        let physics = &self.physics;
        let filter = QueryFilter {
            ignore: &self.breaking.with_parts(ignore, physics),
            ..QueryFilter::default()
        };
        let hit = physics.raycast(ray.origin, ray.direction, ray.max_distance, &filter);
        hit.map(found).map(|hit| RayHit {
            entity: self.breaking.owner(hit.entity),
            ..hit
        })
    }

    /// Advances physics by one step and lists what began or stopped touching.
    pub fn step(&mut self, seconds: f32) -> Result<Vec<Contact>, String> {
        for (id, at) in std::mem::take(&mut self.puts) {
            // Being put somewhere does not stop what moves by itself.
            let own = self.drives.get(&id).copied().unwrap_or(Vec3::ZERO);
            let to = at.translation + own * seconds;
            let Some(id) = self.breaking.body(id) else {
                continue;
            };
            let placed = self.physics.set_transform(id, to, at.rotation);
            placed.map_err(|e| e.to_string())?;
        }
        self.breaking.begin_step(&self.physics);
        self.physics.step(seconds).map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for (event, a, b) in self.breaking.touches(&self.physics) {
            let kind = match event {
                ContactEvent::Begin { sensor: true, .. } => ContactKind::TriggerEnter,
                ContactEvent::End { sensor: true, .. } => ContactKind::TriggerExit,
                ContactEvent::Begin {
                    point,
                    normal,
                    impulse,
                    ..
                } => ContactKind::Collision {
                    point,
                    normal: normal * -1.0,
                    impulse,
                },
                ContactEvent::End { .. } => continue,
            };
            out.push(Contact { a, b, kind });
        }
        self.breaking.step(&mut self.physics, seconds)?;
        Ok(out)
    }

    /// Where physics took the things it moves, in ascending id order.
    pub fn moved(&self) -> impl Iterator<Item = (EntityId, Transform)> {
        self.kinds.iter().filter_map(|(id, kind)| {
            if matches!(kind, Body::Static | Body::Sensor) {
                return None;
            }
            let state = self.physics.body(self.breaking.body(*id)?)?;
            (!state.sleeping).then_some((*id, state.transform))
        })
    }

    pub fn checksum(&self) -> u64 {
        self.physics.state_hash()
    }
}

fn found(hit: Hit) -> RayHit {
    RayHit {
        entity: hit.id,
        point: hit.point,
        normal: hit.normal,
        distance: hit.distance,
    }
}
