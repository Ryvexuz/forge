//! The colliders of a level in the physics world, under the ids of their entities.

use std::collections::BTreeMap;

use foundation::quat::Quat;
use foundation::transform::Transform;
use foundation::vec::Vec3;
use game_physics::{
    BodySpec, BodyType, CharacterSpec, Config, ContactEvent, QueryFilter, Shape as Solid,
    World as Physics,
};
use game_script::{Contact, ContactKind, EntityId, RayHit};
use live_link::level_document::{Body, Collider, Shape};

use super::models::Triangles;

pub struct Bodies {
    physics: Physics,
    kinds: BTreeMap<EntityId, Body>,
    /// Velocities that kinematic bodies were given. Physics reports how they really move.
    drives: BTreeMap<EntityId, Vec3>,
    /// Where kinematic bodies were put since the last step.
    puts: BTreeMap<EntityId, Transform>,
}

impl std::fmt::Debug for Bodies {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Bodies({})", self.kinds.len())
    }
}

impl Bodies {
    pub fn new(gravity: Vec3) -> Result<Self, String> {
        let config = Config {
            gravity,
            ..Config::default()
        };
        Ok(Self {
            physics: Physics::new(config).map_err(|e| e.to_string())?,
            kinds: BTreeMap::new(),
            drives: BTreeMap::new(),
            puts: BTreeMap::new(),
        })
    }

    /// Adds the terrain, which belongs to an entity of its own.
    pub fn add_ground(&mut self, id: EntityId, ground: Triangles) -> Result<(), String> {
        let Triangles { vertices, indices } = ground;
        let shape = Solid::TriMesh { vertices, indices };
        let spec = BodySpec::new(shape, BodyType::Static, Vec3::ZERO);
        self.physics.add(id, &spec).map_err(|e| e.to_string())?;
        self.kinds.insert(id, Body::Static);
        Ok(())
    }

    /// `mesh` finds the triangles of a model.
    pub fn add<'a>(
        &mut self,
        id: EntityId,
        collider: &Collider,
        at: Transform,
        mesh: impl Fn(&str) -> Option<&'a Triangles>,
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
                    let Triangles { vertices, indices } = mesh(asset)
                        .ok_or_else(|| format!("there is no model `{asset}`"))?
                        .clone();
                    Solid::TriMesh { vertices, indices }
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
            // It is there: both lists change together.
            let _ = self.physics.remove(id);
            self.drives.remove(&id);
            self.puts.remove(&id);
        }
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
        let placed = self.physics.set_transform(id, at.translation, at.rotation);
        placed.map_err(|e| e.to_string())
    }

    /// Gives a body another size. A character keeps its feet where they are, so it may end up at
    /// another place, which is returned.
    pub fn resize(&mut self, id: EntityId, scale: Vec3) -> Result<Option<Vec3>, String> {
        let Some(kind) = self.kinds.get(&id) else {
            return Ok(None);
        };
        let resized = self.physics.set_scale(id, scale);
        resized.map_err(|e| e.to_string())?;
        let state = matches!(kind, Body::Character { .. }).then(|| self.physics.character(id));
        Ok(state.flatten().map(|state| state.position))
    }

    /// `None` for things that physics does not move.
    pub fn velocity(&self, id: EntityId) -> Option<Vec3> {
        self.physics.velocity(id)
    }

    pub fn set_velocity(&mut self, id: EntityId, velocity: Vec3) -> Result<(), String> {
        self.physics
            .set_velocity(id, velocity)
            .map_err(|e| e.to_string())?;
        if let Some(Body::Kinematic) = self.kinds.get(&id) {
            self.drives.insert(id, velocity);
        }
        Ok(())
    }

    /// The nearest solid thing.
    pub fn raycast(
        &self,
        origin: Vec3,
        direction: Vec3,
        max_distance: f32,
        ignore: &[EntityId],
    ) -> Option<RayHit> {
        let filter = QueryFilter {
            ignore,
            ..QueryFilter::default()
        };
        let hit = self
            .physics
            .raycast(origin, direction, max_distance, &filter)?;
        Some(RayHit {
            entity: hit.id,
            point: hit.point,
            normal: hit.normal,
            distance: hit.distance,
        })
    }

    /// Advances physics by one step and lists what began or stopped touching.
    pub fn step(&mut self, seconds: f32) -> Result<Vec<Contact>, String> {
        for (id, at) in std::mem::take(&mut self.puts) {
            // Being put somewhere does not stop what moves by itself.
            let own = self.drives.get(&id).copied().unwrap_or(Vec3::ZERO);
            let to = at.translation + own * seconds;
            let placed = self.physics.set_transform(id, to, at.rotation);
            placed.map_err(|e| e.to_string())?;
        }
        self.physics.step(seconds).map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for event in self.physics.events() {
            let (a, b) = event.pair();
            let kind = match *event {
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
        Ok(out)
    }

    /// Where physics took the things it moves, in ascending id order.
    pub fn moved(&self) -> impl Iterator<Item = (EntityId, Transform)> {
        self.kinds.iter().filter_map(|(id, kind)| {
            if matches!(kind, Body::Static | Body::Sensor) {
                return None;
            }
            let state = self.physics.body(*id)?;
            (!state.sleeping).then_some((*id, state.transform))
        })
    }

    pub fn checksum(&self) -> u64 {
        self.physics.state_hash()
    }
}
