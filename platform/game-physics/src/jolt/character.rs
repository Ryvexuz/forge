//! Characters. They walk by the same rules as on Rapier, in [`crate::character`]; here is what
//! those rules ask of this engine. A character is a body moved by hand that has its capsule.

use super::outline::Meets;
use super::{Entity, Jolt, Kind, turned, vec3};
use crate::character::{self, Character, Seen, Surroundings};
use crate::shape::{pose, quat, vec3 as from_parry, vector};
use crate::sweep::{Obstacle, Push, SKIN};
use crate::types::*;
use foundation::quat::Quat;
use foundation::vec::Vec3;
use jolt_bridge::{ALL_DOFS, BodyDesc, Motion, object_layer};
use rapier3d::parry::query::{DefaultQueryDispatcher, PersistentQueryDispatcher};
use rapier3d::parry::shape::{Capsule, Shape as _};
use rapier3d::prelude::{Aabb, BoundingVolume, ContactManifold, Pose, Rotation, Vector};
use std::collections::BTreeMap;

/// How much further than its skin a character looks for what it pushes, as Rapier does.
const AHEAD: f32 = 0.05;

impl Jolt {
    pub(crate) fn add_character(
        &mut self,
        id: Id,
        spec: &CharacterSpec,
        position: Vec3,
    ) -> Result<(), Error> {
        if self.contains(id) {
            return Err(Error::Exists(id));
        }
        let character = Character::new(*spec, position)?;
        let (capsule, offset) = character.geometry();
        let shape = Self::capsule(&capsule, offset)?;
        let usual = BodySpec::new(
            Shape::Sphere { radius: 1.0 },
            BodyType::Kinematic,
            Vec3::ZERO,
        );
        let body = self
            .jolt
            .add(&BodyDesc {
                shape: &shape,
                position: position.to_array(),
                rotation: Quat::IDENTITY.to_xyzw(),
                velocity: [0.0; 3],
                spin: [0.0; 3],
                friction: usual.friction,
                restitution: usual.bounce,
                gravity: 0.0,
                linear_damping: 0.0,
                angular_damping: 0.0,
                mass: 1.0,
                inertia: [0.0; 9],
                user: id,
                layer: object_layer(spec.layer.0, Motion::Kinematic, false),
                motion: Motion::Kinematic,
                dofs: ALL_DOFS,
                ccd: false,
            })
            .ok_or(Error::Invalid("no room in the Jolt world"))?;
        let mut entity = Entity::new(Kind::Character, spec.layer, Vec3::ONE);
        entity.bodies = vec![Some(body)];
        self.insert(id, entity);
        self.characters.insert(id, character);
        Ok(())
    }

    /// The capsule of a character at its place in the body.
    pub(super) fn capsule(capsule: &Capsule, offset: Vec3) -> Result<super::Made, Error> {
        let shape = Shape::Capsule {
            radius: capsule.radius,
            height: 2.0 * (capsule.half_height() + capsule.radius),
        };
        let shape = super::build(&shape, Vec3::ONE, false)?;
        let placed = shape.placed(offset.to_array(), turned(Quat::IDENTITY));
        placed
            .map(std::sync::Arc::new)
            .ok_or(Error::Invalid("shape offset"))
    }

    pub(crate) fn walk(&mut self, id: Id, velocity: Vec3) -> Result<(), Error> {
        let character = self.characters.get_mut(&id).ok_or(Error::Unknown(id))?;
        character.walk(velocity)
    }

    pub(crate) fn jump(&mut self, id: Id, speed: f32) -> Result<(), Error> {
        let character = self.characters.get_mut(&id).ok_or(Error::Unknown(id))?;
        character.jump(speed)
    }

    pub(crate) fn character(&self, id: Id) -> Option<CharacterState> {
        let mut state = self.characters.get(&id)?.state;
        state.position = self.body(id)?.transform.translation;
        Some(state)
    }

    pub(crate) fn motion(&self, id: Id) -> Option<CharacterMotion> {
        let character = self.characters.get(&id)?;
        Some(character.motion(self.body(id)?.transform.translation))
    }

    pub(crate) fn set_motion(&mut self, id: Id, motion: &CharacterMotion) -> Result<(), Error> {
        character::sound(motion)?;
        if !self.characters.contains_key(&id) {
            return Err(Error::Unknown(id));
        }
        self.teleport(id, motion.position, Quat::IDENTITY)?;
        if let Some(character) = self.characters.get_mut(&id) {
            character.restore(motion);
        }
        Ok(())
    }

    /// The arc that what is at `point` of a moving body goes through in `dt`.
    fn arc(state: &jolt_bridge::State, point: Vector, dt: f32) -> Vector {
        let about = vector(vec3(state.centre));
        let turn = Rotation::from_scaled_axis(vector(vec3(state.spin)) * dt);
        about + turn * (point - about) + vector(vec3(state.velocity)) * dt - point
    }
}

impl Surroundings for Jolt {
    type Shape = Meets;

    fn gravity(&self) -> Vec3 {
        self.config.gravity
    }

    fn characters(&self) -> &BTreeMap<Id, Character<Meets>> {
        &self.characters
    }

    fn characters_mut(&mut self) -> &mut BTreeMap<Id, Character<Meets>> {
        &mut self.characters
    }

    fn stance(&self, id: Id) -> Option<Pose> {
        let state = self.jolt.state(self.entities.get(&id)?.body()?);
        Some(pose(vec3(state.position), Quat::from_xyzw(state.rotation)))
    }

    fn carried(&self, ground: Id, foot: Vector, dt: f32) -> Option<Vector> {
        let entity = self.entities.get(&ground)?;
        let moving = matches!(entity.kind, Kind::Kinematic | Kind::Dynamic);
        Some(match entity.body() {
            Some(body) if moving => Self::arc(&self.jolt.state(body), foot, dt),
            _ => Vector::ZERO,
        })
    }

    fn obstacles(
        &self,
        id: Id,
        layer: Layer,
        area: Aabb,
        foot: Vector,
        dt: f32,
    ) -> Vec<Obstacle<'_, Meets>> {
        let mut found = Vec::new();
        for other in self.within(area) {
            let Some(entity) = self.entities.get(&other) else {
                continue;
            };
            if other == id || entity.kind == Kind::Sensor || !self.meet(layer, entity.layer) {
                continue;
            }
            let travel = match entity.body() {
                Some(body) if entity.kind == Kind::Kinematic => {
                    Self::arc(&self.jolt.state(body), foot, dt)
                }
                _ => Vector::ZERO,
            };
            self.shapes_within(other, area, |handle, pose, shape, bounds| {
                found.push(Obstacle {
                    id: other,
                    handle,
                    pose,
                    shape,
                    bounds,
                    dynamic: entity.kind == Kind::Dynamic,
                    character: entity.kind == Kind::Character,
                    travel,
                });
            });
        }
        found
    }

    fn push(&mut self, own: Id, capsule: &Capsule, mass: f32, pushes: &[Push<Meets>], dt: f32) {
        let prediction = SKIN + AHEAD;
        for push in pushes {
            let here = Pose::from_translation(push.at);
            let velocity = push.normal * push.left.dot(push.normal) / dt;
            let area = capsule.compute_aabb(&here).loosened(prediction);
            // Where they touch is all found before anything is pushed.
            let mut touches: Vec<(Id, Vector, Vector)> = Vec::new();
            let mut manifolds: Vec<ContactManifold> = Vec::new();
            for other in self.within(area) {
                let dynamic = self
                    .entities
                    .get(&other)
                    .is_some_and(|e| e.kind == Kind::Dynamic);
                if other == own || !dynamic {
                    continue;
                }
                self.shapes_within(other, area, |_, pose, shape, _| {
                    manifolds.clear();
                    let _ = DefaultQueryDispatcher.contact_manifolds(
                        &here.inv_mul(&pose),
                        capsule,
                        shape,
                        prediction,
                        &mut manifolds,
                        &mut None,
                    );
                    for manifold in &manifolds {
                        let normal = here.rotation * manifold.local_n1;
                        let near = manifold.points.iter().filter(|p| p.dist <= prediction);
                        touches.extend(near.map(|p| (other, normal, pose * p.local_p2)));
                    }
                });
            }
            for (other, normal, at) in touches {
                let Some(body) = self.entities.get(&other).and_then(Entity::body) else {
                    continue;
                };
                let state = self.jolt.state(body);
                let weight = self.jolt.mass(body);
                let moving = vector(vec3(state.velocity))
                    + vector(vec3(state.spin)).cross(at - vector(vec3(state.centre)));
                let speed = (velocity - moving).dot(normal).max(0.0);
                let impulse = normal * speed * (weight * mass / (weight + mass));
                let _ = self.apply_impulse_at(other, from_parry(impulse), from_parry(at));
            }
        }
    }

    fn send(&mut self, id: Id, to: Pose, dt: f32) {
        if let Some(body) = self.entities.get(&id).and_then(Entity::body) {
            let position = from_parry(to.translation).to_array();
            let rotation = turned(quat(to.rotation));
            self.jolt.drive(body, position, rotation, dt);
            self.arrivals.push((body, position, rotation));
        }
    }

    fn struck(&self, id: Id) -> Vec<(Meets, f32)> {
        self.struck.get(&id).cloned().unwrap_or_default()
    }

    fn look(&self, own: Id, shape: Meets) -> Option<Seen<'_>> {
        let layer = self.entities.get(&own)?.layer;
        let entity = self.entities.get(&shape.id())?;
        if !self.meet(layer, entity.layer) {
            return None;
        }
        let (pose, geometry) = self.shape_of(shape)?;
        Some(Seen {
            id: shape.id(),
            pose,
            shape: geometry,
            fixed: matches!(entity.kind, Kind::Static | Kind::Sensor),
        })
    }

    fn velocity_at(&self, shape: Meets, point: Vector) -> Vector {
        let entity = self.entities.get(&shape.id());
        let moving = entity.filter(|e| e.moves()).and_then(Entity::body);
        moving.map_or(Vector::ZERO, |body| {
            let state = self.jolt.state(body);
            vector(vec3(state.velocity))
                + vector(vec3(state.spin)).cross(point - vector(vec3(state.centre)))
        })
    }

    fn velocity_before(&self, shape: Meets, point: Vector) -> Vector {
        vector(self.moved_at(shape.id(), from_parry(point)))
    }

    fn reports(&mut self) -> (&mut BTreeMap<(Id, Id), bool>, &mut Vec<ContactEvent>) {
        (&mut self.touching, &mut self.events)
    }

    fn touched(&self, pair: &(Id, Id)) -> bool {
        self.touching.contains_key(pair)
    }

    #[cfg(feature = "parallel")]
    fn pool(&self) -> Option<std::sync::Arc<rayon::ThreadPool>> {
        self.pool.clone()
    }
}
