//! The world on Jolt. What a call means is said on [`crate::World`].
//!
//! Everything that affects the simulation is walked in id order, never in hash
//! order or in the order that Jolt's threads report it, so that results repeat.

mod character;
mod ground;
mod joint;
mod outline;
mod query;
mod shape;
mod sleep;
mod vehicle;

pub(crate) use shape::{Tile, build, surface};

use crate::character::Character;
use crate::cover::Laid;
use crate::shape::{finite, offset, validate};
use crate::types::*;
use crate::vehicle::Vehicle;
use crate::world::Kind;
use foundation::quat::Quat;
use foundation::transform::Transform;
use foundation::vec::Vec3;
use ground::Tiled;
use joint::Joined;
use jolt_bridge::{
    ALL_DOFS, BodyDesc, BodyId, Contact, Filter, GROUND, Motion, State, object_layer,
};
use outline::{Meets, Outline};
use shape::{Made, turned};
use sleep::Sleep;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::OnceLock;

/// Jolt takes room for all that there can be when a world is made, and leaves out what does not
/// fit. No game has come near this.
const ROOM: usize = 32_768;
/// How far bodies may sit in each other, in metres. Jolt's own two centimetres show.
const SLOP: f32 = 0.0005;
/// A contact that is new has to be this close to count, or be reached within the step.
const TOUCHING: f32 = 0.002;
/// And one that counts is kept until it is further apart than this.
const PARTED: f32 = 0.005;

/// Pairs of bodies that pass through each other.
type Passed = Vec<(BodyId, BodyId)>;

/// Jolt takes `speed * damping * dt` off in each step, which leaves what is dragged and pulled a
/// little short of the speed that the two make. This is the figure for it that takes off as much as
/// Rapier does, so that damping means the same.
fn damped(damping: f32, dt: f32) -> f32 {
    damping / (1.0 + damping * dt)
}

pub(crate) struct Entity {
    /// One, or one for each part of a body of parts until it is taken away. Ground has none.
    bodies: Vec<Option<BodyId>>,
    /// Made with `add_parts`.
    parts: Option<Parts>,
    pub(crate) kind: Kind,
    layer: Layer,
    scale: Vec3,
    /// The shape and offset as given, for scaling and casting.
    source: Option<(Shape, Vec3)>,
    weighed: bool,
    centre: Option<Vec3>,
    /// Where a kinematic body was told to be by the end of the next step.
    target: Option<([f32; 3], [f32; 4])>,
    drive: Option<Vec3>,
    spin: Option<Vec3>,
    /// A kinematic body that Jolt has a velocity for.
    driven: bool,
    locked_rotation: [bool; 3],
    locked_translation: [bool; 3],
    /// Fixed ground or walls made of triangles, which bodies are held back from crossing.
    surface: Option<Surface>,
    /// The middles of the parts of a compound that is not swept, and half the thinnest way
    /// through each.
    middles: Vec<(Vec3, f32)>,
    /// The shape of a single body that is not `continuous`, and half the thinnest way through it,
    /// for sweeping it against what is fixed when it is fast.
    swept: Option<(Made, f32)>,
    /// The shapes as characters meet them.
    outline: OnceLock<Outline>,
    sleep: Option<Sleep>,
}

/// Where a body of parts is, and where each of its parts is within it.
struct Parts {
    at: (Vec3, Quat),
    places: Vec<(Vec3, Quat)>,
    shapes: Vec<Shape>,
}

impl Parts {
    /// Where part `n` is in the world.
    fn place(&self, n: usize) -> (Vec3, Quat) {
        let ((at, turn), (place, turned)) = (self.at, self.places[n]);
        (at + turn.rotate_vec(place), (turn * turned).normalize())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Surface {
    Walls,
    /// Holds only what goes down through it.
    Ground,
}

impl Entity {
    fn new(kind: Kind, layer: Layer, scale: Vec3) -> Self {
        Self {
            bodies: Vec::new(),
            parts: None,
            kind,
            layer,
            scale,
            source: None,
            weighed: false,
            centre: None,
            target: None,
            drive: None,
            spin: None,
            driven: false,
            locked_rotation: [false; 3],
            locked_translation: [false; 3],
            surface: None,
            middles: Vec::new(),
            swept: None,
            outline: OnceLock::new(),
            sleep: None,
        }
    }

    /// The only one, or the first part left.
    fn body(&self) -> Option<BodyId> {
        self.bodies.iter().flatten().next().copied()
    }

    /// The body of a kinematic one that is staying where it is.
    fn idle(&self) -> Option<BodyId> {
        let going = self.driven || self.target.is_some();
        let going = going || self.drive.is_some() || self.spin.is_some();
        self.body()
            .filter(|_| self.kind == Kind::Kinematic && !going)
    }

    fn moves(&self) -> bool {
        matches!(self.kind, Kind::Dynamic | Kind::Kinematic | Kind::Character)
    }
}

pub(crate) struct Jolt {
    pub(crate) config: Config,
    pub(crate) jolt: jolt_bridge::World,
    pub(crate) entities: BTreeMap<Id, Entity>,
    /// The tiles of ground that comes in tiles: what they are of, and what stands on them.
    pub(crate) grounds: BTreeMap<Id, BTreeMap<[u32; 2], Tiled>>,
    characters: BTreeMap<Id, Character<Meets>>,
    /// What struck each character in the last step, and how hard.
    struck: BTreeMap<Id, Vec<(Meets, f32)>>,
    /// The length of the last step.
    dt: f32,
    /// Where those moved by hand are to be when the step is over.
    arrivals: Vec<(BodyId, [f32; 3], [f32; 4])>,
    vehicles: BTreeMap<Id, Vehicle<vehicle::Road>>,
    /// Linear and angular damping of the bodies that have any.
    damping: BTreeMap<Id, [f32; 2]>,
    joints: BTreeMap<u64, Joined>,
    next_joint: u64,
    broken_joints: Vec<BrokenJoint>,
    /// Pairs without a joint that pass through each other, and their bodies.
    through: Vec<((Id, Id), Passed)>,
    #[cfg(feature = "parallel")]
    pool: Option<std::sync::Arc<rayon::ThreadPool>>,
    /// Pairs now in contact, keyed as their events report them, with whether
    /// the first is a sensor.
    pub(crate) touching: BTreeMap<(Id, Id), bool>,
    /// End events caused by removals, delivered by the next step.
    removed: Vec<ContactEvent>,
    events: Vec<ContactEvent>,
    /// Those that can move, and the sensors: what a step has to look at.
    movers: BTreeSet<Id>,
    /// Those of them that are moved by hand.
    kinematics: BTreeSet<Id>,
    /// The bodies of the movers, or nothing once that has changed.
    roster: OnceLock<(Vec<Id>, Vec<BodyId>)>,
    /// How the movers were when the last step began, and how they were when Jolt was done with
    /// it, both by id. Looking through `entities` for each costs more than Jolt does.
    before: Vec<(Id, State)>,
    after: Vec<(Id, State)>,
    /// What the ground of each tile is like, by its body.
    covers: BTreeMap<BodyId, Laid>,
    /// Those that were put to sleep at the end of the last step.
    dozed: Vec<Id>,
    sensors: BTreeSet<Id>,
    /// How many there are of fixed things made of triangles.
    surfaces: usize,
}

/// One of a list of states by id.
fn state_of(states: &[(Id, State)], id: Id) -> Option<&State> {
    let at = states.binary_search_by_key(&id, |&(id, _)| id).ok()?;
    Some(&states[at].1)
}

/// The middle of every part of a compound that lies `at` in its body, and half the thinnest way
/// through the part. Nothing for any other shape.
fn middles(shape: &Shape, scale: Vec3, at: Vec3) -> Result<Vec<(Vec3, f32)>, Error> {
    let Shape::Compound(parts) = shape else {
        return Ok(Vec::new());
    };
    let middle = |(place, turn, part): &(Vec3, Quat, Shape)| {
        let place = Vec3::new(place.x * scale.x, place.y * scale.y, place.z * scale.z);
        let part = build(part, scale, false)?;
        // Where the part's own middle is: rubble has its points where it is, and no place.
        let [low, high] = part.bounds([0.0; 3], [0.0, 0.0, 0.0, 1.0]).map(vec3);
        let own = turn.rotate_vec((low + high) * 0.5);
        Ok((at + place + own, thin(&part)))
    };
    parts.iter().map(middle).collect()
}

/// Half the thinnest way through a shape.
fn thin(shape: &jolt_bridge::Shape) -> f32 {
    let [low, high] = shape.bounds([0.0; 3], [0.0, 0.0, 0.0, 1.0]);
    (0..3).fold(f32::INFINITY, |thin, axis| {
        thin.min((high[axis] - low[axis]) / 2.0)
    })
}

fn vec3(v: [f32; 3]) -> Vec3 {
    Vec3::new(v[0], v[1], v[2])
}

/// A turn rate without its parts about locked axes.
fn unlocked(spin: Vec3, locked: [bool; 3]) -> Vec3 {
    let kept = |locked: bool, value: f32| if locked { 0.0 } else { value };
    Vec3::new(
        kept(locked[0], spin.x),
        kept(locked[1], spin.y),
        kept(locked[2], spin.z),
    )
}

fn dofs(translation: [bool; 3], rotation: [bool; 3]) -> u8 {
    let locked = translation.into_iter().chain(rotation);
    locked
        .enumerate()
        .filter(|&(_, locked)| locked)
        .fold(ALL_DOFS, |free, (axis, _)| free & !(1 << axis))
}

/// The inertia of a mass frame: its moments, turned by its axes.
fn tensor(frame: &MassFrame) -> [f32; 9] {
    let axes = [Vec3::X, Vec3::Y, Vec3::Z].map(|axis| frame.axes.rotate_vec(axis).to_array());
    let moments = frame.moments.to_array();
    let mut out = [0.0; 9];
    for row in 0..3 {
        for column in 0..3 {
            out[row * 3 + column] = (0..3)
                .map(|k| axes[k][row] * moments[k] * axes[k][column])
                .sum();
        }
    }
    out
}

impl Jolt {
    pub(crate) fn new(config: Config) -> Result<Self, Error> {
        if !finite(config.gravity) {
            return Err(Error::Invalid("gravity"));
        }
        if config.solver_iterations == 0 {
            return Err(Error::Invalid("solver iterations"));
        }
        let room = (config.room * 2).max(ROOM) as u32;
        let mut rows = [0; 32];
        for (layer, row) in (0..).zip(&mut rows) {
            *row = config.layers.row(Layer(layer));
        }
        // Rapier's four iterations are substeps; Jolt's own are ten and two of its kind.
        let settings = jolt_bridge::Settings {
            threads: config.threads.max(1) as u32,
            max_bodies: room,
            max_pairs: room * 4,
            max_contacts: room * 3,
            gravity: config.gravity.to_array(),
            velocity_steps: (config.solver_iterations * 5 / 2).max(1) as u32,
            position_steps: (config.solver_iterations / 2).max(2) as u32,
            slop: SLOP,
            rows,
        };
        let jolt = jolt_bridge::World::new(&settings).ok_or(Error::Invalid("Jolt world"))?;
        #[cfg(feature = "parallel")]
        let pool = (config.threads > 1)
            .then(|| {
                rayon::ThreadPoolBuilder::new()
                    .num_threads(config.threads)
                    .build()
                    .map(std::sync::Arc::new)
                    .map_err(|_| Error::Invalid("threads"))
            })
            .transpose()?;
        Ok(Self {
            config,
            jolt,
            entities: BTreeMap::new(),
            grounds: BTreeMap::new(),
            characters: BTreeMap::new(),
            struck: BTreeMap::new(),
            dt: 1.0 / 60.0,
            arrivals: Vec::new(),
            vehicles: BTreeMap::new(),
            damping: BTreeMap::new(),
            joints: BTreeMap::new(),
            next_joint: 0,
            broken_joints: Vec::new(),
            through: Vec::new(),
            #[cfg(feature = "parallel")]
            pool,
            touching: BTreeMap::new(),
            removed: Vec::new(),
            events: Vec::new(),
            movers: BTreeSet::new(),
            kinematics: BTreeSet::new(),
            roster: OnceLock::new(),
            before: Vec::new(),
            after: Vec::new(),
            covers: BTreeMap::new(),
            dozed: Vec::new(),
            sensors: BTreeSet::new(),
            surfaces: 0,
        })
    }

    pub(crate) fn config(&self) -> &Config {
        &self.config
    }

    pub(crate) fn contains(&self, id: Id) -> bool {
        self.entities.contains_key(&id)
    }

    pub(crate) fn ids(&self) -> impl Iterator<Item = Id> + '_ {
        self.entities.keys().copied()
    }

    fn insert(&mut self, id: Id, entity: Entity) {
        if entity.moves() {
            self.movers.insert(id);
            self.roster = OnceLock::new();
        }
        if entity.kind == Kind::Kinematic {
            self.kinematics.insert(id);
        }
        if entity.kind == Kind::Sensor {
            self.sensors.insert(id);
        }
        if entity.surface.is_some() {
            self.surfaces += 1;
        }
        self.entities.insert(id, entity);
    }

    /// The shape of a body as it goes into Jolt: at its place in the body, with its mass where
    /// it was said to be. Also the inertia, if that was given.
    fn placed(
        spec_shape: &Shape,
        scale: Vec3,
        offset: Vec3,
        kind: Kind,
        centre: Option<Vec3>,
        frame: Option<&MassFrame>,
    ) -> Result<(Made, [f32; 9]), Error> {
        let mut shape = build(spec_shape, scale, kind != Kind::Dynamic)?;
        if offset != Vec3::ZERO {
            let moved = shape.placed(offset.to_array(), turned(Quat::IDENTITY));
            shape = std::sync::Arc::new(moved.ok_or(Error::Invalid("shape offset"))?);
        }
        let mut inertia = [0.0; 9];
        if kind == Kind::Dynamic {
            let centre = match frame {
                Some(frame) => {
                    inertia = tensor(frame);
                    Some(frame.centre)
                }
                None => centre.map(|c| Vec3::new(c.x * scale.x, c.y * scale.y, c.z * scale.z)),
            };
            if let Some(centre) = centre {
                let weighted = shape.centred(centre.to_array());
                shape = std::sync::Arc::new(weighted.ok_or(Error::Invalid("centre"))?);
            }
        }
        Ok((shape, inertia))
    }

    pub(crate) fn add(&mut self, id: Id, spec: &BodySpec) -> Result<(), Error> {
        if self.entities.contains_key(&id) {
            return Err(Error::Exists(id));
        }
        validate(spec)?;
        let (kind, mut motion) = match spec.body {
            BodyType::Static => (Kind::Static, Motion::Fixed),
            BodyType::Sensor => (Kind::Sensor, Motion::Fixed),
            BodyType::Kinematic => (Kind::Kinematic, Motion::Kinematic),
            BodyType::Dynamic { .. } => (Kind::Dynamic, Motion::Dynamic),
        };
        let free = dofs(spec.locked_translation, spec.locked_rotation);
        // Jolt has no body that nothing moves: one that may neither go nor turn keeps still.
        if motion == Motion::Dynamic && free == 0 {
            motion = Motion::Kinematic;
        }
        let at = offset(spec);
        let (shape, inertia) = Self::placed(
            &spec.shape,
            spec.transform.scale,
            at,
            kind,
            spec.centre,
            spec.mass_frame.as_ref(),
        )?;
        let dynamic = kind == Kind::Dynamic;
        let compound = matches!(spec.shape, Shape::Compound(_));
        let position = spec.transform.translation.to_array();
        let rotation = turned(spec.transform.rotation);
        let mass = match spec.body {
            BodyType::Dynamic { mass } => mass,
            _ => 1.0,
        };
        let body = self
            .jolt
            .add(&BodyDesc {
                shape: &shape,
                position,
                rotation,
                velocity: if dynamic {
                    spec.velocity.to_array()
                } else {
                    [0.0; 3]
                },
                spin: if dynamic {
                    unlocked(spec.angular_velocity, spec.locked_rotation).to_array()
                } else {
                    [0.0; 3]
                },
                friction: spec.friction,
                restitution: spec.bounce,
                gravity: spec.gravity_scale,
                linear_damping: damped(spec.linear_damping, self.dt),
                angular_damping: damped(spec.angular_damping, self.dt),
                mass,
                inertia,
                user: id,
                layer: object_layer(spec.layer.0, motion, kind == Kind::Sensor)
                    | if kind == Kind::Static && matches!(spec.shape, Shape::Heightfield { .. }) {
                        GROUND
                    } else {
                        0
                    },
                motion,
                dofs: if free == 0 { ALL_DOFS } else { free },
                // Jolt's own sweep also stops at what moves. The rest are held back from what
                // is fixed by `hold_back`.
                ccd: dynamic && spec.continuous,
            })
            .ok_or(Error::Invalid("no room in the Jolt world"))?;
        let mut entity = Entity::new(kind, spec.layer, spec.transform.scale);
        entity.bodies = vec![Some(body)];
        entity.source = Some((spec.shape.clone(), spec.offset));
        entity.weighed = spec.mass_frame.is_some();
        entity.centre = spec.centre;
        entity.locked_rotation = spec.locked_rotation;
        entity.locked_translation = spec.locked_translation;
        if kind == Kind::Static {
            entity.surface = match spec.shape {
                Shape::TriMesh { .. } | Shape::Mesh(_) => Some(Surface::Walls),
                Shape::Heightfield { .. } => Some(Surface::Ground),
                _ => None,
            };
        }
        if dynamic && !spec.continuous {
            entity.middles = middles(&spec.shape, spec.transform.scale, at)?;
        }
        if dynamic && !compound && !spec.continuous {
            entity.swept = Some((shape.clone(), thin(&shape)));
        }
        if kind == Kind::Kinematic {
            entity.drive = Some(spec.velocity).filter(|&v| v != Vec3::ZERO);
            entity.spin = Some(spec.angular_velocity).filter(|&v| v != Vec3::ZERO);
        }
        if dynamic && spec.can_sleep {
            let state = self.jolt.state(body);
            let bounds = self.jolt.bounds(body);
            entity.sleep = Some(Sleep::new(spec, &state, bounds));
        }
        if dynamic && (spec.linear_damping > 0.0 || spec.angular_damping > 0.0) {
            self.damping
                .insert(id, [spec.linear_damping, spec.angular_damping]);
        }
        self.insert(id, entity);
        Ok(())
    }

    /// The damping of every body for steps of another length.
    fn redamp(&mut self, dt: f32) {
        for (&id, damping) in &self.damping {
            if let Some(body) = self.entities.get(&id).and_then(Entity::body) {
                let [linear, angular] = damping.map(|d| damped(d, dt));
                self.jolt.set_damping(body, linear, angular);
            }
        }
    }

    pub(crate) fn add_parts(&mut self, id: Id, spec: &BodySpec) -> Result<(), Error> {
        if self.entities.contains_key(&id) {
            return Err(Error::Exists(id));
        }
        validate(spec)?;
        let Shape::Compound(parts) = &spec.shape else {
            return Err(Error::Invalid("parts of a shape that is not a compound"));
        };
        if spec.body != BodyType::Static || spec.transform.scale != Vec3::ONE || parts.is_empty() {
            return Err(Error::Invalid("body of parts"));
        }
        // All built before anything is added, so that a bad part adds nothing.
        let mut built = Vec::with_capacity(parts.len());
        for (place, turn, part) in parts {
            if !finite(*place)
                || matches!(
                    part,
                    Shape::Compound(_) | Shape::TriMesh { .. } | Shape::Heightfield { .. }
                )
            {
                return Err(Error::Invalid("compound part"));
            }
            built.push((build(part, Vec3::ONE, false)?, spec.offset + *place, *turn));
        }
        let mut entity = Entity::new(Kind::Static, spec.layer, Vec3::ONE);
        let parts = Parts {
            at: (spec.transform.translation, spec.transform.rotation),
            places: built
                .iter()
                .map(|&(_, place, turn)| (place, turn))
                .collect(),
            shapes: parts.iter().map(|(_, _, part)| part.clone()).collect(),
        };
        for (n, (shape, ..)) in built.into_iter().enumerate() {
            let (position, turn) = parts.place(n);
            let body = self
                .jolt
                .add(&BodyDesc {
                    shape: &shape,
                    position: position.to_array(),
                    rotation: turned(turn),
                    velocity: [0.0; 3],
                    spin: [0.0; 3],
                    friction: spec.friction,
                    restitution: spec.bounce,
                    gravity: 0.0,
                    linear_damping: 0.0,
                    angular_damping: 0.0,
                    mass: 1.0,
                    inertia: [0.0; 9],
                    user: id,
                    layer: object_layer(spec.layer.0, Motion::Fixed, false),
                    motion: Motion::Fixed,
                    dofs: ALL_DOFS,
                    ccd: false,
                })
                .ok_or(Error::Invalid("no room in the Jolt world"))?;
            entity.bodies.push(Some(body));
        }
        entity.parts = Some(parts);
        self.insert(id, entity);
        Ok(())
    }

    pub(crate) fn remove_parts(&mut self, id: Id, parts: &[usize]) -> Result<(), Error> {
        let entity = self.entities.get(&id).ok_or(Error::Unknown(id))?;
        let there =
            |p: usize| entity.parts.is_some() && entity.bodies.get(p).is_some_and(Option::is_some);
        let gone: BTreeSet<usize> = parts.iter().copied().filter(|&p| there(p)).collect();
        let count = entity.parts.as_ref().map_or(0, |parts| parts.places.len());
        if parts.iter().any(|&p| p >= count) {
            return Err(Error::Invalid("part"));
        }
        if gone.len() == entity.bodies.iter().flatten().count() {
            return Err(Error::Invalid("the last part"));
        }
        // What touched it looks again in the next step.
        self.wake_neighbours(id);
        self.refasten(id, |world| {
            let Some(entity) = world.entities.get_mut(&id) else {
                return;
            };
            for &part in &gone {
                if let Some(body) = entity.bodies[part].take() {
                    world.jolt.remove(body);
                }
            }
        });
        // The first part left stands for the whole.
        self.roster = OnceLock::new();
        Ok(())
    }

    /// Wakes these, and starts their time to sleep again.
    fn stir(&mut self, ids: &[Id]) {
        let mut bodies = Vec::with_capacity(ids.len());
        for id in ids {
            let Some(entity) = self.entities.get_mut(id) else {
                continue;
            };
            if let Some(sleep) = &mut entity.sleep {
                sleep.restart();
            }
            bodies.extend(entity.body().filter(|_| entity.moves()));
        }
        self.jolt.wake(&bodies);
    }

    /// Wakes whatever touches this.
    pub(crate) fn wake_neighbours(&mut self, id: Id) {
        let others: Vec<Id> = self
            .touching
            .iter()
            .filter_map(|(&(a, b), _)| match () {
                () if a == id => Some(b),
                () if b == id => Some(a),
                () => None,
            })
            .chain(self.joints.values().filter_map(|joint| match joint.a {
                Some(a) if a == id => Some(joint.b),
                Some(a) if joint.b == id => Some(a),
                _ => None,
            }))
            .collect();
        self.stir(&others);
    }

    pub(crate) fn remove(&mut self, id: Id) -> Result<(), Error> {
        if !self.entities.contains_key(&id) {
            return Err(Error::Unknown(id));
        }
        self.wake_neighbours(id);
        self.part(id);
        let Some(entity) = self.entities.remove(&id) else {
            return Err(Error::Unknown(id));
        };
        if self.movers.remove(&id) {
            self.roster = OnceLock::new();
        }
        self.kinematics.remove(&id);
        self.sensors.remove(&id);
        if entity.surface.is_some() {
            self.surfaces -= 1;
        }
        let tiles = self.grounds.remove(&id).unwrap_or_default();
        self.surfaces -= tiles.values().filter(|t| t.bodies[0].is_some()).count();
        let tiles = tiles.into_values().flat_map(|tile| tile.bodies).flatten();
        self.characters.remove(&id);
        self.vehicles.remove(&id);
        self.struck.remove(&id);
        self.damping.remove(&id);
        for character in self.characters.values_mut() {
            character.lose_ground(id);
        }
        for body in entity.bodies.into_iter().flatten().chain(tiles) {
            self.covers.remove(&body);
            self.jolt.remove(body);
        }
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

    /// The Jolt body of a dynamic body.
    fn dynamic(&self, id: Id) -> Result<BodyId, Error> {
        let entity = self.entity(id)?;
        let body = entity.body().filter(|_| entity.kind == Kind::Dynamic);
        body.ok_or(Error::Unknown(id))
    }

    pub(crate) fn body(&self, id: Id) -> Option<BodyState> {
        let entity = self.entities.get(&id)?;
        let (position, rotation, velocity, spin, sleeping) = match (&entity.parts, entity.body()) {
            (None, Some(body)) => {
                let state = self.jolt.state(body);
                (
                    vec3(state.position),
                    Quat::from_xyzw(state.rotation),
                    vec3(state.velocity),
                    vec3(state.spin),
                    entity.kind == Kind::Dynamic && state.active == 0,
                )
            }
            (Some(parts), _) => (parts.at.0, parts.at.1, Vec3::ZERO, Vec3::ZERO, false),
            // Ground is where its tiles were put.
            (None, None) => (Vec3::ZERO, Quat::IDENTITY, Vec3::ZERO, Vec3::ZERO, false),
        };
        Some(BodyState {
            transform: Transform::new(position, rotation, entity.scale),
            velocity: entity.drive.unwrap_or(velocity),
            angular_velocity: entity.spin.unwrap_or(spin),
            sleeping,
        })
    }

    pub(crate) fn velocity(&self, id: Id) -> Option<Vec3> {
        match self.entities.get(&id)?.kind {
            Kind::Static | Kind::Sensor => None,
            Kind::Character => {
                let fall = self.config.gravity.y * self.dt;
                Some(self.characters.get(&id)?.velocity(fall))
            }
            Kind::Dynamic | Kind::Kinematic => Some(self.body(id)?.velocity),
        }
    }

    pub(crate) fn set_velocity(&mut self, id: Id, velocity: Vec3) -> Result<(), Error> {
        if !finite(velocity) {
            return Err(Error::Invalid("velocity"));
        }
        match self.entity(id)?.kind {
            Kind::Dynamic => {
                let body = self.dynamic(id)?;
                let spin = self.jolt.state(body).spin;
                self.stir(&[id]);
                self.jolt.set_velocity(body, velocity.to_array(), spin);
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

    pub(crate) fn set_sleep(&mut self, id: Id, speed: f32, after: f32) -> Result<(), Error> {
        if ![speed, after].iter().all(|x| x.is_finite() && *x >= 0.0) {
            return Err(Error::Invalid("sleep"));
        }
        self.dynamic(id)?;
        if let Some(sleep) = self.entities.get_mut(&id).and_then(|e| e.sleep.as_mut()) {
            sleep.set(speed, after);
        }
        Ok(())
    }

    pub(crate) fn set_damping(&mut self, id: Id, linear: f32, angular: f32) -> Result<(), Error> {
        if ![linear, angular].iter().all(|d| d.is_finite() && *d >= 0.0) {
            return Err(Error::Invalid("damping"));
        }
        let body = self.dynamic(id)?;
        self.damping.insert(id, [linear, angular]);
        let [linear, angular] = [linear, angular].map(|d| damped(d, self.dt));
        self.jolt.set_damping(body, linear, angular);
        Ok(())
    }

    pub(crate) fn set_angular_velocity(&mut self, id: Id, velocity: Vec3) -> Result<(), Error> {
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
        let spin = unlocked(velocity, self.entity(id)?.locked_rotation);
        let along = self.jolt.state(body).velocity;
        self.stir(&[id]);
        self.jolt.set_velocity(body, along, spin.to_array());
        Ok(())
    }

    fn impulse(&mut self, id: Id, impulse: Vec3, at: Option<Vec3>) -> Result<(), Error> {
        if !finite(impulse) || at.is_some_and(|at| !finite(at)) {
            return Err(Error::Invalid("impulse"));
        }
        let body = self.dynamic(id)?;
        self.stir(&[id]);
        self.jolt
            .impulse(body, impulse.to_array(), at.map(Vec3::to_array));
        Ok(())
    }

    pub(crate) fn apply_impulse(&mut self, id: Id, impulse: Vec3) -> Result<(), Error> {
        self.impulse(id, impulse, None)
    }

    pub(crate) fn apply_impulse_at(
        &mut self,
        id: Id,
        impulse: Vec3,
        at: Vec3,
    ) -> Result<(), Error> {
        self.impulse(id, impulse, Some(at))
    }

    pub(crate) fn apply_turn(&mut self, id: Id, impulse: Vec3) -> Result<(), Error> {
        if !finite(impulse) {
            return Err(Error::Invalid("impulse"));
        }
        let body = self.dynamic(id)?;
        self.stir(&[id]);
        self.jolt.turning_impulse(body, impulse.to_array());
        Ok(())
    }

    pub(crate) fn add_force(&mut self, id: Id, force: Vec3, at: Option<Vec3>) -> Result<(), Error> {
        if !finite(force) || at.is_some_and(|at| !finite(at)) {
            return Err(Error::Invalid("force"));
        }
        let body = self.dynamic(id)?;
        self.stir(&[id]);
        self.jolt
            .force(body, force.to_array(), at.map(Vec3::to_array));
        Ok(())
    }

    pub(crate) fn add_torque(&mut self, id: Id, torque: Vec3) -> Result<(), Error> {
        if !finite(torque) {
            return Err(Error::Invalid("force"));
        }
        let body = self.dynamic(id)?;
        self.stir(&[id]);
        self.jolt.torque(body, torque.to_array());
        Ok(())
    }

    pub(crate) fn mass(&self, id: Id) -> Option<f32> {
        let body = self.dynamic(id).ok()?;
        Some(self.jolt.mass(body))
    }

    pub(crate) fn set_transform(
        &mut self,
        id: Id,
        position: Vec3,
        turn: Quat,
    ) -> Result<(), Error> {
        if self.entity(id)?.kind != Kind::Kinematic {
            return self.teleport(id, position, turn);
        }
        if !finite(position) {
            return Err(Error::Invalid("transform"));
        }
        if let Some(entity) = self.entities.get_mut(&id) {
            entity.target = Some((position.to_array(), turned(turn)));
        }
        Ok(())
    }

    pub(crate) fn teleport(&mut self, id: Id, position: Vec3, turn: Quat) -> Result<(), Error> {
        if !finite(position) {
            return Err(Error::Invalid("transform"));
        }
        self.entity(id)?;
        self.wake_neighbours(id);
        let Some(entity) = self.entities.get_mut(&id) else {
            return Err(Error::Unknown(id));
        };
        entity.target = None;
        if let Some(parts) = &mut entity.parts {
            parts.at = (position, turn);
            for (n, body) in entity.bodies.iter().enumerate() {
                if let Some(body) = *body {
                    let (position, turn) = parts.place(n);
                    self.jolt.place(body, position.to_array(), turned(turn));
                }
            }
            return Ok(());
        }
        let moves = entity.moves();
        let Some(body) = entity.body() else {
            return Ok(());
        };
        self.jolt.place(body, position.to_array(), turned(turn));
        if let Some(character) = self.characters.get_mut(&id) {
            character.land_afresh();
        }
        if moves {
            self.stir(&[id]);
        }
        Ok(())
    }

    pub(crate) fn set_rotation_lock(&mut self, id: Id, locked: [bool; 3]) -> Result<(), Error> {
        let body = self.dynamic(id)?;
        let Some(entity) = self.entities.get_mut(&id) else {
            return Err(Error::Unknown(id));
        };
        entity.locked_rotation = locked;
        let free = dofs(entity.locked_translation, locked);
        let state = self.jolt.state(body);
        self.stir(&[id]);
        if free != 0 {
            self.jolt.set_dofs(body, free);
        }
        let spin = unlocked(vec3(state.spin), locked);
        self.jolt
            .set_velocity(body, state.velocity, spin.to_array());
        Ok(())
    }

    pub(crate) fn set_scale(&mut self, id: Id, scale: Vec3) -> Result<(), Error> {
        if !finite(scale) || scale.x == 0.0 || scale.y == 0.0 || scale.z == 0.0 {
            return Err(Error::Invalid("scale"));
        }
        let entity = self.entity(id)?;
        if entity.weighed {
            return Err(Error::Invalid("scale of a body with a mass frame"));
        }
        if entity.parts.is_some() {
            return Err(Error::Invalid("scale of a body of parts"));
        }
        let mut parts = Vec::new();
        let (shape, lift) = match (&entity.source, entity.body()) {
            (Some((source, at)), Some(_)) => {
                let at = Vec3::new(at.x * scale.x, at.y * scale.y, at.z * scale.z);
                let (shape, _) = Self::placed(source, scale, at, entity.kind, entity.centre, None)?;
                if !entity.middles.is_empty() {
                    parts = middles(source, scale, at)?;
                }
                (shape, 0.0)
            }
            _ => {
                let character = self.characters.get_mut(&id).ok_or(Error::Unknown(id))?;
                let lift = character.scale(scale);
                let (capsule, offset) = character.geometry();
                (Self::capsule(&capsule, offset)?, lift)
            }
        };
        let body = self.entity(id)?.body().ok_or(Error::Unknown(id))?;
        let entity = self.entity(id)?;
        let moves = entity.moves();
        self.wake_neighbours(id);
        let centre_of = |state: State| {
            let into = Quat::from_xyzw(state.rotation).conjugate();
            into.rotate_vec(vec3(state.centre) - vec3(state.position))
        };
        let before = centre_of(self.jolt.state(body));
        self.jolt.reshape(body, &shape);
        let moved = centre_of(self.jolt.state(body)) - before;
        self.reshaped(id, body, moved);
        if lift != 0.0 {
            let mut state = self.jolt.state(body);
            state.position[1] += lift;
            self.jolt.place(body, state.position, state.rotation);
        }
        if moves {
            self.stir(&[id]);
        }
        if let Some(entity) = self.entities.get_mut(&id) {
            entity.scale = scale;
            entity.outline = OnceLock::new();
            entity.middles = parts;
            if entity.swept.is_some() {
                entity.swept = Some((shape.clone(), thin(&shape)));
            }
        }
        Ok(())
    }

    fn move_kinematics(&mut self, dt: f32) {
        for id in &self.kinematics {
            let Some(entity) = self.entities.get_mut(id) else {
                continue;
            };
            let Some(body) = entity.body() else {
                continue;
            };
            if let Some((position, rotation)) = entity.target.take() {
                self.jolt.drive(body, position, rotation, dt);
                self.arrivals.push((body, position, rotation));
                entity.driven = true;
            } else if entity.drive.is_some() || entity.spin.is_some() {
                let state = self.jolt.state(body);
                let next = vec3(state.position) + entity.drive.unwrap_or(Vec3::ZERO) * dt;
                let mut turn = Quat::from_xyzw(state.rotation);
                if let Some(spin) = entity.spin {
                    let speed = spin.length();
                    if speed > 0.0 {
                        let by = Quat::from_axis_angle(spin * (1.0 / speed), speed * dt);
                        turn = (by * turn).normalize();
                    }
                }
                self.jolt.drive(body, next.to_array(), turned(turn), dt);
                self.arrivals.push((body, next.to_array(), turned(turn)));
                entity.driven = true;
            } else if entity.driven {
                self.jolt.set_velocity(body, [0.0; 3], [0.0; 3]);
                entity.driven = false;
            }
        }
    }

    /// The state of every body that can move, by id.
    fn states(&self) -> Vec<(Id, State)> {
        let (ids, bodies) = self.roster.get_or_init(|| {
            self.movers
                .iter()
                .filter_map(|&id| Some((id, self.entities.get(&id)?.body()?)))
                .unzip()
        });
        let mut states = Vec::new();
        self.jolt.states(bodies, &mut states);
        ids.iter().copied().zip(states).collect()
    }

    pub(crate) fn step(&mut self, dt: f32) -> Result<(), Error> {
        if !(dt.is_finite() && dt > 0.0) {
            return Err(Error::Invalid("time step"));
        }
        self.events = std::mem::take(&mut self.removed);
        if dt != self.dt {
            self.redamp(dt);
        }
        self.dt = dt;
        self.move_kinematics(dt);
        crate::character::step_characters(self, dt);
        crate::vehicle::step_vehicles(self, dt);
        self.before = self.states();
        let full = self.jolt.step(dt);
        // Jolt integrates them towards their place and misses it by a rounding, which what is
        // kept of a world cannot hold.
        for (body, position, rotation) in self.arrivals.drain(..) {
            self.jolt.place(body, position, rotation);
        }
        self.after = self.states();
        self.note_contacts(dt);
        self.hold_back();
        crate::character::character_contacts(self);
        self.note_sensors();
        self.break_joints();
        // Each pair's own events keep their order.
        self.events.sort_by_key(ContactEvent::pair);
        self.rest(dt);
        if full != 0 {
            return Err(Error::Invalid("the Jolt world ran out of room"));
        }
        Ok(())
    }

    /// The two entities of a pair in the order events report them, and whether
    /// the first is a sensor.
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

    /// Whether something is moving, so that Jolt reports what it touches.
    fn awake(&self, id: Id) -> bool {
        state_of(&self.after, id).is_some_and(|state| state.active != 0)
    }

    /// How fast a body moved at a point before the step.
    fn moved_at(&self, id: Id, point: Vec3) -> Vec3 {
        state_of(&self.before, id).map_or(Vec3::ZERO, |before| {
            let spin = vec3(before.spin);
            vec3(before.velocity) + spin.cross(point - vec3(before.centre))
        })
    }

    /// Begin and end events from what Jolt saw in the step.
    fn note_contacts(&mut self, dt: f32) {
        let mut seen = HashSet::new();
        let mut fresh: Vec<((Id, Id), Contact)> = Vec::new();
        // Characters find out what they touch by their distance, and by what struck them.
        let mut struck: BTreeMap<(Id, Id), f32> = BTreeMap::new();
        for contact in self.jolt.contacts() {
            if contact.a == contact.b {
                continue;
            }
            let ours = |id| self.characters.contains_key(&id);
            if ours(contact.a) || ours(contact.b) {
                if -contact.depth <= TOUCHING {
                    for (own, other) in [(contact.a, contact.b), (contact.b, contact.a)] {
                        if ours(own) {
                            *struck.entry((own, other)).or_default() += contact.impulse;
                        }
                    }
                }
                continue;
            }
            let pair = (contact.a.min(contact.b), contact.a.max(contact.b));
            if self.touching.contains_key(&pair) {
                if contact.depth >= -PARTED {
                    seen.insert(pair);
                }
            } else {
                fresh.push((pair, *contact));
            }
        }
        self.struck.clear();
        for ((own, other), impulse) in struck {
            let by = self.struck.entry(own).or_default();
            by.push((Meets::Part(other, 0), impulse));
        }
        // Jolt's threads report in any order, and sums must not depend on it.
        fresh.sort_unstable_by_key(|(pair, c)| (*pair, c.a, c.b, c.sub_a, c.sub_b, c.added));
        for group in fresh.chunk_by(|x, y| x.0 == y.0) {
            let pair = group[0].0;
            let mut counts = false;
            let mut deepest = f32::NEG_INFINITY;
            let (mut point, mut normal) = (Vec3::ZERO, Vec3::ZERO);
            let (mut impulse, mut closing) = (0.0, 0.0_f32);
            for (_, contact) in group {
                let at = vec3(contact.point);
                // From the first of the pair towards the second.
                let towards = vec3(contact.normal) * if contact.a == pair.0 { 1.0 } else { -1.0 };
                let speed = (self.moved_at(pair.0, at) - self.moved_at(pair.1, at))
                    .dot(towards)
                    .max(0.0);
                counts |= -contact.depth <= TOUCHING.max(speed * dt);
                // Jolt estimates each manifold as if it alone had to stop the body.
                impulse = f32::max(impulse, contact.impulse);
                closing = closing.max(speed);
                if contact.depth > deepest {
                    deepest = contact.depth;
                    (point, normal) = (at, towards);
                }
            }
            if !counts {
                continue;
            }
            seen.insert(pair);
            self.touching.insert(pair, false);
            let (a, b) = pair;
            self.events.push(ContactEvent::Begin {
                a,
                b,
                sensor: false,
                point,
                normal,
                impulse,
                closing,
            });
        }
        // What was not seen has parted, unless both sleep or are fixed: Jolt does not look at
        // those.
        let stirring = self.after.iter().any(|(_, state)| state.active != 0);
        let parted: Vec<(Id, Id)> = self
            .touching
            .iter()
            .filter(|_| stirring)
            .filter(|&(&(a, b), &sensor)| {
                // What characters touch is for `character_contacts` to say.
                let ours = self.characters.contains_key(&a) || self.characters.contains_key(&b);
                !sensor && !ours && !seen.contains(&(a, b)) && (self.awake(a) || self.awake(b))
            })
            .map(|(&pair, _)| pair)
            .collect();
        for (a, b) in parted {
            self.touching.remove(&(a, b));
            self.events.push(ContactEvent::End {
                a,
                b,
                sensor: false,
            });
        }
    }

    /// Jolt has sensors of its own, which lose what falls asleep in them. Each is instead asked
    /// what overlaps it.
    fn note_sensors(&mut self) {
        let sensors: Vec<Id> = self.sensors.iter().copied().collect();
        for sensor in sensors {
            let Some(entity) = self.entities.get(&sensor) else {
                continue;
            };
            let (Some((source, at)), Some(body)) = (&entity.source, entity.body()) else {
                continue;
            };
            let scale = entity.scale;
            let at = Vec3::new(at.x * scale.x, at.y * scale.y, at.z * scale.z);
            let Ok((shape, _)) = Self::placed(source, scale, at, Kind::Sensor, None, None) else {
                continue;
            };
            let state = self.jolt.state(body);
            let ignore = [sensor];
            let filter = Filter {
                ignore: &ignore,
                layers: self.config.layers.row(entity.layer),
                sensors: false,
                fixed_only: false,
            };
            let inside: Vec<Id> = self
                .jolt
                .overlap(&shape, state.position, state.rotation, &filter)
                .into_iter()
                .filter(|other| self.entities.get(other).is_some_and(Entity::moves))
                .collect();
            let events = &mut self.events;
            self.touching.retain(|&(a, b), &mut is_sensor| {
                let gone = is_sensor && a == sensor && !inside.contains(&b);
                if gone {
                    events.push(ContactEvent::End { a, b, sensor: true });
                }
                !gone
            });
            for other in inside {
                let (pair, _) = self.pair(sensor, other);
                if self.touching.insert(pair, true).is_none() {
                    self.events.push(ContactEvent::Begin {
                        a: pair.0,
                        b: pair.1,
                        sensor: true,
                        point: Vec3::ZERO,
                        normal: Vec3::ZERO,
                        impulse: 0.0,
                        closing: 0.0,
                    });
                }
            }
        }
    }

    /// Whether this is fixed and made of triangles.
    fn surface(&self, id: Id) -> Option<Surface> {
        let ground = self.grounds.contains_key(&id);
        let own = self.entities.get(&id).and_then(|e| e.surface);
        own.or(ground.then_some(Surface::Ground))
    }

    /// Stops bodies that crossed fixed things in the last step by putting each
    /// back along its way, as on Rapier.
    fn hold_back(&mut self) {
        let mut moves = Vec::new();
        for &(id, now) in self.after.iter().filter(|(_, state)| state.active != 0) {
            let Some(entity) = self.entities.get(&id) else {
                continue;
            };
            let Some(body) = entity.body().filter(|_| entity.kind == Kind::Dynamic) else {
                continue;
            };
            if self.surfaces == 0 && entity.middles.is_empty() && entity.swept.is_none() {
                continue;
            }
            let Some(&before) = state_of(&self.before, id) else {
                continue;
            };
            let filter = Filter {
                ignore: &[],
                layers: self.config.layers.row(entity.layer),
                sensors: false,
                fixed_only: true,
            };
            let mut reach = 1.0_f32;
            // How it has to move to get out of ground that it has all but sunk into.
            let mut buried = None;
            // What faces a body that may not go on at all.
            let mut stuck = None;
            // How far along its way a body may go that meets something at `met`.
            let short_of = |met: f32, travel: f32| (met - 0.01).max(0.0) / travel;
            let (from, to) = (vec3(before.centre), vec3(now.centre));
            let way = to - from;
            let travel = way.length();
            if self.surfaces > 0
                && travel > 0.0
                && let Some(hit) = self.jolt.cast_ray(before.centre, way.to_array(), &filter)
                && hit.distance > 0.0
            {
                let held = match self.surface(hit.user) {
                    Some(Surface::Walls) => true,
                    Some(Surface::Ground) => way.y < 0.0,
                    None => false,
                };
                if held {
                    reach = reach.min(short_of(hit.distance, travel));
                    buried = (hit.distance <= 0.01).then(|| (vec3(hit.normal), hit.distance));
                }
            }
            let was = (vec3(before.position), Quat::from_xyzw(before.rotation));
            let is = (vec3(now.position), Quat::from_xyzw(now.rotation));
            // A fast single shape, against what is fixed: only an approach that could take it
            // through, not what grazes the ground it slides on.
            if let Some((shape, thin)) = &entity.swept {
                // Of the centre of mass: turning alone moves the body's origin too.
                if travel > 0.5 * thin
                    && let Some(hit) = self.jolt.cast_shape(
                        shape,
                        before.position,
                        before.rotation,
                        way.to_array(),
                        &filter,
                    )
                    && hit.distance > 0.0
                    && -way.dot(vec3(hit.normal)) > 0.5 * thin
                    // Ground holds nothing that comes up through it.
                    && (way.y < 0.0 || self.surface(hit.user) != Some(Surface::Ground))
                {
                    reach = reach.min(short_of(hit.distance, travel));
                    if hit.distance <= 0.01 {
                        stuck = Some(vec3(hit.normal));
                    }
                }
            }
            for &(middle, part) in &entity.middles {
                let from = was.0 + was.1.rotate_vec(middle);
                let way = is.0 + is.1.rotate_vec(middle) - from;
                let travel = way.length();
                // Half the thinnest way through a part that rubble has.
                if travel <= 0.05 {
                    continue;
                }
                // A ray from inside a solid meets it at once: nothing to keep.
                if let Some(hit) = self.jolt.cast_ray(from.to_array(), way.to_array(), &filter)
                    && hit.distance > 0.0
                {
                    // As far short as the part reaches ahead of its middle.
                    reach = reach.min(short_of(hit.distance - part, travel));
                    if hit.distance - part <= 0.01 {
                        stuck = Some(vec3(hit.normal));
                    }
                }
            }
            if reach < 1.0 {
                let turn = was.1.slerp(is.1, reach);
                let centre = was.1.conjugate().rotate_vec(from - was.0);
                let middle = from + way * reach;
                // Its speed stays, so that the next step's contacts stop it and report the
                // blow. But one that is held where it was would gather speed for ever, so it
                // loses what goes into the surface. Jolt cannot push out what is half through a
                // triangle, so that is lifted to where it can.
                let mut position = middle - turn.rotate_vec(centre);
                if let Some((normal, depth)) = buried {
                    let [low, high] = self.jolt.bounds(body);
                    let thin = (0..3).fold(f32::INFINITY, |t, a| t.min((high[a] - low[a]) / 2.0));
                    position += normal * (thin - depth).max(0.0);
                }
                let stopped = buried.map(|(normal, _)| normal).or(stuck).map(|normal| {
                    let along = vec3(now.velocity);
                    (along - normal * along.dot(normal).min(0.0), now.spin)
                });
                moves.push((body, position, turn, stopped));
            }
        }
        for (body, position, turn, stopped) in moves {
            self.jolt.place(body, position.to_array(), turned(turn));
            if let Some((velocity, spin)) = stopped {
                self.jolt.set_velocity(body, velocity.to_array(), spin);
            }
        }
    }

    pub(crate) fn events(&self) -> &[ContactEvent] {
        &self.events
    }

    /// A hash of every body's position and motion, for comparing two runs.
    pub(crate) fn state_hash(&self) -> u64 {
        let mut hash = 0xcbf2_9ce4_8422_2325_u64;
        let mut mix = |value: u64| {
            for byte in value.to_le_bytes() {
                hash = (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3);
            }
        };
        for (&id, entity) in &self.entities {
            let Some(body) = entity.body() else {
                continue;
            };
            let state = self.jolt.state(body);
            mix(id);
            let values = state
                .position
                .into_iter()
                .chain(state.rotation)
                .chain(state.velocity)
                .chain(state.spin);
            for value in values {
                mix(u64::from(value.to_bits()));
            }
        }
        hash
    }
}
