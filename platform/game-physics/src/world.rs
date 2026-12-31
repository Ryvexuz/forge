//! Bodies, stepping and contact events.
//!
//! Everything that affects the simulation is walked in id order, never in hash
//! order, so that results repeat.
//!
//! What physics moves is one body of the engine, with a collider for each part
//! of its shape. Everything else has a body for each part instead, because then
//! a box stays a box and thousands of parts can come and go one by one; where
//! such an entity is, is written down here and not asked of its bodies.

use crate::character::Character;
use crate::cover::Covers;
use crate::joint::Joint;
use crate::shape::{self, Built, Part, finite, pose};
use crate::types::*;
use crate::vehicle::Vehicle;
use crate::water::Volume;
use bodies::body::{Body, BodyId, Kind as Moves, flag};
use bodies::collider::{Filter, Material};
use bodies::events::{Blow, Event, Pair};
use bodies::math::{Mat3, Pose, outside, quat_from_axis_angle, unit};
use bodies::shape::{Mass, Shape as Solid};
use bodies::tuning::{MOST_GIVEN, STEPS};
use bodies::world::{NewBody, NewCollider, Weight};
use foundation::quat::Quat;
use foundation::transform::Transform;
use foundation::vec::Vec3;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Static,
    Dynamic,
    Kinematic,
    Sensor,
    Character,
}

pub(crate) struct Entity {
    /// Its body in the engine, or one of them.
    pub(crate) body: BodyId,
    pub(crate) kind: Kind,
    /// Where it is, unless it is dynamic: that only its body knows.
    place: Pose,
    /// Where it will be after this step, if it goes anywhere.
    next: Option<Pose>,
    /// Where `body` is in the entity.
    shift: Pose,
    /// For one that has several bodies, each of them and where it is, until it is taken away.
    parts: Vec<Option<(BodyId, Pose)>>,
    /// A body without a shape that goes along with the entity, for joints to hold on to.
    pub(crate) anchor: Option<BodyId>,
    scale: Vec3,
    /// The shape and offset as given, for scaling again. Characters keep
    /// their own, and bodies made of parts have none.
    source: Option<(crate::types::Shape, Vec3)>,
    /// Kilograms of a dynamic body.
    mass: f32,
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
    /// All its bodies, with where they are in it. Ground has its own list of tiles.
    pub(crate) fn bodies(&self) -> impl Iterator<Item = (BodyId, Pose)> + '_ {
        let single = self.parts.is_empty().then_some((self.body, self.shift));
        single
            .into_iter()
            .chain(self.parts.iter().flatten().copied())
    }

    /// Whether joints can hold on to its body itself.
    pub(crate) fn is_its_body(&self) -> bool {
        self.parts.is_empty() && self.shift == Pose::IDENTITY
    }

    /// How far this step will carry a point of it.
    pub(crate) fn travel(&self, point: Vec3) -> Vec3 {
        self.next.map_or(Vec3::ZERO, |next| {
            next.point(self.place.point_in(point)) - point
        })
    }

    /// At the edge of the world it stays: the engine takes no place beyond, and one lost lift would
    /// stop everybody.
    pub(crate) fn go(&mut self, mut to: Pose) {
        let far = to.at.length();
        if far > EDGE {
            to.at *= EDGE / far;
        }
        self.next = Some(to).filter(|to| *to != self.place);
    }
}

/// So many metres from the middle whoever moves by itself stops, with room for its parts.
const EDGE: f32 = 0.99 * MOST_GIVEN;

/// Two entities that touch.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Touching {
    /// The first is a sensor.
    pub sensor: bool,
    /// How many pairs of their colliders do.
    pub pairs: u32,
}

/// What a step tells of two entities, of which each can have many colliders.
#[derive(Default)]
struct Met {
    sensor: bool,
    began: u32,
    ended: u32,
    blow: Blow,
    /// The impulse of the pair of colliders that hit hardest.
    hardest: f32,
}

/// How colliders behave, whatever their shape.
#[derive(Clone, Copy)]
pub(crate) struct Look {
    pub material: Material,
    pub filter: Filter,
    pub sensor: bool,
}

impl Look {
    pub fn on(self, shape: Solid, weight: Weight) -> NewCollider {
        NewCollider {
            weight,
            material: self.material,
            filter: self.filter,
            sensor: self.sensor,
            ..NewCollider::new(shape)
        }
    }
}

pub(crate) fn material(friction: f32, bounce: f32) -> Material {
    Material {
        friction,
        bounce,
        ..Material::default()
    }
}

/// How a body moves at some point of the world.
pub(crate) fn velocity_at(body: &Body, point: Vec3) -> Vec3 {
    body.velocity + body.spin.cross(point - body.centre)
}

/// Somewhere that a body can be.
fn placed(position: Vec3, turn: Quat) -> Result<Pose, Error> {
    let turns = turn.is_finite() && turn.norm_sq() > 1e-12;
    if !finite(position) || !turns {
        return Err(Error::Invalid("transform"));
    }
    Ok(pose(position, turn))
}

/// A turn rate without its parts about locked axes.
fn unlocked(spin: Vec3, locked: [bool; 3]) -> Vec3 {
    let [x, y, z] = locked.map(|locked| if locked { 0.0 } else { 1.0 });
    spin * Vec3::new(x, y, z)
}

/// Bits of [`NewBody::locked`] for axes that nothing moves along or turns about.
fn locks(moves: [bool; 3], turns: [bool; 3]) -> u32 {
    let all = moves.into_iter().chain(turns).enumerate();
    all.fold(0, |bits, (i, locked)| bits | u32::from(locked) << i)
}

/// The mass of a dynamic body.
struct Heft {
    mass: f32,
    /// Where its middle is in the body, if not where the shape says.
    centre: Option<Vec3>,
    frame: Option<MassFrame>,
}

impl Heft {
    /// The colliders of a dynamic body: its parts in its own space, weighing this together.
    fn onto(&self, built: &Built, offset: Vec3, look: Look) -> Result<Vec<NewCollider>, Error> {
        let mass = self.mass;
        let exact = match (self.frame, self.centre) {
            (Some(frame), _) => Some(Mass {
                mass,
                centre: frame.centre,
                inertia: outside(unit(frame.axes), &Mat3::from_diagonal(frame.moments)),
            }),
            (None, Some(centre)) => {
                let own = built.weigh();
                let cols = own.inertia.cols.map(|col| col * (mass / own.mass));
                Some(Mass {
                    mass,
                    centre,
                    inertia: Mat3 { cols },
                })
            }
            (None, None) => None,
        };
        let offset = Pose::new(offset, Quat::IDENTITY);
        let shared = match (exact, &*built.0) {
            (None, [_]) => Weight::Mass(mass),
            (None, _) => Weight::Density(mass / built.weigh().mass),
            // All of it is given to the first.
            (Some(_), _) => Weight::Mass(0.0),
        };
        let parts = built.0.iter().enumerate();
        let colliders = parts.map(|(i, part)| {
            let shape = shape::moved(&part.solid, &offset.then(&part.pose))?;
            let weight = exact.filter(|_| i == 0).map_or(shared, Weight::Exact);
            Ok(look.on(shape, weight))
        });
        colliders.collect()
    }
}

/// A simulated world.
pub struct World {
    pub(crate) config: Config,
    pub(crate) engine: bodies::world::World,
    pub(crate) entities: BTreeMap<Id, Entity>,
    /// Those that the game moves, without characters.
    kinematics: BTreeSet<Id>,
    /// The tiles of ground that comes in tiles: what they are of, and what stands on them.
    pub(crate) grounds: BTreeMap<Id, BTreeMap<[u32; 2], [Option<BodyId>; 2]>>,
    pub(crate) covers: Covers,
    /// How well tyres hold on what is not ground, where that is not by its friction.
    pub(crate) grips: HashMap<Id, f32>,
    pub(crate) characters: BTreeMap<Id, Character>,
    pub(crate) vehicles: BTreeMap<Id, Vehicle>,
    pub(crate) joints: BTreeMap<u64, Joint>,
    pub(crate) next_joint: u64,
    pub(crate) broken_joints: Vec<BrokenJoint>,
    /// Pairs now in contact, keyed as their events report them.
    pub(crate) touching: BTreeMap<(Id, Id), Touching>,
    /// Those of `touching` that characters found by their distance in the last
    /// step, so as not to look through all for them.
    pub(crate) by_distance: Vec<(Id, Id)>,
    /// Removed since the last step. What they touched is still in `touching`,
    /// which is looked through once for all of them.
    pub(crate) gone: BTreeSet<Id>,
    /// Of what has been in water.
    pub(crate) volumes: BTreeMap<Id, Arc<Volume>>,
    /// Seconds of the last step.
    dt: f32,
    pub(crate) events: Vec<ContactEvent>,
}

impl World {
    pub fn new(config: Config) -> Result<Self, Error> {
        let substeps = u32::try_from(config.solver_iterations);
        let engine = bodies::world::Config {
            gravity: config.gravity,
            pool: config.pool.clone(),
            substeps: substeps.map_err(|_| Error::Invalid("solver iterations"))?,
            room: config.room,
            ..bodies::world::Config::default()
        };
        Ok(Self {
            engine: bodies::world::World::new(engine)?,
            config,
            entities: BTreeMap::new(),
            kinematics: BTreeSet::new(),
            grounds: BTreeMap::new(),
            covers: Covers::new(),
            grips: HashMap::new(),
            characters: BTreeMap::new(),
            vehicles: BTreeMap::new(),
            joints: BTreeMap::new(),
            next_joint: 0,
            broken_joints: Vec::new(),
            touching: BTreeMap::new(),
            by_distance: Vec::new(),
            gone: BTreeSet::new(),
            volumes: BTreeMap::new(),
            dt: 1.0 / 60.0,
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
        let scale = spec.transform.scale;
        let place = placed(spec.transform.translation, spec.transform.rotation)?;
        let offset = spec.offset * scale;
        let kind = match spec.body {
            BodyType::Static => Kind::Static,
            BodyType::Sensor => Kind::Sensor,
            BodyType::Kinematic => Kind::Kinematic,
            BodyType::Dynamic { .. } => Kind::Dynamic,
        };
        let built = shape::build(&spec.shape, scale, kind != Kind::Dynamic)?;
        let look = Look {
            material: material(spec.friction, spec.bounce),
            filter: self.filter(spec.layer),
            sensor: kind == Kind::Sensor,
        };
        if let BodyType::Dynamic { mass } = spec.body {
            let heft = Heft {
                mass,
                centre: spec.centre.map(|centre| centre * scale),
                frame: spec.mass_frame,
            };
            let colliders = heft.onto(&built, offset, look)?;
            let body = self.engine.add_body(&NewBody {
                kind: Moves::Dynamic,
                pose: place,
                velocity: spec.velocity,
                spin: unlocked(spec.angular_velocity, spec.locked_rotation),
                gravity_scale: spec.gravity_scale,
                linear_damping: spec.linear_damping,
                angular_damping: spec.angular_damping,
                locked: locks(spec.locked_translation, spec.locked_rotation),
                may_sleep: spec.can_sleep,
                sleep_speed: spec.sleep_speed,
                sleep_after: spec.sleep_after,
                bullet: spec.continuous,
                user: id,
            })?;
            if let Err(error) = self.engine.add_colliders(body, &colliders) {
                self.engine.remove_body(body)?;
                return Err(error.into());
            }
            self.enter(id, kind, place, vec![(body, Pose::IDENTITY)]);
        } else {
            let offset = Pose::new(offset, Quat::IDENTITY);
            self.stand(id, kind, place, offset, &built.0, look)?;
        }
        let entity = self.entities.get_mut(&id).ok_or(Error::Unknown(id))?;
        entity.scale = scale;
        entity.source = Some((spec.shape.clone(), spec.offset));
        entity.weighed = spec.mass_frame.is_some();
        entity.centre = spec.centre;
        match spec.body {
            BodyType::Dynamic { mass } => entity.mass = mass,
            BodyType::Kinematic => {
                entity.drive = Some(spec.velocity).filter(|&v| v != Vec3::ZERO);
                entity.spin = Some(spec.angular_velocity).filter(|&v| v != Vec3::ZERO);
            }
            BodyType::Static | BodyType::Sensor => {}
        }
        Ok(())
    }

    /// Adds an entity that no force moves, with a body for each of its parts.
    pub(crate) fn stand(
        &mut self,
        id: Id,
        kind: Kind,
        place: Pose,
        offset: Pose,
        parts: &[Part],
        look: Look,
    ) -> Result<(), Error> {
        let mut bodies = Vec::with_capacity(parts.len());
        for part in parts {
            let shift = offset.then(&part.pose);
            let collider = look.on(part.solid.clone(), Weight::Density(0.0));
            let body = self.stands(id, kind, place.then(&shift))?;
            bodies.push((body, shift));
            if let Err(error) = self.engine.add_collider(body, &collider) {
                for (body, _) in bodies {
                    self.engine.remove_body(body)?;
                }
                return Err(error.into());
            }
        }
        self.enter(id, kind, place, bodies);
        Ok(())
    }

    /// A body for something that no force moves, still without a shape.
    pub(crate) fn stands(&mut self, id: Id, kind: Kind, pose: Pose) -> Result<BodyId, Error> {
        let moves = match kind {
            Kind::Kinematic | Kind::Character => Moves::Kinematic,
            Kind::Dynamic => Moves::Dynamic,
            Kind::Static | Kind::Sensor => Moves::Static,
        };
        let body = NewBody {
            kind: moves,
            pose,
            user: id,
            ..NewBody::default()
        };
        Ok(self.engine.add_body(&body)?)
    }

    /// Writes down an entity whose bodies are in the engine.
    pub(crate) fn enter(&mut self, id: Id, kind: Kind, place: Pose, bodies: Vec<(BodyId, Pose)>) {
        let (body, shift) = bodies[0];
        let parts = if bodies.len() > 1 {
            bodies.into_iter().map(Some).collect()
        } else {
            Vec::new()
        };
        let entity = Entity {
            body,
            kind,
            place,
            next: None,
            shift,
            parts,
            anchor: None,
            scale: Vec3::ONE,
            source: None,
            mass: 0.0,
            weighed: false,
            centre: None,
            target: None,
            drive: None,
            spin: None,
        };
        self.entities.insert(id, entity);
        if kind == Kind::Kinematic {
            self.kinematics.insert(id);
        }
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
        let place = placed(spec.transform.translation, spec.transform.rotation)?;
        // All built before anything is added, so that a bad part adds nothing.
        let mut built = Vec::with_capacity(parts.len());
        for (at, turn, part) in parts {
            let hollow = matches!(
                part,
                crate::types::Shape::Compound(_)
                    | crate::types::Shape::TriMesh { .. }
                    | crate::types::Shape::Heightfield { .. }
            );
            if hollow {
                return Err(Error::Invalid("compound part"));
            }
            let pose = placed(*at, *turn).map_err(|_| Error::Invalid("compound part"))?;
            let part = shape::build(part, Vec3::ONE, false)?;
            built.push(Part {
                pose,
                solid: part.0[0].solid.clone(),
            });
        }
        let look = Look {
            material: material(spec.friction, spec.bounce),
            filter: self.filter(spec.layer),
            sensor: false,
        };
        let offset = Pose::new(spec.offset, Quat::IDENTITY);
        self.stand(id, Kind::Static, place, offset, &built, look)?;
        if let Some(entity) = self.entities.get_mut(&id)
            && entity.parts.is_empty()
        {
            entity.parts = vec![Some((entity.body, entity.shift))];
        }
        Ok(())
    }

    /// Takes parts away from a body made with [`World::add_parts`], named by
    /// their places in the compound it was added with. Ones already gone are
    /// passed over. Taking the last is an error: remove the body instead.
    pub fn remove_parts(&mut self, id: Id, parts: &[usize]) -> Result<(), Error> {
        let entity = self.entities.get_mut(&id).ok_or(Error::Unknown(id))?;
        let of_parts = entity.source.is_none() && !entity.parts.is_empty();
        if !of_parts && !parts.is_empty() || parts.iter().any(|&p| p >= entity.parts.len()) {
            return Err(Error::Invalid("part"));
        }
        let gone: BTreeSet<usize> = parts
            .iter()
            .copied()
            .filter(|&part| entity.parts[part].is_some())
            .collect();
        if of_parts && gone.len() == entity.parts.iter().flatten().count() {
            return Err(Error::Invalid("the last part"));
        }
        for part in gone {
            if let Some((body, _)) = entity.parts[part].take() {
                self.engine.remove_body(body)?;
            }
        }
        if let Some(&(body, _)) = entity.parts.iter().flatten().next() {
            entity.body = body;
        }
        self.volumes.remove(&id);
        Ok(())
    }

    /// What something on this layer collides with.
    pub(crate) fn filter(&self, layer: Layer) -> Filter {
        Filter {
            is: layer.bit(),
            meets: self.config.layers.row(layer),
            group: 0,
        }
    }

    /// Removes a body, character or vehicle with its joints. Contacts it was in
    /// end at the next step.
    pub fn remove(&mut self, id: Id) -> Result<(), Error> {
        let entity = self.entities.remove(&id).ok_or(Error::Unknown(id))?;
        self.gone.insert(id);
        self.part(id);
        let tiles = self.grounds.remove(&id).unwrap_or_default();
        let tiles = tiles.into_values().flatten().flatten();
        for body in tiles.chain(entity.bodies().map(|(body, _)| body)) {
            self.covers.remove(&body);
            self.engine.remove_body(body)?;
        }
        if let Some(anchor) = entity.anchor {
            self.engine.remove_body(anchor)?;
        }
        self.kinematics.remove(&id);
        self.characters.remove(&id);
        for character in self.characters.values_mut() {
            character.lose_ground(id);
        }
        self.vehicles.remove(&id);
        self.volumes.remove(&id);
        Ok(())
    }

    /// Ends what those that are gone were touching.
    fn end_gone(&mut self, gone: &BTreeSet<Id>) {
        if gone.is_empty() {
            return;
        }
        let events = &mut self.events;
        self.touching.retain(|&(a, b), touching| {
            let involved = gone.contains(&a) || gone.contains(&b);
            if involved {
                let sensor = touching.sensor;
                events.push(ContactEvent::End { a, b, sensor });
            }
            !involved
        });
    }

    fn entity(&self, id: Id) -> Result<&Entity, Error> {
        self.entities.get(&id).ok_or(Error::Unknown(id))
    }

    /// The body of something that forces move.
    pub(crate) fn dynamic(&self, id: Id) -> Result<(BodyId, &Body), Error> {
        let entity = self.entities.get(&id).filter(|e| e.kind == Kind::Dynamic);
        let body = entity.ok_or(Error::Unknown(id))?.body;
        let found = self.engine.body(body).ok_or(Error::Unknown(id))?;
        Ok((body, found))
    }

    /// Where an entity is now.
    pub(crate) fn place(&self, entity: &Entity) -> Pose {
        let body = self.engine.body(entity.body);
        let body = body.filter(|_| entity.kind == Kind::Dynamic);
        body.map_or(entity.place, |body| body.pose)
    }

    pub fn body(&self, id: Id) -> Option<BodyState> {
        let entity = self.entities.get(&id)?;
        let body = self.engine.body(entity.body)?;
        let place = self.place(entity);
        Some(BodyState {
            transform: Transform::new(place.at, place.turn, entity.scale),
            velocity: entity.drive.unwrap_or(body.velocity),
            angular_velocity: entity.spin.unwrap_or(body.spin),
            sleeping: entity.kind == Kind::Dynamic && !body.is_awake(),
        })
    }

    /// The velocity of something physics can move: `None` for static bodies and
    /// sensors. For a character this is its own movement, without that of the
    /// ground it rides, so that handing it back changes nothing.
    pub fn velocity(&self, id: Id) -> Option<Vec3> {
        match self.entities.get(&id)?.kind {
            Kind::Static | Kind::Sensor => None,
            Kind::Character => {
                let gravity = self.config.gravity.y;
                Some(self.characters.get(&id)?.velocity(gravity, self.dt))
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
            Kind::Dynamic => {
                let (body, now) = self.dynamic(id)?;
                let spin = now.spin;
                self.engine.set_velocity(body, velocity, spin)?;
            }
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
        let (body, now) = self.dynamic(id)?;
        if now.flags & flag::MAY_SLEEP != 0 {
            self.engine.set_sleep(body, true, speed, after)?;
        }
        Ok(())
    }

    /// Puts a dynamic body to sleep at once, with everything that it holds or is held by. Nothing
    /// happens if something that moves by itself carries one of them.
    pub fn sleep(&mut self, id: Id) -> Result<(), Error> {
        let (body, _) = self.dynamic(id)?;
        Ok(self.engine.sleep(body)?)
    }

    /// Sets how much air brakes a dynamic body, as in [`BodySpec`]. It does not wake it.
    pub fn set_damping(&mut self, id: Id, linear: f32, angular: f32) -> Result<(), Error> {
        let (body, _) = self.dynamic(id)?;
        Ok(self.engine.set_damping(body, linear, angular)?)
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
        let (body, now) = self.dynamic(id)?;
        let locked = [3, 4, 5].map(|bit| now.flags >> bit & 1 != 0);
        let along = now.velocity;
        let spin = unlocked(velocity, locked);
        Ok(self.engine.set_velocity(body, along, spin)?)
    }

    /// Pushes a dynamic body at its centre of mass, in newton seconds.
    pub fn apply_impulse(&mut self, id: Id, impulse: Vec3) -> Result<(), Error> {
        let (body, _) = self.dynamic(id)?;
        Ok(self.engine.push(body, impulse, None)?)
    }

    /// The same at some point of the world, which also turns the body.
    pub fn apply_impulse_at(&mut self, id: Id, impulse: Vec3, at: Vec3) -> Result<(), Error> {
        let (body, _) = self.dynamic(id)?;
        Ok(self.engine.push(body, impulse, Some(at))?)
    }

    /// Turns a dynamic body about its centre of mass, in newton metre seconds.
    pub fn apply_turn(&mut self, id: Id, impulse: Vec3) -> Result<(), Error> {
        let (body, _) = self.dynamic(id)?;
        Ok(self.engine.turn(body, impulse)?)
    }

    /// Pushes a dynamic body all through the next step, in newtons, as gravity does. Without a point
    /// of the world it is at the centre of mass.
    pub fn add_force(&mut self, id: Id, force: Vec3, at: Option<Vec3>) -> Result<(), Error> {
        let (body, _) = self.dynamic(id)?;
        Ok(self.engine.add_force(body, force, at)?)
    }

    /// Turns a dynamic body about its centre of mass all through the next step, in newton metres.
    pub fn add_torque(&mut self, id: Id, torque: Vec3) -> Result<(), Error> {
        let (body, _) = self.dynamic(id)?;
        Ok(self.engine.add_torque(body, torque)?)
    }

    /// Kilograms of a dynamic body.
    pub fn mass(&self, id: Id) -> Option<f32> {
        let entity = self.entities.get(&id).filter(|e| e.kind == Kind::Dynamic)?;
        Some(entity.mass)
    }

    /// Places an entity. A kinematic body travels there during the next step,
    /// pushing and carrying what is in the way; everything else jumps at once.
    /// The scale given when it was added is kept.
    pub fn set_transform(&mut self, id: Id, position: Vec3, turn: Quat) -> Result<(), Error> {
        if self.entity(id)?.kind != Kind::Kinematic {
            return self.teleport(id, position, turn);
        }
        let to = placed(position, turn)?;
        if let Some(entity) = self.entities.get_mut(&id) {
            entity.target = Some(to);
        }
        Ok(())
    }

    /// Moves an entity at once, without touching what lies between.
    pub fn teleport(&mut self, id: Id, position: Vec3, turn: Quat) -> Result<(), Error> {
        let to = placed(position, turn)?;
        let entity = self.entities.get_mut(&id).ok_or(Error::Unknown(id))?;
        entity.target = None;
        entity.place = to;
        for (body, shift) in entity.bodies() {
            self.engine.set_pose(body, to.then(&shift))?;
        }
        if let Some(anchor) = entity.anchor {
            self.engine.set_pose(anchor, to)?;
        }
        if let Some(character) = self.characters.get_mut(&id) {
            character.land_afresh();
        }
        self.wake_vehicles_on(id);
        Ok(())
    }

    /// Forbids or allows a dynamic body to turn about each world axis. A turn
    /// under way about a locked axis stops.
    pub fn set_rotation_lock(&mut self, id: Id, locked: [bool; 3]) -> Result<(), Error> {
        let (body, now) = self.dynamic(id)?;
        let moves = [0, 1, 2].map(|bit| now.flags >> bit & 1 != 0);
        let (velocity, spin) = (now.velocity, unlocked(now.spin, locked));
        self.engine.set_locked(body, locks(moves, locked))?;
        Ok(self.engine.set_velocity(body, velocity, spin)?)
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
        let (kind, mut place) = (entity.kind, self.place(entity));
        let (built, offset) = match &entity.source {
            Some((source, offset)) => {
                let built = shape::build(source, scale, kind != Kind::Dynamic)?;
                (built, *offset * scale)
            }
            None => {
                let character = self.characters.get_mut(&id);
                let character = character.ok_or(Error::Invalid("scale of a body of parts"))?;
                let up = character.scale(scale);
                place.at.y += up.ok_or(Error::Invalid("scale"))?;
                character.geometry()
            }
        };
        let old: Vec<BodyId> = entity.bodies().map(|(body, _)| body).collect();
        let colliders_of = |body| self.engine.colliders_of(body).collect::<Vec<_>>();
        let first = colliders_of(old[0]);
        let look = first.first().and_then(|&one| self.engine.collider(one));
        let look = look.map(|one| Look {
            material: one.material,
            filter: one.filter,
            sensor: one.sensor,
        });
        let look = look.ok_or(Error::Unknown(id))?;
        if kind == Kind::Dynamic {
            let heft = Heft {
                mass: entity.mass,
                centre: entity.centre.map(|centre| centre * scale),
                frame: None,
            };
            // The new ones first, so that it never is a body without a mass.
            let colliders = heft.onto(&built, offset, look)?;
            self.engine.add_colliders(old[0], &colliders)?;
            for collider in first {
                self.engine.remove_collider(collider)?;
            }
        } else {
            let offset = Pose::new(offset, Quat::IDENTITY);
            let mut shifts = Vec::with_capacity(old.len());
            for (&body, part) in old.iter().zip(built.0.iter()) {
                let shift = offset.then(&part.pose);
                let collider = look.on(part.solid.clone(), Weight::Density(0.0));
                let before = self.engine.colliders_of(body).next();
                self.engine.set_pose(body, place.then(&shift))?;
                self.engine.add_collider(body, &collider)?;
                if let Some(before) = before {
                    self.engine.remove_collider(before)?;
                }
                shifts.push(Some((body, shift)));
            }
            if let Some(entity) = self.entities.get_mut(&id) {
                entity.place = place;
                match entity.parts.is_empty() {
                    true => entity.shift = shifts[0].map_or(Pose::IDENTITY, |(_, shift)| shift),
                    false => entity.parts = shifts,
                }
                if let Some(anchor) = entity.anchor {
                    self.engine.set_pose(anchor, place)?;
                }
            }
        }
        if let Some(entity) = self.entities.get_mut(&id) {
            entity.scale = scale;
        }
        self.volumes.remove(&id);
        self.wake_vehicles_on(id);
        Ok(())
    }

    /// Advances by `dt` seconds. Use the same `dt` every step.
    pub fn step(&mut self, dt: f32) -> Result<(), Error> {
        if !(STEPS[0]..=STEPS[1]).contains(&dt) {
            return Err(Error::Invalid("time step"));
        }
        let gone = std::mem::take(&mut self.gone);
        self.events.clear();
        self.end_gone(&gone);
        self.dt = dt;
        self.move_kinematics(dt);
        let characters = profiler::open!("characters");
        self.step_characters(dt);
        characters.end();
        self.step_vehicles(dt);
        self.set_off()?;

        let solve = profiler::open!("bodies");
        self.engine.step(dt)?;
        solve.end();
        self.arrive();
        self.tell_touches(&gone);
        self.character_contacts();
        self.tell_broken_joints();
        self.events.sort_by_key(ContactEvent::pair);
        Ok(())
    }

    /// What began and stopped touching in the last step, ordered by pair.
    pub fn events(&self) -> &[ContactEvent] {
        &self.events
    }

    /// Works out where kinematic bodies will be after this step.
    fn move_kinematics(&mut self, dt: f32) {
        for id in &self.kinematics {
            let Some(entity) = self.entities.get_mut(id) else {
                continue;
            };
            if let Some(target) = entity.target.take() {
                entity.go(target);
            } else if entity.drive.is_some() || entity.spin.is_some() {
                let mut next = entity.place;
                next.at += entity.drive.unwrap_or(Vec3::ZERO) * dt;
                let spin = entity.spin.unwrap_or(Vec3::ZERO);
                if let Some(axis) = spin.try_normalize(0.0) {
                    let turn = quat_from_axis_angle(axis, spin.length() * dt);
                    next.turn = unit(turn * next.turn);
                }
                entity.go(next);
            }
        }
    }

    /// Tells the engine who goes where in this step.
    fn set_off(&mut self) -> Result<(), Error> {
        for id in self.kinematics.iter().chain(self.characters.keys()) {
            let Some(entity) = self.entities.get(id) else {
                continue;
            };
            let Some(next) = entity.next else {
                continue;
            };
            for (body, shift) in entity.bodies() {
                self.engine.carry(body, next.then(&shift))?;
            }
            if let Some(anchor) = entity.anchor {
                self.engine.carry(anchor, next)?;
            }
        }
        Ok(())
    }

    fn arrive(&mut self) {
        for id in self.kinematics.iter().chain(self.characters.keys()) {
            if let Some(entity) = self.entities.get_mut(id)
                && let Some(next) = entity.next.take()
            {
                entity.place = next;
            }
        }
    }

    pub(crate) fn kind(&self, id: Id) -> Option<Kind> {
        self.entities.get(&id).map(|entity| entity.kind)
    }

    pub(crate) fn of_a_character(&self, (a, b): (Id, Id)) -> bool {
        self.characters.contains_key(&a) || self.characters.contains_key(&b)
    }

    /// The two entities of a pair in the order events report them, if any does.
    fn key(&self, pair: &Pair) -> Option<(Id, Id)> {
        let [a, b] = pair.users;
        if pair.sensor {
            let kind = self.kind(b)?;
            return (!matches!(kind, Kind::Static | Kind::Sensor)).then_some((a, b));
        }
        // Characters keep a gap to everything, and find out by their distance.
        let key = (a.min(b), a.max(b));
        (a != b && !self.of_a_character(key)).then_some(key)
    }

    /// Says who began and who stopped touching. Entities can touch with many colliders at once, and
    /// one of them may take the place of another.
    fn tell_touches(&mut self, gone: &BTreeSet<Id>) {
        let mut all: BTreeMap<(Id, Id), Met> = BTreeMap::new();
        for event in self.engine.events() {
            let (pair, blow) = match event {
                Event::Began { pair, blow } => (pair, Some(blow)),
                // That was the one before, if there is another by that name now.
                Event::Ended { pair } if pair.users.iter().any(|id| gone.contains(id)) => continue,
                Event::Ended { pair } => (pair, None),
                Event::Broke { .. } => continue,
            };
            let Some(key) = self.key(pair) else {
                continue;
            };
            let met = all.entry(key).or_default();
            met.sensor = pair.sensor;
            let Some(blow) = blow else {
                met.ended += 1;
                continue;
            };
            met.began += 1;
            if met.began == 1 || blow.impulse > met.hardest {
                met.hardest = blow.impulse;
                met.blow.at = blow.at;
                let from_first = pair.users[0] == key.0;
                met.blow.normal = if from_first {
                    blow.normal
                } else {
                    -blow.normal
                };
            }
            met.blow.impulse += blow.impulse;
            met.blow.speed = met.blow.speed.max(blow.speed);
        }
        for ((a, b), met) in all {
            let sensor = met.sensor;
            let before = self.touching.get(&(a, b)).map_or(0, |two| two.pairs);
            let pairs = (before + met.began).saturating_sub(met.ended);
            if pairs == 0 {
                self.touching.remove(&(a, b));
            } else {
                self.touching.insert((a, b), Touching { sensor, pairs });
            }
            if before == 0 && pairs > 0 {
                self.events.push(ContactEvent::Begin {
                    a,
                    b,
                    sensor,
                    point: met.blow.at,
                    normal: met.blow.normal,
                    impulse: met.blow.impulse,
                    closing: met.blow.speed,
                });
            } else if before > 0 && pairs == 0 {
                self.events.push(ContactEvent::End { a, b, sensor });
            }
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
            let Some(body) = self.engine.body(entity.body) else {
                continue;
            };
            mix(id);
            let place = self.place(entity);
            let vectors = [place.at, body.velocity, body.spin].map(Vec3::to_array);
            for value in vectors.into_iter().flatten().chain(place.turn.to_xyzw()) {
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
                let body = world.entities[&id].body;
                let colliders = world.engine.colliders_of(body);
                let colliders = colliders.filter_map(|one| world.engine.collider(one));
                let sum: f32 = colliders.map(|one| one.mass.mass).sum();
                assert!((sum - mass).abs() < 1e-3, "{id} in round {round}");
                let inverse = world.engine.body(body).unwrap().inverse_mass;
                assert!((inverse * mass - mass / 3.0).abs() < 1e-3);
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
