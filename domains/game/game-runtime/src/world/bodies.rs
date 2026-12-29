//! The colliders of a level in the physics world, under the ids of their entities.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use foundation::quat::Quat;
use foundation::transform::Transform;
use foundation::vec::Vec3;
use game_physics::{
    BodySpec, BodyState, BodyType, CharacterMotion, CharacterSpec, Config, ContactEvent,
    GroundTile, Hit, Mesh, Post, QueryFilter, Shape as Solid, World as Physics,
};
use game_script::{Contact, ContactKind, EntityId, Ray, RayHit, Shove};
use live_link::level_document::{Body, Collider, Falling, GroundLayer, Shape, Terrain};
use threads::Pool;

use super::breaking::{Breaking, Broke, BrokenState, CHARACTERS, CRUMBS, News, Outline, Whole};
use super::carry::pace;
use super::entities::Entity;
use super::ground::Ground;
use super::joints::Joints;
use super::limp::{LimpState, Limps, Unsteady};
use super::models::{Model, Rows};
use super::solid::{Arrived, Key, could_fall};
use super::touch::cover_whole;
use super::vehicles::Vehicles;

pub struct Bodies {
    pub(super) physics: Physics,
    kinds: BTreeMap<EntityId, Body>,
    /// Those of `kinds` that are neither static nor a sensor. In most levels they are few.
    movable: BTreeMap<EntityId, Body>,
    /// What falls in its own way.
    pub(super) falls: BTreeMap<EntityId, Falling>,
    /// Velocities that kinematic bodies were given. Physics reports how they really move.
    drives: BTreeMap<EntityId, Vec3>,
    /// Where kinematic bodies were put since the last step.
    puts: BTreeMap<EntityId, Transform>,
    breaking: Breaking,
    /// What something carries, and has no body until it is let go.
    lifted: BTreeMap<EntityId, Lifted>,
    pub(super) limps: Limps,
    /// Who is busy keeping their balance.
    pub(super) unsteady: Unsteady,
    pub(super) joints: Joints,
    pub(super) vehicles: Vehicles,
}

/// Nothing is this much faster than a step before, in metres per second: it was put elsewhere.
const SUDDEN: f32 = 50.0;

/// Something that is carried around.
#[derive(Default)]
struct Lifted {
    /// What it can break into, once it is let go.
    pieces: Option<Whole>,
    /// How fast it is carried, in metres and radians per second.
    velocity: Vec3,
    spin: Vec3,
    /// How fast the last step alone looks, which is no speed when the carrier was put elsewhere.
    last: Vec3,
}

impl std::fmt::Debug for Bodies {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Bodies({})", self.kinds.len())
    }
}

impl Bodies {
    /// `room` is how many there will be, as far as anybody knows. The game is the same on any
    /// `pool`.
    pub fn new(gravity: Vec3, room: usize, pool: Pool) -> Result<Self, String> {
        let mut config = Config {
            gravity,
            room,
            pool,
            ..Config::default()
        };
        config.layers.set(CRUMBS, CHARACTERS, false);
        Ok(Self {
            physics: Physics::new(config).map_err(|e| e.to_string())?,
            kinds: BTreeMap::new(),
            movable: BTreeMap::new(),
            falls: BTreeMap::new(),
            drives: BTreeMap::new(),
            puts: BTreeMap::new(),
            breaking: Breaking::default(),
            lifted: BTreeMap::new(),
            limps: Limps::default(),
            unsteady: Unsteady::new(),
            joints: Joints::default(),
            vehicles: Vehicles::default(),
        })
    }

    /// Adds the terrain, which belongs to an entity of its own.
    ///
    /// `terrain` with its `layers` says what it is like to touch, which is as usual without it.
    pub fn add_ground(
        &mut self,
        id: EntityId,
        ground: &Ground,
        terrain: Option<&Terrain>,
        layers: &[GroundLayer],
    ) -> Result<(), String> {
        let shown = |e: game_physics::Error| e.to_string();
        let size = [ground.size; 2];
        let tile = GroundTile::new(&ground.heights, ground.columns, size, |_, _| false);
        let mut tile = tile.map_err(shown)?;
        if let Some(terrain) = terrain {
            tile = cover_whole(tile, terrain, layers)?;
        }
        self.add_wide_ground(id)?;
        let put = self.physics.put_ground_tile(id, [0; 2], &tile, Vec3::ZERO);
        put.map_err(shown)
    }

    fn set_kind(&mut self, id: EntityId, kind: Body) {
        self.kinds.insert(id, kind);
        match kind {
            Body::Static | Body::Sensor => self.movable.remove(&id),
            _ => self.movable.insert(id, kind),
        };
    }

    /// The same for ground that comes in tiles.
    pub fn add_wide_ground(&mut self, id: EntityId) -> Result<(), String> {
        self.physics.add_ground(id).map_err(|e| e.to_string())?;
        self.set_kind(id, Body::Static);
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

    /// Puts other posts on the ground, with places counted from `at`.
    pub fn put_posts(
        &mut self,
        id: EntityId,
        key: Key,
        posts: &[Post],
        at: Vec3,
    ) -> Result<(), String> {
        let put = self.physics.put_posts(id, key, posts, at);
        put.map_err(|e| e.to_string())
    }

    /// Place and velocity of everything that would fall without ground, also pieces of broken things
    /// and limp figures.
    pub fn standers(&self) -> impl Iterator<Item = (Vec3, Vec3)> {
        let kinds = self.movable.iter().filter(|(_, kind)| could_fall(**kind));
        let whole = kinds.filter_map(|(id, _)| self.physics.body(*id));
        whole
            .chain(self.breaking.falling(&self.physics))
            .chain(self.limps.falling(&self.physics))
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
            let falling = self.falls.get(&id).copied().unwrap_or_default();
            let spec = BodySpec {
                transform: at,
                offset,
                friction: collider.friction,
                bounce: collider.bounce,
                gravity_scale: falling.gravity,
                linear_damping: falling.drag,
                angular_damping: falling.spin_drag,
                locked_translation: falling.hold,
                locked_rotation: falling.hold_turn,
                centre: falling.center.map(Vec3::from_array),
                ..BodySpec::new(shape, body, at.translation)
            };
            self.physics.add(id, &spec).map_err(|e| e.to_string())?;
        }
        self.set_kind(id, collider.body);
        self.touched(id);
        Ok(())
    }

    /// Takes the body of an entity away while something carries it.
    pub fn lift(&mut self, id: EntityId) {
        let pieces = self.breaking.take(id);
        self.remove(id);
        let lifted = Lifted {
            pieces,
            ..Lifted::default()
        };
        self.lifted.insert(id, lifted);
    }

    /// Whether something carries an entity that would fall or walk otherwise.
    pub fn is_lifted(&self, id: EntityId) -> bool {
        self.lifted.contains_key(&id)
    }

    /// Whether physics decides where an entity goes, whatever it hangs on.
    pub fn goes_alone(&self, id: EntityId, entity: &Entity) -> bool {
        let collider = entity.components.collider.as_ref();
        let falls = collider.is_some_and(|c| matches!(c.body, Body::Dynamic { .. }));
        falls && !self.is_lifted(id) || self.limps.is_limp(id)
    }

    /// Notes how fast things are carried. `way` knows where each was before a step and after it.
    pub fn carry(&mut self, way: impl Fn(EntityId) -> Option<(Transform, Transform)>) {
        for (id, lifted) in &mut self.lifted {
            if let Some((before, now)) = way(*id) {
                let (velocity, spin) = pace(before, now);
                let sudden = (velocity - lifted.last).length() > SUDDEN;
                lifted.last = velocity;
                if !sudden {
                    (lifted.velocity, lifted.spin) = (velocity, spin);
                }
            }
        }
    }

    /// Lets go of something that was carried. It goes on as fast.
    pub fn drop<'a>(
        &mut self,
        id: EntityId,
        collider: &Collider,
        at: Transform,
        mesh: impl Fn(&str) -> Option<&'a Arc<Mesh>>,
    ) -> Result<(), String> {
        let lifted = self.lifted.remove(&id).unwrap_or_default();
        self.add(id, collider, at, mesh)?;
        if let Some(pieces) = lifted.pieces {
            self.breaking.give(id, pieces);
        }
        if could_fall(collider.body) {
            self.set_velocity(id, lifted.velocity)?;
        }
        if matches!(collider.body, Body::Dynamic { .. }) {
            let set = self.physics.set_angular_velocity(id, lifted.spin);
            set.map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    pub fn remove(&mut self, id: EntityId) {
        self.lifted.remove(&id);
        if !self.kinds.contains_key(&id) {
            // A figure without a body of its own may lie about, too.
            self.limps.remove(id, &mut self.physics);
        }
        self.movable.remove(&id);
        if self.kinds.remove(&id).is_some() {
            let gone = self.breaking.remove(id, &mut self.physics);
            if self.limps.remove(id, &mut self.physics).is_none() && !gone {
                // It is there: both lists change together.
                let _ = self.physics.remove(id);
            }
            self.drives.remove(&id);
            self.puts.remove(&id);
            self.touched(id);
        }
    }

    fn touched(&mut self, id: EntityId) {
        self.joints.touched(id);
        self.vehicles.touched(id);
    }

    pub fn is_broken(&self, id: EntityId) -> bool {
        self.breaking.is_broken(id)
    }

    /// Whether there is a body that is the entity as a whole.
    pub fn is_whole(&self, id: EntityId) -> bool {
        !self.breaking.is_broken(id) && !self.limps.is_limp(id)
    }

    /// Whether an entity or a part of it can be on its way anywhere.
    pub fn may_move(&self, id: EntityId) -> bool {
        self.movable.contains_key(&id) || !self.is_whole(id)
    }

    /// Whether a joint holds an entity.
    pub fn is_held(&self, id: EntityId) -> bool {
        self.joints.hold(id)
    }

    /// The body that counts as an entity.
    pub(super) fn body(&self, id: EntityId) -> Option<u64> {
        self.limps.body(id).or_else(|| self.breaking.body(id))
    }

    /// The bodies of some entities, and of all their parts and limbs.
    pub(super) fn bodies_of(&self, ids: &[EntityId]) -> Vec<u64> {
        let mut out = self.breaking.with_parts(ids, &self.physics);
        self.limps.with_limbs(ids, &mut out);
        out
    }

    /// The entity that a body belongs to.
    pub(super) fn owner(&self, body: u64) -> EntityId {
        let limp = self.limps.owner(body);
        limp.unwrap_or_else(|| self.breaking.owner(body))
    }

    /// Takes the body of an entity away, which has limbs instead from now on.
    pub fn fell(&mut self, id: EntityId) {
        if self.kinds.contains_key(&id) {
            // It is there: both lists change together.
            let _ = self.physics.remove(id);
            self.drives.remove(&id);
            self.puts.remove(&id);
            self.touched(id);
        }
    }

    /// How a limp entity lies, to put it back later.
    pub fn limp_state(&self, id: EntityId) -> Option<LimpState> {
        self.limps.state(id, &self.physics)
    }

    /// Lets an entity come apart into the pieces of `model`, which has this name. `led` says that a
    /// server decides when.
    pub fn add_pieces(&mut self, id: EntityId, name: &str, model: Arc<Model>, led: bool) {
        self.breaking.add(id, name, model, led);
        if let Some(lifted) = self.lifted.get_mut(&id) {
            lifted.pieces = self.breaking.take(id);
        }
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
        if self.limps.is_limp(id) {
            // It gets the other body when it stands up.
            self.set_kind(id, collider.body);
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

    /// Broken entities with parts that move or vanish, and limp ones that do not lie still.
    pub fn stirring(&self) -> BTreeSet<EntityId> {
        let mut out = self.breaking.stirring(&self.physics);
        out.extend(self.limps.awake(&self.physics));
        out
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

    /// Moves limbs like the server did, see [`Limps::guide`].
    pub fn guide_limbs(&mut self, id: EntityId, limbs: &[Transform]) -> Result<(), String> {
        self.limps.guide(id, limbs, &mut self.physics)
    }

    /// The name of the pieces that an entity can break into.
    pub fn pieces_of(&self, id: EntityId) -> Option<&str> {
        let lifted = || Some(self.lifted.get(&id)?.pieces.as_ref()?.name());
        self.breaking.name(id).or_else(lifted)
    }

    /// Which parts of a broken entity are at rest, see [`Breaking::resting`].
    pub fn resting(&self, id: EntityId) -> Vec<(u64, usize)> {
        self.breaking.resting(id, &self.physics)
    }

    /// The convex shapes of some parts, see [`Breaking::hulls`].
    pub fn hulls(&self, id: EntityId, parts: &[(u64, usize)]) -> Vec<Vec<Vec3>> {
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
            (self.limps).throw(*id, (at, radius), (impulse, speed), &mut self.physics)?;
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

    /// Everybody who walks here, in ascending order.
    pub(super) fn characters(&self) -> impl Iterator<Item = EntityId> {
        let all = self.movable.iter();
        all.filter(|(id, kind)| matches!(kind, Body::Character { .. }) && !self.limps.is_limp(**id))
            .map(|(id, _)| *id)
    }

    /// Puts something there without the way in between, whatever it is.
    pub fn jump(&mut self, id: EntityId, at: Transform) -> Result<(), String> {
        let turn = match self.kinds.get(&id) {
            None => return Ok(()),
            Some(Body::Character { .. }) => Quat::IDENTITY,
            Some(_) => at.rotation,
        };
        self.puts.remove(&id);
        if self.limps.is_limp(id) {
            return self.shift(id, at.translation);
        }
        let Some(id) = self.breaking.body(id) else {
            return Ok(());
        };
        let placed = self.physics.teleport(id, at.translation, turn);
        placed.map_err(|e| e.to_string())
    }

    /// Brings something limp to another place, as it lies.
    fn shift(&mut self, id: EntityId, to: Vec3) -> Result<(), String> {
        let Some(from) = self.limps.stand(id, &self.physics) else {
            return Ok(());
        };
        self.limps.shift(id, to - from, &mut self.physics)
    }

    /// Where a body is. A script may have sent its entity on already, to arrive after the next
    /// step.
    pub fn stand(&self, id: EntityId) -> Option<Transform> {
        let body = self.physics.body(self.body(id)?);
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
        let kinds = self.movable.iter();
        kinds
            .filter(|(id, kind)| matches!(kind, Body::Dynamic { .. }) && self.is_whole(**id))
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

    /// Pushes and turns something that falls by itself, at once or all through the next step.
    pub fn push(&mut self, id: EntityId, push: &Shove) -> Result<(), String> {
        let physics = &mut self.physics;
        let pushed = match (push.push == Vec3::ZERO, push.lasts, push.at) {
            (true, ..) => Ok(()),
            (_, true, at) => physics.add_force(id, push.push, at),
            (_, false, Some(at)) => physics.apply_impulse_at(id, push.push, at),
            (_, false, None) => physics.apply_impulse(id, push.push),
        };
        let turned = pushed.and_then(|()| match (push.turn == Vec3::ZERO, push.lasts) {
            (true, _) => Ok(()),
            (_, true) => physics.add_torque(id, push.turn),
            (_, false) => physics.apply_turn(id, push.turn),
        });
        turned.map_err(|e| e.to_string())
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
        // Parts and limbs are only known where they are now.
        let moved = moved.iter().filter(|(id, _)| self.is_whole(*id));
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
        if self.limps.is_limp(id) {
            return self.shift(id, at.translation);
        }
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
        if self.limps.is_limp(id) {
            return Err("what is limp keeps its size until it gets up".to_owned());
        }
        let resized = self.physics.set_scale(id, scale);
        resized.map_err(|e| e.to_string())?;
        let state = matches!(kind, Body::Character { .. }).then(|| self.physics.character(id));
        Ok(state.flatten().map(|state| state.position))
    }

    /// `None` for things that physics does not move.
    pub fn velocity(&self, id: EntityId) -> Option<Vec3> {
        if let Some(lifted) = self.lifted.get(&id) {
            return Some(lifted.velocity);
        }
        self.physics.velocity(self.body(id)?)
    }

    pub fn set_velocity(&mut self, id: EntityId, velocity: Vec3) -> Result<(), String> {
        if self.limps.is_limp(id) || self.is_lifted(id) || self.is_unsteady(id) {
            // Whoever steers it has no strength to, or other things to do, or is carried.
            return Ok(());
        }
        if let Some(body) = self.breaking.body(id) {
            let set = self.physics.set_velocity(body, velocity);
            set.map_err(|e| e.to_string())?;
        }
        if let Some(Body::Kinematic) = self.kinds.get(&id) {
            self.drives.insert(id, velocity);
        }
        Ok(())
    }

    pub fn is_unsteady(&self, id: EntityId) -> bool {
        self.unsteady.get(&id).is_some_and(|one| one.is_busy())
    }

    /// Walks a character along the ground. Falling and jumping go on as before.
    pub fn walk(&mut self, id: EntityId, velocity: Vec3) -> Result<(), String> {
        if self.limps.is_limp(id) || self.is_lifted(id) || self.is_unsteady(id) {
            return Ok(());
        }
        self.physics.walk(id, velocity).map_err(|e| e.to_string())
    }

    /// The nearest solid thing.
    pub fn raycast(&self, ray: Ray, ignore: &[EntityId]) -> Option<RayHit> {
        let physics = &self.physics;
        let filter = QueryFilter {
            ignore: &self.bodies_of(ignore),
            ..QueryFilter::default()
        };
        let hit = physics.raycast(ray.origin, ray.direction, ray.max_distance, &filter);
        hit.map(found).map(|hit| RayHit {
            entity: self.owner(hit.entity),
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
        let mut out: Vec<Contact> = Vec::new();
        for (event, a, b) in self.breaking.touches(&self.physics) {
            let Some((a, b)) = self.limps.touched(a, b, &event) else {
                continue;
            };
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
            // Several limbs may hit something at once.
            if let ContactKind::Collision { impulse, .. } = kind
                && (self.limps.is_limp(a) || self.limps.is_limp(b))
                && let Some(known) = out.iter_mut().find(|c| {
                    c.a == a && c.b == b && matches!(c.kind, ContactKind::Collision { .. })
                })
            {
                let harder = matches!(known.kind, ContactKind::Collision { impulse: known, .. } if known >= impulse);
                if !harder {
                    known.kind = kind;
                }
                continue;
            }
            out.push(Contact { a, b, kind });
        }
        self.limps.after_step(&mut self.physics);
        self.breaking.step(&mut self.physics, seconds)?;
        let broke = self.breaking.broke().iter().map(|broke| broke.entity);
        let broke = broke.chain(self.breaking.came_apart());
        self.joints.after_step(&self.physics, broke);
        Ok(out)
    }

    /// Where physics took the things it moves, in ascending id order, of those that are `wanted`.
    /// [`Limps`] knows about limp ones.
    pub fn moved(
        &self,
        wanted: impl Fn(EntityId) -> bool,
    ) -> impl Iterator<Item = (EntityId, Transform)> {
        self.movable.keys().filter_map(move |id| {
            if !wanted(*id) || self.limps.is_limp(*id) {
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
