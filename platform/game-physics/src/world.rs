//! Bodies, stepping and contact events.
//!
//! Everything that affects the simulation is walked in id order, never in hash
//! order, so that results repeat.

use crate::character::Character;
use crate::cover::{Covers, Touches};
use crate::joint::Joint;
use crate::narrow::Snug;
use crate::shape::{self, finite, pose, quat, vec3, vector};
use crate::types::*;
use crate::vehicle::Vehicle;
use crate::water::Volume;
use foundation::quat::Quat;
use foundation::transform::Transform;
use foundation::vec::Vec3;
use rapier3d::parry::partitioning::{Bvh, BvhBuildStrategy};
use rapier3d::parry::shape::SharedShape;
use rapier3d::prelude::*;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, LazyLock, mpsc};
use threads::Pool;
use threads::prelude::*;

/// A shape of a kind Rapier's continuous collision leaves out, for [`World::attach`].
static UNSWEPT: LazyLock<SharedShape> =
    LazyLock::new(|| SharedShape::polyline(vec![Vector::ZERO, Vector::X], None));

/// Rapier's length unit, in metres. It pads the broad-phase box of every
/// collider that has moved by 0.04 of these on each side, and at one metre a
/// piece of rubble a few centimetres across took five times the pairs on the
/// step after it came loose. A power of two, so that what else the unit scales
/// is given back exactly.
const LENGTH_UNIT: f32 = 0.25;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Static,
    Dynamic,
    Kinematic,
    Sensor,
    Character,
}

/// Two that began to touch, and where among the events that is told.
struct Begun {
    event: usize,
    pair: (Id, Id),
    first: ColliderHandle,
    second: ColliderHandle,
}

/// The fixed ground and walls made of triangles, to be found by where they are.
struct Walls {
    colliders: Vec<ColliderHandle>,
    tree: Bvh,
}

fn of_triangles(shape: &dyn rapier3d::prelude::Shape) -> bool {
    shape.as_heightfield().is_some() || shape.as_trimesh().is_some()
}

/// What `work` makes of each item, in their order. On the pool's threads when
/// there are enough items to be worth handing out.
fn spread<I: Sync, R: Send>(pool: &Pool, items: &[I], work: impl Fn(&I) -> R + Sync) -> Vec<R> {
    const ENOUGH: usize = 256;
    if items.len() > ENOUGH && pool.size() > 1 {
        let parts = items.par_iter().with_min_len(ENOUGH / 4);
        return pool.run(|| parts.map(&work).collect());
    }
    items.iter().map(work).collect()
}

/// A body's motion: nothing for one that is fixed.
#[derive(Clone, Copy, Default)]
pub(crate) struct Moving {
    position: Pose,
    velocity: Vector,
    spin: Vector,
    centre: Vector,
}

impl Moving {
    pub(crate) fn at(&self, point: Vector) -> Vector {
        self.velocity + self.spin.cross(point - self.centre)
    }
}

pub(crate) struct Entity {
    pub(crate) body: RigidBodyHandle,
    /// The only one, or one of its parts.
    pub(crate) collider: ColliderHandle,
    /// For a body made of parts, each part's collider until it is taken away.
    parts: Vec<Option<ColliderHandle>>,
    pub(crate) kind: Kind,
    scale: Vec3,
    /// The shape and offset as given, for scaling again. Characters keep
    /// their own.
    source: Option<(crate::types::Shape, Vec3)>,
    /// Its mass frame was given, and holds at the size it was added.
    weighed: bool,
    /// Where its mass is, if not in the middle of its shape.
    centre: Option<Vec3>,
    /// Where a kinematic body was told to be by the end of the next step.
    target: Option<Pose>,
    /// The velocity a kinematic body was given, which carries it every step.
    drive: Option<Vec3>,
    /// The turn rate a kinematic body was given, which turns it every step.
    spin: Option<Vec3>,
}

impl Entity {
    fn new(body: RigidBodyHandle, collider: ColliderHandle, kind: Kind, scale: Vec3) -> Self {
        Self {
            body,
            collider,
            parts: Vec::new(),
            kind,
            scale,
            source: None,
            weighed: false,
            centre: None,
            target: None,
            drive: None,
            spin: None,
        }
    }
}

/// A turn rate without its parts about locked axes, which Rapier would keep
/// turning.
/// Gives a collider its mass, about a centre in its own space.
fn weigh(collider: ColliderBuilder, mass: f32, centre: Option<Vector>) -> ColliderBuilder {
    let Some(centre) = centre else {
        return collider.mass(mass);
    };
    let mut own = collider.shape.mass_properties(1.0);
    if own.inv_mass == 0.0 {
        // Something without a volume, which has no centre to move either.
        return collider.mass(mass);
    }
    own.set_mass(mass, true);
    own.local_com = centre;
    collider.mass_properties(own)
}

fn unlocked(spin: Vec3, locked: [bool; 3]) -> Vector {
    let kept = |locked: bool, value: f32| if locked { 0.0 } else { value };
    Vector::new(
        kept(locked[0], spin.x),
        kept(locked[1], spin.y),
        kept(locked[2], spin.z),
    )
}

/// A simulated world.
pub struct World {
    pub(crate) config: Config,
    pub(crate) rapier: PhysicsWorld,
    pub(crate) entities: BTreeMap<Id, Entity>,
    /// Which entity a collider belongs to. Only ever looked up.
    pub(crate) owners: HashMap<ColliderHandle, Id>,
    /// The tiles of ground that comes in tiles: what they are of, and what stands on them.
    pub(crate) grounds: BTreeMap<Id, BTreeMap<[u32; 2], [Option<ColliderHandle>; 2]>>,
    pub(crate) covers: Covers,
    /// How well tyres hold on what is not ground, where that is not by its friction.
    pub(crate) grips: HashMap<Id, f32>,
    pub(crate) characters: BTreeMap<Id, Character>,
    pub(crate) vehicles: BTreeMap<Id, Vehicle>,
    pub(crate) joints: BTreeMap<u64, Joint>,
    pub(crate) next_joint: u64,
    pub(crate) broken_joints: Vec<BrokenJoint>,
    /// Pairs now in contact, keyed as their events report them, with whether
    /// the first is a sensor.
    pub(crate) touching: BTreeMap<(Id, Id), bool>,
    /// Pairs of a resized entity, waiting to be found again.
    recheck: BTreeMap<(Id, Id), bool>,
    /// Those of `touching` that characters found by their distance in the last
    /// step, so as not to look through all for them.
    pub(crate) by_distance: Vec<(Id, Id)>,
    /// Removed since the last step. What they touched is still in `touching`
    /// and `recheck`, which are looked through once for all of them.
    pub(crate) gone: BTreeSet<Id>,
    /// Bodies with a force on them, until the next step is over.
    pub(crate) forced: BTreeSet<Id>,
    /// Of what has been in water.
    pub(crate) volumes: BTreeMap<Id, Arc<Volume>>,
    /// End events caused by removals, delivered by the next step.
    removed: Vec<ContactEvent>,
    /// How each body that can move did so before the step, by the index of its
    /// handle. Contacts are judged by it: after the step they have already
    /// stopped each other.
    pub(crate) before: Vec<Moving>,
    /// What `hold_back` looks among. None once one was added or moved.
    walls: Option<Walls>,
    pub(crate) events: Vec<ContactEvent>,
}

/// What never moves needs no mass. Rapier would add it up from all triangles of a mesh in the step
/// after it was added, which takes longer than all the rest of that step.
fn weightless(kind: Kind, collider: ColliderBuilder) -> ColliderBuilder {
    match kind {
        Kind::Static | Kind::Sensor => collider.density(0.0),
        _ => collider,
    }
}

impl World {
    pub fn new(config: Config) -> Result<Self, Error> {
        if !finite(config.gravity) {
            return Err(Error::Invalid("gravity"));
        }
        if config.solver_iterations == 0 {
            return Err(Error::Invalid("solver iterations"));
        }
        let mut rapier = PhysicsWorld {
            bodies: RigidBodySet::with_capacity(config.room),
            colliders: ColliderSet::with_capacity(config.room),
            narrow_phase: NarrowPhase::with_query_dispatcher(Snug),
            ..PhysicsWorld::new()
        };
        rapier.gravity = vector(config.gravity);
        rapier.integration_parameters.num_solver_iterations = config.solver_iterations;
        // Only the padding is meant to change: the other lengths Rapier counts
        // in this unit, and each body's sleep speed, stay what they were.
        let lengths = &mut rapier.integration_parameters;
        lengths.length_unit = LENGTH_UNIT;
        for length in [
            &mut lengths.normalized_allowed_linear_error,
            &mut lengths.normalized_max_corrective_velocity,
            &mut lengths.normalized_prediction_distance,
            &mut lengths.normalized_max_linear_velocity,
            &mut lengths.normalized_contact_recycle_distance,
        ] {
            *length /= LENGTH_UNIT;
        }
        Ok(Self {
            config,
            rapier,
            entities: BTreeMap::new(),
            owners: HashMap::new(),
            grounds: BTreeMap::new(),
            covers: Covers::new(),
            grips: HashMap::new(),
            characters: BTreeMap::new(),
            vehicles: BTreeMap::new(),
            joints: BTreeMap::new(),
            next_joint: 0,
            broken_joints: Vec::new(),
            touching: BTreeMap::new(),
            recheck: BTreeMap::new(),
            by_distance: Vec::new(),
            gone: BTreeSet::new(),
            forced: BTreeSet::new(),
            volumes: BTreeMap::new(),
            removed: Vec::new(),
            before: Vec::new(),
            walls: None,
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
                    .angvel(unlocked(spec.angular_velocity, spec.locked_rotation)),
            ),
        };
        body = body
            .pose(position)
            .can_sleep(spec.can_sleep)
            .ccd_enabled(spec.continuous)
            .gravity_scale(spec.gravity_scale)
            .linear_damping(spec.linear_damping)
            .angular_damping(spec.angular_damping);
        let [x, y, z] = spec.locked_rotation;
        body = body.enabled_rotations(!x, !y, !z);
        let [x, y, z] = spec.locked_translation;
        body = body.enabled_translations(!x, !y, !z);
        let mut collider = ColliderBuilder::new(geometry)
            .translation(vector(shape::offset(spec)))
            .friction(spec.friction)
            .restitution(spec.bounce);
        if let BodyType::Dynamic { mass } = spec.body {
            collider = match spec.mass_frame {
                Some(frame) => {
                    // In the collider's space, which the offset moves.
                    let centre = vector(frame.centre) - vector(shape::offset(spec));
                    collider.mass_properties(MassProperties::with_principal_inertia_frame(
                        centre,
                        mass,
                        vector(frame.moments),
                        shape::rotation(frame.axes),
                    ))
                }
                None => {
                    let centre = spec.centre.map(|centre| {
                        let scale = spec.transform.scale;
                        let scaled =
                            Vec3::new(centre.x * scale.x, centre.y * scale.y, centre.z * scale.z);
                        vector(scaled) - vector(shape::offset(spec))
                    });
                    weigh(collider, mass, centre)
                }
            };
        }
        self.insert(id, kind, spec.layer, spec.transform.scale, body, collider);
        let entity = self.entities.get_mut(&id).ok_or(Error::Unknown(id))?;
        entity.source = Some((spec.shape.clone(), spec.offset));
        entity.weighed = spec.mass_frame.is_some();
        entity.centre = spec.centre;
        if kind == Kind::Dynamic
            && spec.can_sleep
            && let Some(body) = self.rapier.bodies.get_mut(entity.body)
        {
            let activation = body.activation_mut();
            activation.normalized_linear_threshold = spec.sleep_speed / LENGTH_UNIT;
            activation.time_until_sleep = spec.sleep_after;
        }
        if kind == Kind::Kinematic {
            entity.drive = Some(spec.velocity).filter(|&v| v != Vec3::ZERO);
            entity.spin = Some(spec.angular_velocity).filter(|&v| v != Vec3::ZERO);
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
        let collider = self.collider(kind, layer, collider);
        let mut body = body.build();
        body.activation_mut().normalized_linear_threshold /= LENGTH_UNIT;
        let body = self.rapier.bodies.insert(body);
        let collider = self.attach(body, collider);
        self.entities
            .insert(id, Entity::new(body, collider, kind, scale));
        self.owners.insert(collider, id);
        self.refresh(collider);
    }

    /// Puts a collider on a body, so that Rapier never sweeps a compound that
    /// was not made `continuous`.
    ///
    /// Rapier sweeps any fast dynamic body against everything fixed, which
    /// keeps single shapes from passing through thin ground and walls. But it
    /// casts each part of a compound at all that the whole body passes, which
    /// took a fifth of a second for one chunk of a wall; [`World::hold_back`]
    /// looks after those instead. Which bodies are fast is judged by the
    /// thinnest shape they were given at the moment of attaching, so a shape
    /// that is never swept goes on first.
    fn attach(&mut self, body: RigidBodyHandle, collider: ColliderBuilder) -> ColliderHandle {
        let mut collider = collider.build();
        let unswept = self
            .rapier
            .bodies
            .get(body)
            .is_some_and(|b| b.is_dynamic() && !b.is_ccd_enabled())
            && collider.shape().as_compound().is_some();
        let shape = unswept.then(|| {
            let shape = collider.shared_shape().clone();
            collider.set_shape(UNSWEPT.clone());
            shape
        });
        let handle = self.rapier.insert_collider(collider, Some(body));
        if let Some(shape) = shape
            && let Some(collider) = self.rapier.colliders.get_mut(handle)
        {
            collider.set_shape(shape);
        }
        // Rapier adds the mass of a collider to what the body weighed, which
        // would count one that was just taken off until the next step.
        if let Some(body) = self.rapier.bodies.get_mut(body) {
            body.recompute_mass_properties_from_colliders(&self.rapier.colliders);
        }
        handle
    }

    /// What every collider of an entity of this kind and layer is given.
    fn collider(&self, kind: Kind, layer: Layer, collider: ColliderBuilder) -> ColliderBuilder {
        let mut types = ActiveCollisionTypes::default();
        if kind == Kind::Sensor {
            // So that characters and platforms are noticed too.
            types |=
                ActiveCollisionTypes::KINEMATIC_FIXED | ActiveCollisionTypes::KINEMATIC_KINEMATIC;
        }
        weightless(kind, collider)
            .sensor(kind == Kind::Sensor)
            .active_events(ActiveEvents::COLLISION_EVENTS)
            .active_collision_types(types)
            .collision_groups(self.groups(layer))
    }

    /// Adds a static body with a collider of its own for each part of a
    /// compound shape, so that parts can be taken away without building the
    /// rest again. It is one body to everything else: one id, and one begin
    /// and end of contact with whatever touches any of it.
    pub fn add_parts(&mut self, id: Id, spec: &BodySpec) -> Result<(), Error> {
        if self.entities.contains_key(&id) {
            return Err(Error::Exists(id));
        }
        shape::validate(spec)?;
        let crate::types::Shape::Compound(parts) = &spec.shape else {
            return Err(Error::Invalid("parts of a shape that is not a compound"));
        };
        if spec.body != BodyType::Static || spec.transform.scale != Vec3::ONE || parts.is_empty() {
            return Err(Error::Invalid("body of parts"));
        }
        // All built before anything is added, so that a bad part adds nothing.
        let mut colliders = Vec::with_capacity(parts.len());
        for (place, turn, part) in parts {
            if !finite(*place)
                || matches!(
                    part,
                    crate::types::Shape::Compound(_)
                        | crate::types::Shape::TriMesh { .. }
                        | crate::types::Shape::Heightfield { .. }
                )
            {
                return Err(Error::Invalid("compound part"));
            }
            let at = Vec3::new(
                spec.offset.x + place.x,
                spec.offset.y + place.y,
                spec.offset.z + place.z,
            );
            colliders.push(
                ColliderBuilder::new(shape::build(part, Vec3::ONE, false)?)
                    .position(pose(at, *turn))
                    .friction(spec.friction)
                    .restitution(spec.bounce),
            );
        }
        let position = pose(spec.transform.translation, spec.transform.rotation);
        // The parts are not attached to the body: Rapier goes over every
        // collider of a body that loses one, which for thousands of parts
        // costs tens of milliseconds a time. Free colliders are fixed too.
        let body = self
            .rapier
            .insert_body(RigidBodyBuilder::fixed().pose(position));
        let mut handles = Vec::with_capacity(colliders.len());
        for collider in colliders {
            let mut collider = self.collider(Kind::Static, spec.layer, collider).build();
            collider.set_position(position * *collider.position());
            let handle = self.rapier.insert_collider(collider, None);
            self.owners.insert(handle, id);
            self.refresh(handle);
            handles.push(Some(handle));
        }
        let first = handles
            .first()
            .copied()
            .flatten()
            .ok_or(Error::Invalid("body of parts"))?;
        self.entities
            .insert(id, Entity::new(body, first, Kind::Static, Vec3::ONE));
        if let Some(entity) = self.entities.get_mut(&id) {
            entity.parts = handles;
        }
        Ok(())
    }

    /// Takes parts away from a body made with [`World::add_parts`], named by
    /// their places in the compound it was added with. Ones already gone are
    /// passed over. Taking the last is an error: remove the body instead.
    pub fn remove_parts(&mut self, id: Id, parts: &[usize]) -> Result<(), Error> {
        let entity = self.entities.get(&id).ok_or(Error::Unknown(id))?;
        let gone: BTreeSet<usize> = parts
            .iter()
            .copied()
            .filter(|&p| entity.parts.get(p).is_some_and(Option::is_some))
            .collect();
        if parts.iter().any(|&p| p >= entity.parts.len()) {
            return Err(Error::Invalid("part"));
        }
        if gone.len() == entity.parts.iter().flatten().count() {
            return Err(Error::Invalid("the last part"));
        }
        // What touched any of them, to be told if it no longer touches.
        let mut touched = BTreeSet::new();
        for &part in &gone {
            let Some(handle) = self
                .entities
                .get_mut(&id)
                .and_then(|e| e.parts[part].take())
            else {
                continue;
            };
            touched.extend(self.neighbours(handle));
            self.wake_neighbours(handle);
            self.rapier.remove_collider(handle);
            self.owners.remove(&handle);
        }
        let entity = self.entities.get_mut(&id).ok_or(Error::Unknown(id))?;
        if !entity.parts.contains(&Some(entity.collider)) {
            entity.collider = entity
                .parts
                .iter()
                .flatten()
                .next()
                .copied()
                .ok_or(Error::Invalid("the last part"))?;
        }
        for other in touched {
            let pair = self.pair(id, other);
            if self.touching.contains_key(&pair.0) && !self.still_touching(other, id) {
                self.touching.remove(&pair.0);
                self.recheck.remove(&pair.0);
                let (a, b) = pair.0;
                self.removed.push(ContactEvent::End {
                    a,
                    b,
                    sensor: pair.1,
                });
            }
        }
        Ok(())
    }

    /// Entities with a collider in contact or overlap with this one.
    fn neighbours(&self, collider: ColliderHandle) -> Vec<Id> {
        let narrow = &self.rapier.narrow_phase;
        let touched = narrow
            .contact_pairs_with(collider)
            .filter(|pair| pair.has_any_active_contact())
            .map(|pair| (pair.collider1, pair.collider2))
            .chain(
                narrow
                    .intersection_pairs_with(collider)
                    .filter(|&(_, _, overlaps)| overlaps)
                    .map(|(a, b, _)| (a, b)),
            );
        touched
            .filter_map(|(a, b)| {
                let other = if a == collider { b } else { a };
                self.owners.get(&other).copied()
            })
            .collect()
    }

    /// Whether any collider of `one` still touches any of `other`, looked for
    /// from the side of `one`.
    fn still_touching(&self, one: Id, other: Id) -> bool {
        let Some(entity) = self.entities.get(&one) else {
            return false;
        };
        let has = |handle| self.neighbours(handle).contains(&other);
        if entity.parts.is_empty() {
            has(entity.collider)
        } else {
            entity.parts.iter().flatten().any(|&h| has(h))
        }
    }

    /// A fixed body for ground, without a collider.
    pub(crate) fn insert_ground(&mut self, id: Id) {
        let body = self.rapier.bodies.insert(RigidBodyBuilder::fixed());
        let ground = Entity::new(body, ColliderHandle::invalid(), Kind::Static, Vec3::ONE);
        self.entities.insert(id, ground);
    }

    pub(crate) fn ground_body(&self, id: Id) -> Result<RigidBodyHandle, Error> {
        let entity = self.entities.get(&id);
        entity
            .filter(|_| self.grounds.contains_key(&id))
            .map(|entity| entity.body)
            .ok_or(Error::Unknown(id))
    }

    pub(crate) fn groups(&self, layer: Layer) -> InteractionGroups {
        InteractionGroups::new(
            Group::from_bits_truncate(layer.bit()),
            Group::from_bits_truncate(self.config.layers.row(layer)),
            InteractionTestMode::And,
        )
    }

    /// Lets queries see a collider that was added or moved since the last step.
    pub(crate) fn refresh(&mut self, collider: ColliderHandle) {
        // Only this one: Rapier's own way goes over every body moved since the
        // last step, which makes adding many cost the square of their number.
        let Some(c) = self.rapier.colliders.get_mut(collider) else {
            return;
        };
        if of_triangles(c.shape()) {
            self.walls = None;
        }
        if let Some(wrt) = c.position_wrt_parent().copied()
            && let Some(body) = c.parent().and_then(|p| self.rapier.bodies.get(p))
        {
            c.set_position(*body.position() * wrt);
        }
        let aabb = c.compute_aabb();
        self.rapier
            .broad_phase
            .set_aabb(&self.rapier.integration_parameters, collider, aabb);
    }

    /// Wakes whatever rests against a collider that is about to move or vanish.
    pub(crate) fn wake_neighbours(&mut self, collider: ColliderHandle) {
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
        self.gone.insert(id);
        self.part(id);
        let tiles = self.grounds.remove(&id).unwrap_or_default();
        let mut colliders: Vec<ColliderHandle> = tiles.into_values().flatten().flatten().collect();
        if entity.parts.is_empty() {
            colliders.push(entity.collider);
        } else {
            colliders.extend(entity.parts.iter().flatten());
        }
        for &collider in &colliders {
            self.wake_neighbours(collider);
        }
        // Parts hang from no body, and go one by one.
        for &part in entity.parts.iter().flatten() {
            self.rapier.remove_collider(part);
        }
        self.rapier.remove_body(entity.body);
        for collider in colliders {
            self.owners.remove(&collider);
            self.covers.remove(&collider);
        }
        self.characters.remove(&id);
        for character in self.characters.values_mut() {
            character.lose_ground(id);
        }
        self.vehicles.remove(&id);
        self.volumes.remove(&id);
        Ok(())
    }

    /// Ends what those that are gone were touching.
    fn end_gone(&mut self) {
        if self.gone.is_empty() {
            return;
        }
        let gone = std::mem::take(&mut self.gone);
        let removed = &mut self.removed;
        for pairs in [&mut self.recheck, &mut self.touching] {
            pairs.retain(|&(a, b), &mut sensor| {
                let involved = gone.contains(&a) || gone.contains(&b);
                if involved {
                    removed.push(ContactEvent::End { a, b, sensor });
                }
                !involved
            });
        }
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
            angular_velocity: entity.spin.unwrap_or_else(|| vec3(body.angvel())),
            sleeping: body.is_sleeping(),
        })
    }

    /// The velocity of something physics can move: `None` for static bodies and
    /// sensors. For a character this is its own movement, without that of the
    /// ground it rides, so that handing it back changes nothing.
    pub fn velocity(&self, id: Id) -> Option<Vec3> {
        match self.entities.get(&id)?.kind {
            Kind::Static | Kind::Sensor => None,
            Kind::Character => {
                let dt = self.rapier.integration_parameters.dt;
                let gravity = self.config.gravity.y;
                Some(self.characters.get(&id)?.velocity(gravity, dt))
            }
            Kind::Dynamic | Kind::Kinematic => Some(self.body(id)?.velocity),
        }
    }

    /// Sets the velocity of a dynamic body, or the velocity that carries a
    /// kinematic body from now on. A character walks at the horizontal part
    /// until told otherwise, and leaves the next step at exactly the vertical
    /// part: a jump pad says it once, a ladder every step.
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
            Kind::Character => {
                if let Some(character) = self.characters.get_mut(&id) {
                    character.set_velocity(velocity);
                }
            }
            Kind::Static | Kind::Sensor => return Err(Error::Unknown(id)),
        }
        Ok(())
    }

    /// Sets [`BodySpec::sleep_speed`] and [`BodySpec::sleep_after`] of a dynamic body that can sleep.
    /// It does not wake it.
    pub fn set_sleep(&mut self, id: Id, speed: f32, after: f32) -> Result<(), Error> {
        if ![speed, after].iter().all(|x| x.is_finite() && *x >= 0.0) {
            return Err(Error::Invalid("sleep"));
        }
        let activation = self.dynamic(id)?.activation_mut();
        // Below zero is how one is told never to sleep.
        if activation.normalized_linear_threshold >= 0.0 {
            activation.normalized_linear_threshold = speed;
            activation.time_until_sleep = after;
        }
        Ok(())
    }

    /// Sets how much air brakes a dynamic body, as in [`BodySpec`]. It does not wake it.
    pub fn set_damping(&mut self, id: Id, linear: f32, angular: f32) -> Result<(), Error> {
        if ![linear, angular].iter().all(|d| d.is_finite() && *d >= 0.0) {
            return Err(Error::Invalid("damping"));
        }
        let body = self.dynamic(id)?;
        body.set_linear_damping(linear);
        body.set_angular_damping(angular);
        Ok(())
    }

    /// Sets how well tyres hold on a body, 1 as on a dry road, or by its friction again. This is by
    /// its name: it stays when the body is removed, until it is taken back.
    pub fn set_grip(&mut self, id: Id, grip: Option<f32>) -> Result<(), Error> {
        match grip {
            Some(grip) if grip.is_finite() && grip >= 0.0 => self.grips.insert(id, grip),
            Some(_) => return Err(Error::Invalid("grip")),
            None => self.grips.remove(&id),
        };
        Ok(())
    }

    /// Sets the turn rate of a dynamic body, or the rate at which a kinematic
    /// body turns about its origin from now on, in radians per second about
    /// the world axes.
    pub fn set_angular_velocity(&mut self, id: Id, velocity: Vec3) -> Result<(), Error> {
        if !finite(velocity) {
            return Err(Error::Invalid("velocity"));
        }
        if self.entity(id)?.kind == Kind::Kinematic {
            if let Some(entity) = self.entities.get_mut(&id) {
                entity.spin = Some(velocity);
            }
            return Ok(());
        }
        let body = self.dynamic(id)?;
        let locked = [
            LockedAxes::ROTATION_LOCKED_X,
            LockedAxes::ROTATION_LOCKED_Y,
            LockedAxes::ROTATION_LOCKED_Z,
        ]
        .map(|axis| body.locked_axes().contains(axis));
        body.set_angvel(unlocked(velocity, locked), true);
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

    /// The same at some point of the world, which also turns the body.
    pub fn apply_impulse_at(&mut self, id: Id, impulse: Vec3, at: Vec3) -> Result<(), Error> {
        if !finite(impulse) || !finite(at) {
            return Err(Error::Invalid("impulse"));
        }
        let body = self.dynamic(id)?;
        body.apply_impulse_at_point(vector(impulse), vector(at), true);
        Ok(())
    }

    /// Turns a dynamic body about its centre of mass, in newton metre seconds.
    pub fn apply_turn(&mut self, id: Id, impulse: Vec3) -> Result<(), Error> {
        if !finite(impulse) {
            return Err(Error::Invalid("impulse"));
        }
        let body = self.dynamic(id)?;
        body.apply_torque_impulse(vector(impulse), true);
        Ok(())
    }

    /// Pushes a dynamic body all through the next step, in newtons, as gravity does. Without a point
    /// of the world it is at the centre of mass.
    pub fn add_force(&mut self, id: Id, force: Vec3, at: Option<Vec3>) -> Result<(), Error> {
        if !finite(force) || at.is_some_and(|at| !finite(at)) {
            return Err(Error::Invalid("force"));
        }
        let body = self.dynamic(id)?;
        match at {
            Some(at) => body.add_force_at_point(vector(force), vector(at), true),
            None => body.add_force(vector(force), true),
        }
        self.forced.insert(id);
        Ok(())
    }

    /// Turns a dynamic body about its centre of mass all through the next step, in newton metres.
    pub fn add_torque(&mut self, id: Id, torque: Vec3) -> Result<(), Error> {
        if !finite(torque) {
            return Err(Error::Invalid("force"));
        }
        self.dynamic(id)?.add_torque(vector(torque), true);
        self.forced.insert(id);
        Ok(())
    }

    /// Forces last for one step.
    fn end_forces(&mut self) {
        for id in std::mem::take(&mut self.forced) {
            let body = self.entities.get(&id).map(|entity| entity.body);
            if let Some(body) = body.and_then(|body| self.rapier.bodies.get_mut(body)) {
                body.reset_forces(false);
                body.reset_torques(false);
            }
        }
    }

    /// Kilograms of a dynamic body.
    pub fn mass(&self, id: Id) -> Option<f32> {
        let entity = self.entities.get(&id).filter(|e| e.kind == Kind::Dynamic)?;
        self.rapier.bodies.get(entity.body).map(RigidBody::mass)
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
        let body = entity.body;
        let entity_has_parts = !entity.parts.is_empty();
        let colliders: Vec<ColliderHandle> = if entity.parts.is_empty() {
            vec![entity.collider]
        } else {
            entity.parts.iter().flatten().copied().collect()
        };
        for &collider in &colliders {
            self.wake_neighbours(collider);
        }
        let to = pose(position, turn);
        let mut moved = None;
        if let Some(body) = self.rapier.bodies.get_mut(body) {
            moved = Some(to * body.position().inverse());
            body.set_position(to, true);
        }
        // Parts hang from no body, and are carried by hand.
        if let Some(moved) = moved
            && entity_has_parts
        {
            for &collider in &colliders {
                if let Some(c) = self.rapier.colliders.get_mut(collider) {
                    c.set_position(moved * *c.position());
                }
            }
        }
        if let Some(character) = self.characters.get_mut(&id) {
            character.land_afresh();
        }
        for collider in colliders {
            self.refresh(collider);
        }
        Ok(())
    }

    /// Forbids or allows a dynamic body to turn about each world axis. A turn
    /// under way about a locked axis stops.
    pub fn set_rotation_lock(&mut self, id: Id, locked: [bool; 3]) -> Result<(), Error> {
        let body = self.dynamic(id)?;
        let [x, y, z] = locked;
        body.set_enabled_rotations(!x, !y, !z, true);
        let spin = vec3(body.angvel());
        body.set_angvel(unlocked(spin, locked), true);
        Ok(())
    }

    /// Resizes what was added, to `scale` times its original size. The mass
    /// stays, joints keep their anchors and a character keeps its feet where
    /// they are.
    pub fn set_scale(&mut self, id: Id, scale: Vec3) -> Result<(), Error> {
        if !finite(scale) || scale.x == 0.0 || scale.y == 0.0 || scale.z == 0.0 {
            return Err(Error::Invalid("scale"));
        }
        let entity = self.entities.get(&id).ok_or(Error::Unknown(id))?;
        if entity.weighed {
            return Err(Error::Invalid("scale of a body with a mass frame"));
        }
        if !entity.parts.is_empty() {
            return Err(Error::Invalid("scale of a body of parts"));
        }
        let (body, collider, kind) = (entity.body, entity.collider, entity.kind);
        let centre = entity.centre;
        let (geometry, offset, lift) = match &entity.source {
            Some((source, offset)) => {
                let geometry = shape::build(source, scale, kind != Kind::Dynamic)?;
                let offset = Vec3::new(offset.x * scale.x, offset.y * scale.y, offset.z * scale.z);
                (geometry, offset, 0.0)
            }
            None => {
                let character = self.characters.get_mut(&id).ok_or(Error::Unknown(id))?;
                let lift = character.scale(scale);
                let (capsule, offset) = character.geometry();
                (SharedShape::new(capsule), offset, lift)
            }
        };
        // A new collider, because Rapier goes on using the old contact points
        // of one whose shape changes while nothing moves.
        let old = self
            .rapier
            .colliders
            .get(collider)
            .ok_or(Error::Unknown(id))?;
        let mut replacement = weightless(kind, ColliderBuilder::new(geometry))
            .translation(vector(offset))
            .friction(old.friction())
            .restitution(old.restitution())
            .sensor(old.is_sensor())
            .collision_groups(old.collision_groups())
            .active_events(old.active_events())
            .active_collision_types(old.active_collision_types());
        if kind == Kind::Dynamic {
            let centre = centre.map(|centre| {
                let scaled = Vec3::new(centre.x * scale.x, centre.y * scale.y, centre.z * scale.z);
                vector(scaled) - vector(offset)
            });
            replacement = weigh(replacement, old.mass(), centre);
        }
        self.wake_neighbours(collider);
        if lift != 0.0
            && let Some(body) = self.rapier.bodies.get_mut(body)
        {
            let mut position = *body.position();
            position.translation.y += lift;
            body.set_position(position, true);
        }
        self.rapier.remove_collider(collider);
        let replacement = self.attach(body, replacement);
        self.rapier.wake_up(body, true);
        self.owners.remove(&collider);
        self.owners.insert(replacement, id);
        if let Some(entity) = self.entities.get_mut(&id) {
            entity.collider = replacement;
            entity.scale = scale;
        }
        // What the old collider touched is compared with what the new one does
        // in the next step.
        let characters = &self.characters;
        let recheck = &mut self.recheck;
        self.touching.retain(|&(a, b), &mut sensor| {
            let theirs = a == id || b == id;
            let by_distance =
                !sensor && (characters.contains_key(&a) || characters.contains_key(&b));
            if theirs && !by_distance {
                recheck.insert((a, b), sensor);
            }
            !theirs || by_distance
        });
        self.refresh(replacement);
        Ok(())
    }

    /// Advances by `dt` seconds. Use the same `dt` every step.
    pub fn step(&mut self, dt: f32) -> Result<(), Error> {
        if !(dt.is_finite() && dt > 0.0) {
            return Err(Error::Invalid("time step"));
        }
        self.end_gone();
        self.events = std::mem::take(&mut self.removed);
        self.rapier.integration_parameters.dt = dt;
        self.move_kinematics(dt);
        let characters = profiler::open!("characters");
        self.step_characters(dt);
        characters.end();
        self.step_vehicles(dt);
        self.note_motion();

        let (collisions, received) = mpsc::channel();
        let (forces, _) = mpsc::channel();
        let (tears, _) = mpsc::channel();
        let collector = ChannelEventCollector::new(collisions, forces, tears);
        let solve = profiler::open!("bodies");
        // Rapier works on the threads of whichever pool it is called from.
        let (rapier, touches) = (&mut self.rapier, Touches(&self.covers));
        (self.config.pool).run(|| rapier.step_with_events(&touches, &collector));
        solve.end();
        drop(collector);
        self.end_forces();
        let mut begun = Vec::new();
        for event in received.try_iter() {
            match event {
                CollisionEvent::Started(a, b, _) => self.began(a, b, &mut begun),
                CollisionEvent::Stopped(a, b, _) => self.ended(a, b),
            }
        }
        self.measure(&begun);
        self.hold_back();
        for ((a, b), sensor) in std::mem::take(&mut self.recheck) {
            self.events.push(ContactEvent::End { a, b, sensor });
        }
        self.character_contacts();
        self.break_joints();
        // Threads may report pairs in any order; each pair's own events keep
        // theirs.
        self.events.sort_by_key(ContactEvent::pair);
        Ok(())
    }

    /// Stops bodies that crossed fixed things in the last step by putting each
    /// back along its way, keeping its velocity, so the contacts of the next
    /// step stop it and report the blow.
    ///
    /// Ground and walls made of triangles have no inside to push a body out of,
    /// so the middle of no body may cross one, however slowly: rubble squeezed
    /// under something heavy sinks too gently for any sweep. A heightfield
    /// holds only what goes down through it, so that what is under the ground
    /// can come out. A compound that is not swept also has the middle of every
    /// part kept from crossing anything fixed.
    fn hold_back(&mut self) {
        // Nothing awake has crossed anything.
        if self.rapier.islands.active_bodies().next().is_none() {
            return;
        }
        let walls = self.walls.take().unwrap_or_else(|| self.find_walls());
        let awake: Vec<(RigidBodyHandle, &RigidBody)> = self
            .rapier
            .bodies
            .iter()
            .filter(|(_, body)| body.is_dynamic() && !body.is_sleeping())
            .collect();
        let moves = spread(&self.config.pool, &awake, |&(handle, body)| {
            let &own = body.colliders().first()?;
            let collider = self.rapier.colliders.get(own)?;
            let before = self.before.get(handle.into_raw_parts().0 as usize)?;
            let mut reach = 1.0_f32;
            // How far along its way a body may go that meets something at `met`.
            let short_of = |met: f32, travel: f32| (met - 0.01).max(0.0) / travel;

            let (from, to) = (before.centre, body.center_of_mass());
            let travel = (to - from).length();
            if travel > 0.0 {
                let path = Aabb::new(from.min(to), from.max(to));
                let ray = Ray::new(from, (to - from) / travel);
                for near in walls.tree.intersect_aabb(&path) {
                    // One that has gone is still in the tree.
                    let handle = walls.colliders[near as usize];
                    let Some(surface) = self.rapier.colliders.get(handle) else {
                        continue;
                    };
                    let groups = collider.collision_groups();
                    if !groups.test(surface.collision_groups())
                        || (surface.shape().as_heightfield().is_some()
                            && ray.dir.dot(surface.rotation() * Vector::Y) > 0.0)
                    {
                        continue;
                    }
                    let met = surface
                        .shape()
                        .cast_ray(surface.position(), &ray, travel, true);
                    if let Some(met) = met
                        && met > 0.0
                    {
                        reach = reach.min(short_of(met, travel));
                    }
                }
            }

            let (was, now) = (before.position, *body.position());
            if !body.is_ccd_enabled()
                && let Some(compound) = collider.shape().as_compound()
            {
                let far = 0.5 * collider.shape().ccd_thickness();
                let local = collider.position_wrt_parent().copied().unwrap_or_default();
                let filter = rapier3d::prelude::QueryFilter::only_fixed()
                    .exclude_sensors()
                    .groups(collider.collision_groups());
                let pipeline = self.rapier.query_pipeline_with_filter(filter);
                for (place, part) in compound.shapes() {
                    let middle = local * (*place * part.compute_local_aabb().center());
                    let (from, to) = (was * middle, now * middle);
                    let travel = (to - from).length();
                    if travel <= far {
                        continue;
                    }
                    let ray = Ray::new(from, (to - from) / travel);
                    // A ray from inside a solid meets it at once: nothing to keep.
                    if let Some((_, met)) = pipeline.cast_ray(&ray, travel, true)
                        && met > 0.0
                    {
                        reach = reach.min(short_of(met, travel));
                    }
                }
            }

            (reach < 1.0).then(|| {
                let centre = was.inverse() * before.centre;
                let turn = was.rotation.slerp(now.rotation, reach);
                let middle = before.centre.lerp(body.center_of_mass(), reach);
                (handle, own, Pose::from_parts(middle - turn * centre, turn))
            })
        });
        self.walls = Some(walls);
        for (handle, collider, to) in moves.into_iter().flatten() {
            if let Some(body) = self.rapier.bodies.get_mut(handle) {
                body.set_position(to, true);
            }
            self.refresh(collider);
        }
    }

    fn find_walls(&self) -> Walls {
        let fixed = |c: &Collider| {
            let body = c.parent().and_then(|body| self.rapier.bodies.get(body));
            body.is_none_or(RigidBody::is_fixed)
        };
        let found = self
            .rapier
            .colliders
            .iter()
            .filter(|(_, c)| of_triangles(c.shape()) && !c.is_sensor() && fixed(c));
        let (colliders, bounds): (Vec<ColliderHandle>, Vec<Aabb>) =
            found.map(|(handle, c)| (handle, c.compute_aabb())).unzip();
        // A level's ground can be hundreds of tiles: too many to try each on
        // every body.
        let tree = Bvh::from_leaves(BvhBuildStrategy::Binned, &bounds);
        Walls { colliders, tree }
    }

    fn note_motion(&mut self) {
        self.before.fill(Moving::default());
        for (handle, body) in self.rapier.bodies.iter() {
            if body.is_fixed() {
                continue;
            }
            let index = handle.into_raw_parts().0 as usize;
            if index >= self.before.len() {
                self.before.resize(index + 1, Moving::default());
            }
            self.before[index] = Moving {
                position: *body.position(),
                velocity: body.linvel(),
                spin: body.angvel(),
                centre: body.center_of_mass(),
            };
        }
    }

    /// How a collider's body moved at `point` before the step.
    pub(crate) fn moved_at(&self, collider: ColliderHandle, point: Vector) -> Vector {
        self.rapier
            .colliders
            .get(collider)
            .and_then(|c| c.parent())
            .and_then(|body| self.before.get(body.into_raw_parts().0 as usize))
            .map_or(Vector::ZERO, |m| m.at(point))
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
            } else if entity.drive.is_some() || entity.spin.is_some() {
                let mut next = *body.position();
                next.translation += vector(entity.drive.unwrap_or(Vec3::ZERO)) * dt;
                if let Some(spin) = entity.spin {
                    let turn = Rotation::from_scaled_axis(vector(spin) * dt);
                    next.rotation = (turn * next.rotation).normalize();
                }
                body.set_next_kinematic_position(next);
            }
        }
    }

    /// The two entities of a pair in the order events report them, and whether
    /// the first is a sensor.
    fn key(&self, a: ColliderHandle, b: ColliderHandle) -> Option<((Id, Id), bool)> {
        Some(self.pair(*self.owners.get(&a)?, *self.owners.get(&b)?))
    }

    fn pair(&self, a: Id, b: Id) -> ((Id, Id), bool) {
        let (low, high) = (a.min(b), a.max(b));
        let sensor = |id| {
            self.entities
                .get(&id)
                .is_some_and(|e| e.kind == Kind::Sensor)
        };
        match (sensor(low), sensor(high)) {
            (false, true) => ((high, low), true),
            (first, _) => ((low, high), first),
        }
    }

    pub(crate) fn of_a_character(&self, (a, b): (Id, Id)) -> bool {
        self.characters.contains_key(&a) || self.characters.contains_key(&b)
    }

    /// Two that touched are looked at again in the next step. What they touched with is gone.
    pub(crate) fn look_again(&mut self, (a, b): (Id, Id)) {
        let pair = (a.min(b), a.max(b));
        // Characters find out by their distance.
        if !self.of_a_character(pair)
            && let Some(sensor) = self.touching.remove(&pair)
        {
            self.recheck.insert(pair, sensor);
        }
    }

    /// Says that two began to touch. How they met is left for `measure`, which
    /// finds `begun` filled in for every two that are not a sensor's.
    fn began(&mut self, first: ColliderHandle, second: ColliderHandle, begun: &mut Vec<Begun>) {
        let Some((pair, sensor)) = self.key(first, second) else {
            return;
        };
        if !sensor && self.of_a_character(pair) {
            return;
        }
        if self.touching.insert(pair, sensor).is_some() || self.recheck.remove(&pair).is_some() {
            return;
        }
        let (a, b) = pair;
        if !sensor {
            begun.push(Begun {
                event: self.events.len(),
                pair,
                first,
                second,
            });
        }
        self.events.push(ContactEvent::Begin {
            a,
            b,
            sensor,
            point: Vec3::ZERO,
            normal: Vec3::ZERO,
            impulse: 0.0,
            closing: 0.0,
        });
    }

    /// How each two that began to touch met. A heap that comes down begins
    /// thousands of contacts in one step, and each is looked up by itself.
    fn measure(&mut self, begun: &[Begun]) {
        let met = spread(&self.config.pool, begun, |two| {
            self.contact(two.pair, two.first, two.second)
        });
        for (two, met) in begun.iter().zip(met) {
            if let ContactEvent::Begin {
                point,
                normal,
                impulse,
                closing,
                ..
            } = &mut self.events[two.event]
            {
                (*point, *normal, *impulse, *closing) = met;
            }
        }
    }

    /// Point in the middle of the push, normal from `a`, impulse and closing
    /// speed of the contact between `a` and `b`, which `first` and `second` are
    /// colliders of. For a body of parts it is everything between the two, at
    /// the deepest point.
    fn contact(
        &self,
        (a, b): (Id, Id),
        first: ColliderHandle,
        second: ColliderHandle,
    ) -> (Vec3, Vec3, f32, f32) {
        let none = (Vec3::ZERO, Vec3::ZERO, 0.0, 0.0);
        let parts_of = |id| self.entities.get(&id).map(|e| &e.parts);
        let (Some(of_a), Some(of_b)) = (parts_of(a), parts_of(b)) else {
            return none;
        };
        if of_a.is_empty() && of_b.is_empty() {
            let pair = self.rapier.narrow_phase.contact_pair(first, second);
            return pair
                .and_then(|pair| self.pair_contact(a, pair))
                .map_or(none, |(_, contact)| contact);
        }
        // Looked for from the side that has one collider.
        let (one, other) = if of_a.is_empty() { (a, b) } else { (b, a) };
        let Some(entity) = self.entities.get(&one) else {
            return none;
        };
        let mut all = none;
        let mut deepest = f32::INFINITY;
        let colliders = entity.parts.iter().flatten().copied();
        let single = entity.parts.is_empty().then_some(entity.collider);
        for collider in colliders.chain(single) {
            for pair in self.rapier.narrow_phase.contact_pairs_with(collider) {
                let far = if pair.collider1 == collider {
                    pair.collider2
                } else {
                    pair.collider1
                };
                if self.owners.get(&far) != Some(&other) {
                    continue;
                }
                let Some((distance, (point, normal, impulse, closing))) =
                    self.pair_contact(a, pair)
                else {
                    continue;
                };
                all.2 += impulse;
                all.3 = all.3.max(closing);
                if distance < deepest {
                    deepest = distance;
                    (all.0, all.1) = (point, normal);
                }
            }
        }
        all
    }

    /// The same for one pair of colliders, with how far apart they are at their
    /// deepest.
    fn pair_contact(&self, a: Id, pair: &ContactPair) -> Option<(f32, (Vec3, Vec3, f32, f32))> {
        let (manifold, contact) = pair.find_deepest_contact()?;
        let place = |collider, sub: Option<&Pose>, local| {
            let at = self.rapier.colliders.get(collider)?.position();
            Some(match sub {
                Some(sub) => at * (*sub * local),
                None => at * local,
            })
        };
        // A box that lands flat hits with the middle of its face, not with
        // the first of its corners.
        let hits = manifold.points.iter().filter(|p| p.data.impulse > 0.0);
        let total: f32 = hits.clone().map(|p| p.data.impulse).sum();
        let (mut in_first, mut in_second) = (contact.local_p1, contact.local_p2);
        if total > 0.0 {
            (in_first, in_second) = (Vector::ZERO, Vector::ZERO);
            for hit in hits {
                in_first += hit.local_p1 * (hit.data.impulse / total);
                in_second += hit.local_p2 * (hit.data.impulse / total);
            }
        }
        let p1 = place(pair.collider1, manifold.subshape_pos1(), in_first)?;
        let p2 = place(pair.collider2, manifold.subshape_pos2(), in_second)?;
        let at = (p1 + p2) * 0.5;
        // Rapier's normal is from its first collider towards its second.
        let towards = manifold.data.normal;
        let closing = (self.moved_at(pair.collider1, at) - self.moved_at(pair.collider2, at))
            .dot(towards)
            .max(0.0);
        let mut normal = vec3(towards);
        if self.owners.get(&pair.collider1) != Some(&a) {
            normal = Vec3::new(-normal.x, -normal.y, -normal.z);
        }
        let impulse = pair.total_impulse_magnitude();
        Some((contact.dist, (vec3(at), normal, impulse, closing)))
    }

    fn ended(&mut self, first: ColliderHandle, second: ColliderHandle) {
        let Some((pair, sensor)) = self.key(first, second) else {
            return;
        };
        if !sensor && self.of_a_character(pair) {
            return;
        }
        let other_tile = |ground: ColliderHandle, other| {
            let id = self.owners.get(&ground);
            id.is_some_and(|id| self.touches_ground(*id, other, ground))
        };
        let in_parts = |id| self.entities.get(&id).is_some_and(|e| !e.parts.is_empty());
        let (a, b) = pair;
        // Looked for from the other side, which has the fewer colliders.
        if other_tile(first, second)
            || other_tile(second, first)
            || in_parts(a) && self.still_touching(b, a)
            || in_parts(b) && self.still_touching(a, b)
        {
            return;
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{QueryFilter, Shape};

    /// The mass itself is of no use to anybody, but adding it up made every step slow in which
    /// meshes came into the world.
    #[test]
    fn nobody_weighs_what_never_moves() {
        let mut world = World::new(Config::default()).unwrap();
        let shape = Shape::Box(Vec3::new(1.0, 1.0, 1.0));
        let bodies = [
            (BodyType::Static, 0.0),
            (BodyType::Sensor, 0.0),
            (BodyType::Dynamic { mass: 3.0 }, 3.0),
        ];
        for (id, (body, _)) in (0..).zip(bodies) {
            let at = Vec3::new(id as f32 * 9.0, 0.0, 0.0);
            let spec = BodySpec::new(shape.clone(), body, at);
            world.add(id, &spec).unwrap();
        }
        for round in 0..2 {
            world.step(1.0 / 60.0).unwrap();
            for (id, (_, mass)) in (0..).zip(bodies) {
                let body = world.rapier.bodies.get(world.entities[&id].body).unwrap();
                assert!((body.mass() - mass).abs() < 1e-3, "{id} in round {round}");
            }
            for id in 0..3 {
                world.set_scale(id, Vec3::new(2.0, 2.0, 2.0)).unwrap();
            }
        }
        // They are there all the same.
        let hit = world.raycast(
            Vec3::new(0.0, 5.0, 0.0),
            Vec3::new(0.0, -1.0, 0.0),
            10.0,
            &QueryFilter::default(),
        );
        assert_eq!(hit.map(|hit| hit.id), Some(0));
        assert!(world.set_transform(0, Vec3::ZERO, Quat::IDENTITY).is_ok());
    }
}
