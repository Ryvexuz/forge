//! The world: all bodies, colliders, joints and contacts, and what a game does with them.
//!
//! Bodies, colliders and contacts each lie in one array, and what was removed leaves a free place for
//! the next. A place counts how often it changed hands, and is taken while that number is odd, so an
//! old id finds nothing.

mod change;
mod check;
mod contacts;
mod joints;
mod jumps;
mod passing;
mod sleep;
mod step;
#[cfg(test)]
mod tests;

use threads::Pool;

use crate::NONE;
use crate::bits::Bits;
use crate::body::{Body, BodyId, Kind, flag};
use crate::broad::Broad;
use crate::collider::{Collider, ColliderId, Filter, Material};
use crate::contact::{Contact, SurfaceContact};
use crate::events::{Event, Pair};
use crate::graph::Graph;
use crate::island::Islands;
use crate::joint::{Joint, JointError};
use crate::math::{Aabb, Mat3, Pose, Quat, Vec3, usable_vec};
use crate::query::Space;
use crate::shape::{Mass, Shape, ShapeError};
use crate::step::Step;
use crate::tuning;
use passing::Passing;

pub use joints::{JointId, NewJoint};
pub use step::Times;

#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    pub gravity: Vec3,
    /// Who computes. The result is the same for any number of threads.
    pub pool: Pool,
    /// More is stiffer and slower.
    pub substeps: u32,
    /// Whether anything ever sleeps.
    pub sleep: bool,
    /// Whether single bodies rest in a heap in which others still move, and only those near a hit wake
    /// when it sleeps. Without it a heap sleeps and wakes as one, and one piece that never comes to rest
    /// keeps all of it awake.
    pub rest_alone: bool,
    /// Bodies that there is room for from the start. There can be more, but making room for them copies
    /// all that are there.
    pub room: usize,
    /// Whether what is fast for its size is stopped at what stands in its way.
    pub sweep: bool,
    /// Fastest that anything moves, in metres per second; what would be faster is slowed down to it.
    /// At most 100,000.
    pub most_speed: f32,
    /// Whether each step notes how long its parts take, for [`World::times`] and [`World::solver_times`].
    /// To ask the clock that often takes half as long as all else in a step with a single body.
    pub times: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            gravity: Vec3::new(0.0, -9.81, 0.0),
            pool: Pool::one(),
            substeps: 4,
            sleep: true,
            rest_alone: true,
            room: 0,
            sweep: true,
            most_speed: tuning::MOST_SPEED,
            times: false,
        }
    }
}

/// A body to be added. It weighs what its colliders weigh.
#[derive(Debug, Clone, PartialEq)]
pub struct NewBody {
    pub kind: Kind,
    pub pose: Pose,
    /// Of its centre of mass.
    pub velocity: Vec3,
    pub spin: Vec3,
    pub gravity_scale: f32,
    pub linear_damping: f32,
    pub angular_damping: f32,
    /// World axes it may not move along (1, 2, 4) and turn about (8, 16, 32).
    pub locked: u32,
    pub may_sleep: bool,
    pub sleep_speed: f32,
    pub sleep_after: f32,
    /// Swept against what moves too.
    pub bullet: bool,
    pub user: u64,
}

impl Default for NewBody {
    fn default() -> Self {
        Self {
            kind: Kind::Static,
            pose: Pose::IDENTITY,
            velocity: Vec3::ZERO,
            spin: Vec3::ZERO,
            gravity_scale: 1.0,
            linear_damping: 0.0,
            angular_damping: 0.0,
            locked: 0,
            may_sleep: true,
            sleep_speed: 0.05,
            sleep_after: 0.5,
            bullet: false,
            user: 0,
        }
    }
}

/// How heavy a collider makes its body.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Weight {
    /// Kilograms for each cubic metre.
    Density(f32),
    /// Kilograms, spread as if it were solid.
    Mass(f32),
    Exact(Mass),
}

/// A collider to be added.
#[derive(Debug, Clone, PartialEq)]
pub struct NewCollider {
    /// In the space of the body.
    pub shape: Shape,
    pub weight: Weight,
    pub material: Material,
    /// What the numbers stand for that a mesh or ground gives its triangles, instead of `material`.
    /// The last one also stands for numbers that are too high.
    pub materials: Vec<Material>,
    pub filter: Filter,
    pub sensor: bool,
    pub user: u64,
}

impl NewCollider {
    /// As heavy as water.
    pub fn new(shape: Shape) -> Self {
        Self {
            shape,
            weight: Weight::Density(1000.0),
            material: Material::default(),
            materials: Vec::new(),
            filter: Filter::default(),
            sensor: false,
            user: 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// The id names nothing, or nothing any more.
    Unknown,
    /// This cannot be used.
    Invalid(&'static str),
    Shape(ShapeError),
    Joint(JointError),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unknown => f.write_str("there is nothing with this id"),
            Self::Invalid(what) => write!(f, "invalid {what}"),
            Self::Shape(error) => error.fmt(f),
            Self::Joint(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for Error {}

impl From<ShapeError> for Error {
    fn from(error: ShapeError) -> Self {
        Self::Shape(error)
    }
}

/// Fails unless `fine`.
fn need(fine: bool, what: &'static str) -> Result<(), Error> {
    fine.then_some(()).ok_or(Error::Invalid(what))
}

/// A copy goes on exactly as the original would.
#[derive(Debug, Clone)]
pub struct World {
    config: Config,
    bodies: Vec<Body>,
    free_bodies: Vec<u32>,
    colliders: Vec<Collider>,
    free_colliders: Vec<u32>,
    contacts: Vec<Contact>,
    free_contacts: Vec<u32>,
    /// Lists of contacts with surfaces that ended, for those to come.
    #[expect(clippy::vec_box, reason = "a contact takes the box as it is")]
    spare: Vec<Box<SurfaceContact>>,
    joints: Vec<Joint>,
    free_joints: Vec<u32>,
    /// The awake bodies. During a step their numbers rise.
    awake: Vec<u32>,
    awake_sorted: bool,
    /// Contacts with a body that is awake.
    awake_contacts: Bits,
    /// Contacts to look at once although both bodies may sleep, because somebody moved one of them.
    looked_at: Vec<u32>,
    /// Contacts of which it is known what they carried when one of their bodies began to rest alone.
    rested: Bits,
    islands: Islands,
    broad: Broad,
    graph: Graph,
    events: Vec<Event>,
    /// What happened between two steps, for the next one to tell.
    waiting: Vec<Event>,
    /// Which events tell of contacts that began in this step, and which contacts.
    begun: Vec<(u32, u32)>,
    /// Where kinematic bodies have to be at the end of the next step, and those that were carried in
    /// the last one.
    going: Vec<(BodyId, Pose)>,
    went: Vec<BodyId>,
    /// What [`World::press`] gives in the next step, and what it gave in the last one, by body.
    pressing: Vec<(BodyId, Vec3, Vec3)>,
    pressed: Vec<(BodyId, Vec3, Vec3)>,
    /// A step goes on.
    stepping: bool,
    /// Bodies with joints that somebody put somewhere else since the last step.
    jumped: Vec<BodyId>,
    /// Joints whose ends somebody put apart, and the seconds they still have to close gently.
    torn: Vec<(u32, f32)>,
    /// Bodies that get up, while [`World::rouse`] is at it.
    rising: Vec<u32>,
    passing: Passing,
    /// Joints that gave way in this step, with the force and torque that they held.
    broken: Vec<(u32, f32, f32)>,
    /// How long the last step was.
    dt: f32,
    times: Times,
    scratch: step::Scratch,
}

impl World {
    pub fn new(config: Config) -> Result<Self, Error> {
        need(usable_vec(config.gravity), "gravity")?;
        need((1..=64).contains(&config.substeps), "number of substeps")?;
        need(
            config.most_speed > 0.0 && config.most_speed <= 1e5,
            "top speed",
        )?;
        need(config.room <= 1 << 24, "room")?;
        let room = config.room;
        Ok(Self {
            config,
            bodies: Vec::with_capacity(room),
            free_bodies: Vec::new(),
            colliders: Vec::with_capacity(room),
            free_colliders: Vec::new(),
            // About as many as in a heap of boxes.
            contacts: Vec::with_capacity(4 * room),
            free_contacts: Vec::new(),
            spare: Vec::new(),
            joints: Vec::new(),
            free_joints: Vec::new(),
            awake: Vec::with_capacity(room),
            awake_sorted: true,
            awake_contacts: Bits::default(),
            looked_at: Vec::new(),
            rested: Bits::default(),
            islands: Islands::default(),
            broad: Broad::new(),
            graph: Graph::default(),
            events: Vec::new(),
            waiting: Vec::new(),
            begun: Vec::new(),
            going: Vec::new(),
            went: Vec::new(),
            pressing: Vec::new(),
            pressed: Vec::new(),
            stepping: false,
            jumped: Vec::new(),
            torn: Vec::new(),
            rising: Vec::new(),
            passing: Passing::default(),
            broken: Vec::new(),
            dt: 0.0,
            times: Times::default(),
            scratch: step::Scratch::default(),
        })
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    /// Others compute from now on. That changes nothing else.
    pub fn set_pool(&mut self, pool: Pool) {
        self.config.pool = pool;
    }

    /// Whether what is fast is stopped at what stands in its way, from the next step on.
    pub fn set_sweep(&mut self, sweep: bool) {
        self.config.sweep = sweep;
    }

    /// What a step of `dt` seconds is told.
    fn told(&self, dt: f32) -> Step {
        let config = &self.config;
        Step {
            most_speed: config.most_speed,
            ..Step::new(dt, config.substeps, config.gravity)
        }
    }

    /// Wakes everything, because everything falls another way.
    pub fn set_gravity(&mut self, gravity: Vec3) -> Result<(), Error> {
        need(usable_vec(gravity), "gravity")?;
        self.config.gravity = gravity;
        for body in 0..self.bodies.len() as u32 {
            if self.bodies[body as usize].generation % 2 == 1 {
                self.stir(body);
            }
        }
        Ok(())
    }

    pub fn body(&self, id: BodyId) -> Option<&Body> {
        let body = self.bodies.get(id.index());
        body.filter(|body| body.generation == id.generation)
    }

    pub fn collider(&self, id: ColliderId) -> Option<&Collider> {
        let collider = self.colliders.get(id.index());
        collider.filter(|collider| collider.generation == id.generation)
    }

    /// All bodies, in an order that depends only on how they were added and removed.
    pub fn bodies(&self) -> impl Iterator<Item = (BodyId, &Body)> {
        let all = self.bodies.iter().enumerate();
        all.filter(|(_, body)| body.generation % 2 == 1)
            .map(|(index, body)| (self.body_id(index as u32), body))
    }

    /// Those that move or could any moment.
    pub fn awake(&self) -> impl Iterator<Item = BodyId> {
        self.awake.iter().map(|&body| self.body_id(body))
    }

    /// The body that a collider belongs to.
    pub fn owner(&self, id: ColliderId) -> Option<BodyId> {
        self.collider(id)
            .map(|collider| self.body_id(collider.body))
    }

    pub fn colliders_of(&self, id: BodyId) -> impl Iterator<Item = ColliderId> {
        let colliders = self.body(id).map_or(&[][..], |body| &body.colliders);
        colliders.iter().map(|&collider| self.collider_id(collider))
    }

    /// Everything that touches a body, with the points and impulses of the last step.
    pub fn contacts_of(&self, id: BodyId) -> impl Iterator<Item = &Contact> {
        let contacts = self.body(id).map_or(&[][..], |body| &body.contacts);
        let all = contacts
            .iter()
            .map(|&contact| &self.contacts[contact as usize]);
        all.filter(|contact| contact.is_touching())
    }

    /// Every pair that touches.
    pub fn touching(&self) -> impl Iterator<Item = Pair> {
        let all = (0..self.contacts.len() as u32).filter(|&index| {
            let contact = &self.contacts[index as usize];
            contact.colliders[0] != NONE && contact.is_touching()
        });
        all.map(|index| self.pair(index))
    }

    /// What the last step told.
    pub fn events(&self) -> &[Event] {
        &self.events
    }

    pub(crate) fn body_id(&self, index: u32) -> BodyId {
        let generation = self.bodies[index as usize].generation;
        BodyId { index, generation }
    }

    /// To ask what is where. It knows colliders by number; [`World::collider_id`] has their ids.
    pub fn space(&self) -> Space<'_> {
        Space {
            colliders: &self.colliders,
            bodies: &self.bodies,
            broad: &self.broad,
        }
    }

    /// The id of the collider with this number.
    pub fn collider_id(&self, index: u32) -> ColliderId {
        let generation = self.colliders[index as usize].generation;
        ColliderId { index, generation }
    }

    fn find_body(&self, id: BodyId) -> Result<u32, Error> {
        self.body(id).map(|_| id.index).ok_or(Error::Unknown)
    }

    fn find_collider(&self, id: ColliderId) -> Result<u32, Error> {
        self.collider(id).map(|_| id.index).ok_or(Error::Unknown)
    }
}

/// Puts something into a free place, or a new one, and says where. `generation` finds the number of
/// a place, which has to go up.
fn place<T>(all: &mut Vec<T>, free: &mut Vec<u32>, new: T) -> Result<u32, Error> {
    if let Some(index) = free.pop() {
        all[index as usize] = new;
        return Ok(index);
    }
    let index = u32::try_from(all.len()).ok().filter(|&index| index != NONE);
    all.push(new);
    index.ok_or(Error::Invalid("number of things"))
}
