//! The colliders of a level in the physics world, under the ids of their entities.

use std::collections::{BTreeMap, BTreeSet};

use foundation::quat::Quat;
use foundation::transform::Transform;
use foundation::vec::Vec3;
use game_physics::{
    BodySpec, BodyType, CharacterSpec, Config, ContactEvent, Hit, QueryFilter, Shape as Solid,
    World as Physics,
};
use game_script::space::scaled;
use game_script::{Contact, ContactKind, EntityId, RayHit};
use live_link::level_document::{Body, Collider, Shape};

use super::models::Triangles;

/// A character touches what is this close, in metres. Physics keeps a gap of 1 cm around it.
const TOUCH: f32 = 0.03;
/// It has let go when it is further away than this, so that trembling is not touching again.
const LET_GO: f32 = 0.06;

/// Moving things are looked for this far around characters.
const REACH: f32 = 0.5;

/// Physics reports nothing for characters that meet fixed or moved things, so this keeps track.
struct Walker {
    radius: f32,
    height: f32,
    offset: Vec3,
    mass: f32,
    /// Where it was told to go.
    wish: Vec3,
    touching: BTreeSet<EntityId>,
}

pub struct Bodies {
    physics: Physics,
    kinds: BTreeMap<EntityId, Body>,
    walkers: BTreeMap<EntityId, Walker>,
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
            walkers: BTreeMap::new(),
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
            // Characters stay upright, so only their size follows the entity.
            let scale = at.scale.abs();
            let spec = CharacterSpec {
                radius: radius * scale.x.max(scale.z),
                height: height * scale.y,
                offset: scaled(offset, at.scale),
                mass,
                ..CharacterSpec::default()
            };
            let added = self.physics.add_character(id, &spec, at.translation);
            added.map_err(|e| e.to_string())?;
            let walker = Walker {
                radius: spec.radius,
                height: spec.height,
                offset: spec.offset,
                mass,
                wish: Vec3::ZERO,
                touching: BTreeSet::new(),
            };
            self.walkers.insert(id, walker);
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
            self.walkers.remove(&id);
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

    /// `None` for things that physics does not move.
    pub fn velocity(&self, id: EntityId) -> Option<Vec3> {
        self.physics.velocity(id)
    }

    pub fn set_velocity(&mut self, id: EntityId, velocity: Vec3) -> Result<(), String> {
        if let Some(Body::Character { .. }) = self.kinds.get(&id) {
            // Scripts add the height part of the old velocity to leave falling to physics. Only
            // more than that is a jump.
            let old = self.physics.velocity(id).unwrap_or(Vec3::ZERO);
            if velocity.y > old.y.max(0.0) + 0.01 {
                self.physics
                    .jump(id, velocity.y)
                    .map_err(|e| e.to_string())?;
            }
        }
        self.physics
            .set_velocity(id, velocity)
            .map_err(|e| e.to_string())?;
        if let Some(walker) = self.walkers.get_mut(&id) {
            walker.wish = Vec3::new(velocity.x, 0.0, velocity.z);
        }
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
            let of_walker = self.walkers.contains_key(&a) || self.walkers.contains_key(&b);
            let kind = match *event {
                ContactEvent::Begin { sensor: true, .. } => ContactKind::TriggerEnter,
                ContactEvent::End { sensor: true, .. } => ContactKind::TriggerExit,
                // Only some of them come from physics, so all come from `touches`.
                _ if of_walker => continue,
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
        self.touches(seconds, &mut out)?;
        Ok(out)
    }

    /// Adds what characters began to touch.
    fn touches(&mut self, seconds: f32, out: &mut Vec<Contact>) -> Result<(), String> {
        let mut now = Vec::with_capacity(self.walkers.len());
        let pushers = self.kinds.values().any(|kind| *kind == Body::Kinematic);
        for (id, walker) in &self.walkers {
            let Some(state) = self.physics.character(*id) else {
                continue;
            };
            let at = state.position + walker.offset;
            let near = |margin: f32| {
                let shape = Solid::Capsule {
                    radius: walker.radius + margin,
                    height: walker.height + 2.0 * margin,
                };
                let filter = QueryFilter {
                    ignore: &[*id],
                    ..QueryFilter::default()
                };
                let found = self.physics.overlap(&shape, at, Quat::IDENTITY, &filter);
                found.map_err(|e| e.to_string())
            };
            let mut touching: BTreeSet<EntityId> = near(LET_GO)?.into_iter().collect();
            if !touching.is_subset(&walker.touching) {
                let close = near(TOUCH)?;
                touching.retain(|other| walker.touching.contains(other) || close.contains(other));
            }
            // Only moving things can push.
            let around = if pushers { near(REACH)? } else { Vec::new() };
            for other in around {
                if !touching.contains(&other) && self.is_pushed(at, walker, other, seconds) {
                    touching.insert(other);
                }
            }
            for other in touching.difference(&walker.touching) {
                let met = self
                    .walkers
                    .get(other)
                    .is_some_and(|w| w.touching.contains(id));
                // Two characters find each other. The one with the smaller id reports it.
                if met || (self.walkers.contains_key(other) && other < id) {
                    continue;
                }
                let (point, normal) = self.meeting(at, walker, *other);
                let theirs = self.physics.velocity(*other).unwrap_or(Vec3::ZERO);
                let speed = (theirs - walker.wish).dot(normal).max(0.0);
                let kind = ContactKind::Collision {
                    point,
                    normal,
                    impulse: speed * walker.mass,
                };
                out.push(Contact {
                    a: *id,
                    b: *other,
                    kind,
                });
            }
            now.push((*id, touching));
        }
        for (id, touching) in now {
            if let Some(walker) = self.walkers.get_mut(&id) {
                walker.touching = touching;
            }
        }
        Ok(())
    }

    /// Whether a moving thing drives a character ahead of itself. Physics keeps the two apart by
    /// about as far as the thing goes in a step.
    fn is_pushed(&self, at: Vec3, walker: &Walker, other: EntityId, seconds: f32) -> bool {
        if !matches!(self.kinds.get(&other), Some(Body::Kinematic)) {
            return false;
        }
        let way = walker.wish - self.physics.velocity(other).unwrap_or(Vec3::ZERO);
        let speed = way.length();
        let reach = 2.0 * speed * seconds + TOUCH;
        speed > 1e-3 && self.cast(at, walker, 0.0, way, reach, other).is_some()
    }

    /// Moves the shape of a character, made slimmer all around, until it meets one certain thing.
    fn cast(
        &self,
        at: Vec3,
        walker: &Walker,
        slimmer: f32,
        way: Vec3,
        reach: f32,
        other: EntityId,
    ) -> Option<Hit> {
        let shape = Solid::Capsule {
            radius: walker.radius - slimmer,
            height: walker.height - 2.0 * slimmer,
        };
        let others = self.kinds.keys().copied().filter(|id| *id != other);
        let others: Vec<EntityId> = others.collect();
        let filter = QueryFilter {
            ignore: &others,
            ..QueryFilter::default()
        };
        let hit = self
            .physics
            .shape_cast(&shape, at, Quat::IDENTITY, way, reach, &filter);
        hit.ok().flatten()
    }

    /// Where a character touches something, and the direction from there to the character.
    fn meeting(&self, at: Vec3, walker: &Walker, other: EntityId) -> (Vec3, Vec3) {
        // A slimmer copy finds the surface from outside.
        let slim = walker.radius * 0.5;
        let theirs = self.physics.velocity(other).unwrap_or(Vec3::ZERO);
        let ways = [
            walker.wish - theirs,
            Vec3::Y * -1.0,
            Vec3::Y,
            Vec3::X,
            Vec3::X * -1.0,
            Vec3::Z,
            Vec3::Z * -1.0,
        ];
        let reach = 2.0 * (slim + LET_GO);
        let hits = ways
            .into_iter()
            .filter(|way| way.length() > 1e-3)
            .filter_map(|way| self.cast(at, walker, slim, way, reach, other));
        let nearest = hits.min_by(|a, b| a.distance.total_cmp(&b.distance));
        // Something with a sharp edge can be missed by every way.
        nearest.map_or((at, Vec3::Y), |hit| (hit.point, hit.normal))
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
