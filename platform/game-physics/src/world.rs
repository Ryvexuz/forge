//! Bodies, stepping and contact events.
//!
//! Everything that affects the simulation is walked in id order, never in hash
//! order, so that results repeat.

use crate::character::Character;
use crate::joint::Joint;
use crate::shape::{self, finite, pose, quat, vec3, vector};
use crate::types::*;
use crate::vehicle::Vehicle;
use foundation::quat::Quat;
use foundation::transform::Transform;
use foundation::vec::Vec3;
use rapier3d::prelude::*;
use std::collections::{BTreeMap, HashMap};
use std::sync::mpsc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Static,
    Dynamic,
    Kinematic,
    Sensor,
    Character,
}

pub(crate) struct Entity {
    pub(crate) body: RigidBodyHandle,
    pub(crate) collider: ColliderHandle,
    pub(crate) kind: Kind,
    scale: Vec3,
    /// Where a kinematic body was told to be by the end of the next step.
    target: Option<Pose>,
    /// The velocity a kinematic body was given, which carries it every step.
    drive: Option<Vec3>,
}

/// A simulated world.
pub struct World {
    pub(crate) config: Config,
    pub(crate) rapier: PhysicsWorld,
    pub(crate) entities: BTreeMap<Id, Entity>,
    /// Which entity a collider belongs to. Only ever looked up.
    pub(crate) owners: HashMap<ColliderHandle, Id>,
    pub(crate) characters: BTreeMap<Id, Character>,
    pub(crate) vehicles: BTreeMap<Id, Vehicle>,
    pub(crate) joints: BTreeMap<u64, Joint>,
    pub(crate) next_joint: u64,
    /// Pairs now in contact, keyed as their events report them, with whether
    /// the first is a sensor.
    touching: BTreeMap<(Id, Id), bool>,
    /// End events caused by removals, delivered by the next step.
    removed: Vec<ContactEvent>,
    events: Vec<ContactEvent>,
}

impl World {
    pub fn new(config: Config) -> Result<Self, Error> {
        if !finite(config.gravity) {
            return Err(Error::Invalid("gravity"));
        }
        if config.solver_iterations == 0 {
            return Err(Error::Invalid("solver iterations"));
        }
        let mut rapier = PhysicsWorld::new();
        rapier.gravity = vector(config.gravity);
        rapier.integration_parameters.num_solver_iterations = config.solver_iterations;
        // Without its own pool Rapier would use every core through Rayon's
        // global one.
        #[cfg(feature = "parallel")]
        rapier
            .configure_thread_pool(config.threads.max(1))
            .map_err(|_| Error::Invalid("thread count"))?;
        Ok(Self {
            config,
            rapier,
            entities: BTreeMap::new(),
            owners: HashMap::new(),
            characters: BTreeMap::new(),
            vehicles: BTreeMap::new(),
            joints: BTreeMap::new(),
            next_joint: 0,
            touching: BTreeMap::new(),
            removed: Vec::new(),
            events: Vec::new(),
        })
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    pub fn contains(&self, id: Id) -> bool {
        self.entities.contains_key(&id)
    }

    /// Every id in the world, ascending.
    pub fn ids(&self) -> impl Iterator<Item = Id> + '_ {
        self.entities.keys().copied()
    }

    /// Adds a body under the caller's id.
    pub fn add(&mut self, id: Id, spec: &BodySpec) -> Result<(), Error> {
        if self.entities.contains_key(&id) {
            return Err(Error::Exists(id));
        }
        shape::validate(spec)?;
        let dynamic = matches!(spec.body, BodyType::Dynamic { .. });
        let geometry = shape::build(&spec.shape, spec.transform.scale, !dynamic)?;
        let position = pose(spec.transform.translation, spec.transform.rotation);
        let (kind, mut body) = match spec.body {
            BodyType::Static => (Kind::Static, RigidBodyBuilder::fixed()),
            BodyType::Sensor => (Kind::Sensor, RigidBodyBuilder::fixed()),
            BodyType::Kinematic => (
                Kind::Kinematic,
                RigidBodyBuilder::kinematic_position_based(),
            ),
            BodyType::Dynamic { .. } => (
                Kind::Dynamic,
                RigidBodyBuilder::dynamic()
                    .linvel(vector(spec.velocity))
                    .angvel(vector(spec.angular_velocity)),
            ),
        };
        body = body
            .pose(position)
            .can_sleep(spec.can_sleep)
            .ccd_enabled(spec.continuous)
            .gravity_scale(spec.gravity_scale)
            .linear_damping(spec.linear_damping)
            .angular_damping(spec.angular_damping);
        let mut collider = ColliderBuilder::new(geometry)
            .translation(vector(shape::offset(spec)))
            .friction(spec.friction)
            .restitution(spec.bounce);
        if let BodyType::Dynamic { mass } = spec.body {
            collider = collider.mass(mass);
        }
        self.insert(id, kind, spec.layer, spec.transform.scale, body, collider);
        if kind == Kind::Kinematic && spec.velocity != Vec3::ZERO {
            self.entities.get_mut(&id).ok_or(Error::Unknown(id))?.drive = Some(spec.velocity);
        }
        Ok(())
    }

    pub(crate) fn insert(
        &mut self,
        id: Id,
        kind: Kind,
        layer: Layer,
        scale: Vec3,
        body: RigidBodyBuilder,
        collider: ColliderBuilder,
    ) {
        let mut types = ActiveCollisionTypes::default();
        if kind == Kind::Sensor {
            // So that characters and platforms are noticed too.
            types |=
                ActiveCollisionTypes::KINEMATIC_FIXED | ActiveCollisionTypes::KINEMATIC_KINEMATIC;
        }
        let collider = collider
            .sensor(kind == Kind::Sensor)
            .active_events(ActiveEvents::COLLISION_EVENTS)
            .active_collision_types(types)
            .collision_groups(self.groups(layer));
        let (body, collider) = self.rapier.insert(body, collider);
        self.entities.insert(
            id,
            Entity {
                body,
                collider,
                kind,
                scale,
                target: None,
                drive: None,
            },
        );
        self.owners.insert(collider, id);
        self.refresh(collider);
    }

    pub(crate) fn groups(&self, layer: Layer) -> InteractionGroups {
        InteractionGroups::new(
            Group::from_bits_truncate(layer.bit()),
            Group::from_bits_truncate(self.config.layers.row(layer)),
            InteractionTestMode::And,
        )
    }

    /// Lets queries see a collider that was added or moved since the last step.
    fn refresh(&mut self, collider: ColliderHandle) {
        self.rapier
            .bodies
            .propagate_modified_body_positions_to_colliders(&mut self.rapier.colliders);
        if let Some(c) = self.rapier.colliders.get(collider) {
            let aabb = c.compute_aabb();
            self.rapier
                .broad_phase
                .set_aabb(&self.rapier.integration_parameters, collider, aabb);
        }
    }

    /// Wakes whatever rests against a collider that is about to move or vanish.
    fn wake_neighbours(&mut self, collider: ColliderHandle) {
        let bodies: Vec<RigidBodyHandle> = self
            .rapier
            .narrow_phase
            .contact_pairs_with(collider)
            .filter_map(|pair| {
                let other = if pair.collider1 == collider {
                    pair.collider2
                } else {
                    pair.collider1
                };
                self.rapier.colliders.get(other)?.parent()
            })
            .collect();
        for body in bodies {
            self.rapier.wake_up(body, true);
        }
    }

    /// Removes a body, character or vehicle with its joints. Contacts it was in
    /// end at the next step.
    pub fn remove(&mut self, id: Id) -> Result<(), Error> {
        let entity = self.entities.remove(&id).ok_or(Error::Unknown(id))?;
        self.wake_neighbours(entity.collider);
        self.rapier.remove_body(entity.body);
        self.owners.remove(&entity.collider);
        self.characters.remove(&id);
        for character in self.characters.values_mut() {
            character.lose_ground(id);
        }
        self.vehicles.remove(&id);
        self.joints.retain(|_, j| j.a != id && j.b != id);
        let removed = &mut self.removed;
        self.touching.retain(|&(a, b), &mut sensor| {
            let involved = a == id || b == id;
            if involved {
                removed.push(ContactEvent::End { a, b, sensor });
            }
            !involved
        });
        Ok(())
    }

    fn entity(&self, id: Id) -> Result<&Entity, Error> {
        self.entities.get(&id).ok_or(Error::Unknown(id))
    }

    fn dynamic(&mut self, id: Id) -> Result<&mut RigidBody, Error> {
        let entity = self.entities.get(&id).ok_or(Error::Unknown(id))?;
        if entity.kind != Kind::Dynamic {
            return Err(Error::Unknown(id));
        }
        self.rapier
            .bodies
            .get_mut(entity.body)
            .ok_or(Error::Unknown(id))
    }

    pub fn body(&self, id: Id) -> Option<BodyState> {
        let entity = self.entities.get(&id)?;
        let body = self.rapier.bodies.get(entity.body)?;
        let position = body.position();
        Some(BodyState {
            transform: Transform::new(
                vec3(position.translation),
                quat(position.rotation),
                entity.scale,
            ),
            velocity: entity.drive.unwrap_or_else(|| vec3(body.linvel())),
            angular_velocity: vec3(body.angvel()),
            sleeping: body.is_sleeping(),
        })
    }

    /// The velocity of something physics can move: `None` for static bodies and
    /// sensors.
    pub fn velocity(&self, id: Id) -> Option<Vec3> {
        match self.entities.get(&id)?.kind {
            Kind::Static | Kind::Sensor => None,
            Kind::Character => Some(self.characters.get(&id)?.state.velocity),
            Kind::Dynamic | Kind::Kinematic => Some(self.body(id)?.velocity),
        }
    }

    /// Sets the velocity of a dynamic body, the walking velocity of a
    /// character, or the velocity that carries a kinematic body from now on.
    pub fn set_velocity(&mut self, id: Id, velocity: Vec3) -> Result<(), Error> {
        if !finite(velocity) {
            return Err(Error::Invalid("velocity"));
        }
        match self.entity(id)?.kind {
            Kind::Dynamic => self.dynamic(id)?.set_linvel(vector(velocity), true),
            Kind::Kinematic => {
                if let Some(entity) = self.entities.get_mut(&id) {
                    entity.drive = Some(velocity);
                }
            }
            Kind::Character => self.walk(id, velocity)?,
            Kind::Static | Kind::Sensor => return Err(Error::Unknown(id)),
        }
        Ok(())
    }

    pub fn set_angular_velocity(&mut self, id: Id, velocity: Vec3) -> Result<(), Error> {
        if !finite(velocity) {
            return Err(Error::Invalid("velocity"));
        }
        self.dynamic(id)?.set_angvel(vector(velocity), true);
        Ok(())
    }

    /// Pushes a dynamic body at its centre of mass, in newton seconds.
    pub fn apply_impulse(&mut self, id: Id, impulse: Vec3) -> Result<(), Error> {
        if !finite(impulse) {
            return Err(Error::Invalid("impulse"));
        }
        self.dynamic(id)?.apply_impulse(vector(impulse), true);
        Ok(())
    }

    /// Places an entity. A kinematic body travels there during the next step,
    /// pushing and carrying what is in the way; everything else jumps at once.
    /// The scale given when it was added is kept.
    pub fn set_transform(&mut self, id: Id, position: Vec3, turn: Quat) -> Result<(), Error> {
        if self.entity(id)?.kind != Kind::Kinematic {
            return self.teleport(id, position, turn);
        }
        if !finite(position) {
            return Err(Error::Invalid("transform"));
        }
        if let Some(entity) = self.entities.get_mut(&id) {
            entity.target = Some(pose(position, turn));
        }
        Ok(())
    }

    /// Moves an entity at once, without touching what lies between.
    pub fn teleport(&mut self, id: Id, position: Vec3, turn: Quat) -> Result<(), Error> {
        if !finite(position) {
            return Err(Error::Invalid("transform"));
        }
        let entity = self.entities.get_mut(&id).ok_or(Error::Unknown(id))?;
        entity.target = None;
        let (body, collider) = (entity.body, entity.collider);
        self.wake_neighbours(collider);
        if let Some(body) = self.rapier.bodies.get_mut(body) {
            body.set_position(pose(position, turn), true);
        }
        if let Some(character) = self.characters.get_mut(&id) {
            character.land_afresh();
        }
        self.refresh(collider);
        Ok(())
    }

    /// Advances by `dt` seconds. Use the same `dt` every step.
    pub fn step(&mut self, dt: f32) -> Result<(), Error> {
        if !(dt.is_finite() && dt > 0.0) {
            return Err(Error::Invalid("time step"));
        }
        self.events = std::mem::take(&mut self.removed);
        self.rapier.integration_parameters.dt = dt;
        self.move_kinematics(dt);
        self.step_characters(dt);
        self.step_vehicles(dt);

        let (collisions, received) = mpsc::channel();
        let (forces, _) = mpsc::channel();
        let (tears, _) = mpsc::channel();
        let collector = ChannelEventCollector::new(collisions, forces, tears);
        self.rapier.step_with_events(&(), &collector);
        drop(collector);
        for event in received.try_iter() {
            match event {
                CollisionEvent::Started(a, b, _) => self.began(a, b),
                CollisionEvent::Stopped(a, b, _) => self.ended(a, b),
            }
        }
        // Threads may report pairs in any order; each pair's own events keep
        // theirs.
        self.events.sort_by_key(ContactEvent::pair);
        Ok(())
    }

    /// What began and stopped touching in the last step, ordered by pair.
    pub fn events(&self) -> &[ContactEvent] {
        &self.events
    }

    fn move_kinematics(&mut self, dt: f32) {
        for entity in self.entities.values_mut() {
            if entity.kind != Kind::Kinematic {
                continue;
            }
            let Some(body) = self.rapier.bodies.get_mut(entity.body) else {
                continue;
            };
            if let Some(target) = entity.target.take() {
                body.set_next_kinematic_position(target);
            } else if let Some(velocity) = entity.drive {
                let mut next = *body.position();
                next.translation += vector(velocity) * dt;
                body.set_next_kinematic_position(next);
            }
        }
    }

    /// The two entities of a pair in the order events report them, and whether
    /// the first is a sensor.
    fn key(&self, a: ColliderHandle, b: ColliderHandle) -> Option<((Id, Id), bool)> {
        let (a, b) = (*self.owners.get(&a)?, *self.owners.get(&b)?);
        let (low, high) = (a.min(b), a.max(b));
        let sensor = |id| {
            self.entities
                .get(&id)
                .is_some_and(|e| e.kind == Kind::Sensor)
        };
        Some(match (sensor(low), sensor(high)) {
            (false, true) => ((high, low), true),
            (first, _) => ((low, high), first),
        })
    }

    fn began(&mut self, first: ColliderHandle, second: ColliderHandle) {
        let Some((pair, sensor)) = self.key(first, second) else {
            return;
        };
        if self.touching.insert(pair, sensor).is_some() {
            return;
        }
        let (a, b) = pair;
        let (point, normal, impulse) = if sensor {
            (Vec3::ZERO, Vec3::ZERO, 0.0)
        } else {
            self.contact(a, first, second)
        };
        self.events.push(ContactEvent::Begin {
            a,
            b,
            sensor,
            point,
            normal,
            impulse,
        });
    }

    /// Point, normal from `a`, and impulse of the contact between two colliders.
    fn contact(&self, a: Id, first: ColliderHandle, second: ColliderHandle) -> (Vec3, Vec3, f32) {
        let none = (Vec3::ZERO, Vec3::ZERO, 0.0);
        let Some(pair) = self.rapier.narrow_phase.contact_pair(first, second) else {
            return none;
        };
        let Some((manifold, contact)) = pair.find_deepest_contact() else {
            return none;
        };
        let place = |collider, sub: Option<&Pose>, local| {
            let at = self.rapier.colliders.get(collider)?.position();
            Some(match sub {
                Some(sub) => at * (*sub * local),
                None => at * local,
            })
        };
        let (Some(p1), Some(p2)) = (
            place(pair.collider1, manifold.subshape_pos1(), contact.local_p1),
            place(pair.collider2, manifold.subshape_pos2(), contact.local_p2),
        ) else {
            return none;
        };
        let mut normal = vec3(manifold.data.normal);
        if self.owners.get(&pair.collider1) != Some(&a) {
            normal = Vec3::new(-normal.x, -normal.y, -normal.z);
        }
        (
            vec3((p1 + p2) * 0.5),
            normal,
            pair.total_impulse_magnitude(),
        )
    }

    fn ended(&mut self, first: ColliderHandle, second: ColliderHandle) {
        let Some((pair, _)) = self.key(first, second) else {
            return;
        };
        if let Some(sensor) = self.touching.remove(&pair) {
            let (a, b) = pair;
            self.events.push(ContactEvent::End { a, b, sensor });
        }
    }

    /// A hash of every body's position and motion, for comparing two runs.
    pub fn state_hash(&self) -> u64 {
        let mut hash = 0xcbf2_9ce4_8422_2325_u64;
        let mut mix = |value: u64| {
            for byte in value.to_le_bytes() {
                hash = (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3);
            }
        };
        for (&id, entity) in &self.entities {
            let Some(body) = self.rapier.bodies.get(entity.body) else {
                continue;
            };
            mix(id);
            let position = body.position();
            let (p, r) = (position.translation, position.rotation);
            let (v, w) = (body.linvel(), body.angvel());
            for value in [
                p.x, p.y, p.z, r.x, r.y, r.z, r.w, v.x, v.y, v.z, w.x, w.y, w.z,
            ] {
                mix(u64::from(value.to_bits()));
            }
        }
        hash
    }
}
