//! The world the game sees, and behind it the engine that simulates it.

use crate::jolt::Jolt;
use crate::rapier::Rapier;
use crate::types::*;
use crate::{GroundTile, Post, VehicleMotion};
use foundation::quat::Quat;
use foundation::vec::Vec3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Static,
    Dynamic,
    Kinematic,
    Sensor,
    Character,
}

/// A simulated world.
pub struct World(Inner);

enum Inner {
    Rapier(Box<Rapier>),
    Jolt(Box<Jolt>),
}

macro_rules! each {
    ($self:ident, $world:ident => $call:expr) => {
        match &$self.0 {
            Inner::Rapier($world) => $call,
            Inner::Jolt($world) => $call,
        }
    };
}

macro_rules! each_mut {
    ($self:ident, $world:ident => $call:expr) => {
        match &mut $self.0 {
            Inner::Rapier($world) => $call,
            Inner::Jolt($world) => $call,
        }
    };
}

impl World {
    pub fn new(config: Config) -> Result<Self, Error> {
        Ok(Self(match config.engine {
            Engine::Rapier => Inner::Rapier(Box::new(Rapier::new(config)?)),
            Engine::Jolt => Inner::Jolt(Box::new(Jolt::new(config)?)),
        }))
    }

    /// Every id in the world, ascending.
    pub fn ids(&self) -> impl Iterator<Item = Id> + '_ {
        each!(self, w => Box::new(w.ids()) as Box<dyn Iterator<Item = Id> + '_>)
    }

    /// All pairs that touch now, without those of sensors.
    pub fn touching(&self) -> impl Iterator<Item = (Id, Id)> + '_ {
        each!(self, w => Box::new(w.touching()) as Box<dyn Iterator<Item = (Id, Id)> + '_>)
    }

    pub fn config(&self) -> &Config {
        each!(self, w => w.config())
    }

    pub fn contains(&self, id: Id) -> bool {
        each!(self, w => w.contains(id))
    }

    /// Adds a body under the caller's id.
    pub fn add(&mut self, id: Id, spec: &BodySpec) -> Result<(), Error> {
        each_mut!(self, w => w.add(id, spec))
    }

    /// Adds a static body with a collider of its own for each part of a
    /// compound shape, so that parts can be taken away without building the
    /// rest again. It is one body to everything else: one id, and one begin
    /// and end of contact with whatever touches any of it.
    pub fn add_parts(&mut self, id: Id, spec: &BodySpec) -> Result<(), Error> {
        each_mut!(self, w => w.add_parts(id, spec))
    }

    /// Takes parts away from a body made with [`World::add_parts`], named by
    /// their places in the compound it was added with. Ones already gone are
    /// passed over. Taking the last is an error: remove the body instead.
    pub fn remove_parts(&mut self, id: Id, parts: &[usize]) -> Result<(), Error> {
        each_mut!(self, w => w.remove_parts(id, parts))
    }

    /// Removes a body, character or vehicle with its joints. Contacts it was in
    /// end at the next step.
    pub fn remove(&mut self, id: Id) -> Result<(), Error> {
        each_mut!(self, w => w.remove(id))
    }

    pub fn body(&self, id: Id) -> Option<BodyState> {
        each!(self, w => w.body(id))
    }

    /// The velocity of something physics can move: `None` for static bodies and
    /// sensors. For a character this is its own movement, without that of the
    /// ground it rides, so that handing it back changes nothing.
    pub fn velocity(&self, id: Id) -> Option<Vec3> {
        each!(self, w => w.velocity(id))
    }

    /// Sets the velocity of a dynamic body, or the velocity that carries a
    /// kinematic body from now on. A character walks at the horizontal part
    /// until told otherwise, and leaves the next step at exactly the vertical
    /// part: a jump pad says it once, a ladder every step.
    pub fn set_velocity(&mut self, id: Id, velocity: Vec3) -> Result<(), Error> {
        each_mut!(self, w => w.set_velocity(id, velocity))
    }

    /// Sets [`BodySpec::sleep_speed`] and [`BodySpec::sleep_after`] of a dynamic body that can sleep.
    /// It does not wake it.
    pub fn set_sleep(&mut self, id: Id, speed: f32, after: f32) -> Result<(), Error> {
        each_mut!(self, w => w.set_sleep(id, speed, after))
    }

    /// Sets how much air brakes a dynamic body, as in [`BodySpec`]. It does not wake it.
    pub fn set_damping(&mut self, id: Id, linear: f32, angular: f32) -> Result<(), Error> {
        each_mut!(self, w => w.set_damping(id, linear, angular))
    }

    /// Sets the turn rate of a dynamic body, or the rate at which a kinematic
    /// body turns about its origin from now on, in radians per second about
    /// the world axes.
    pub fn set_angular_velocity(&mut self, id: Id, velocity: Vec3) -> Result<(), Error> {
        each_mut!(self, w => w.set_angular_velocity(id, velocity))
    }

    /// Pushes a dynamic body at its centre of mass, in newton seconds.
    pub fn apply_impulse(&mut self, id: Id, impulse: Vec3) -> Result<(), Error> {
        each_mut!(self, w => w.apply_impulse(id, impulse))
    }

    /// The same at some point of the world, which also turns the body.
    pub fn apply_impulse_at(&mut self, id: Id, impulse: Vec3, at: Vec3) -> Result<(), Error> {
        each_mut!(self, w => w.apply_impulse_at(id, impulse, at))
    }

    /// Turns a dynamic body about its centre of mass, in newton metre seconds.
    pub fn apply_turn(&mut self, id: Id, impulse: Vec3) -> Result<(), Error> {
        each_mut!(self, w => w.apply_turn(id, impulse))
    }

    /// Pushes a dynamic body all through the next step, in newtons, as gravity does. Without a point
    /// of the world it is at the centre of mass.
    pub fn add_force(&mut self, id: Id, force: Vec3, at: Option<Vec3>) -> Result<(), Error> {
        each_mut!(self, w => w.add_force(id, force, at))
    }

    /// Turns a dynamic body about its centre of mass all through the next step, in newton metres.
    pub fn add_torque(&mut self, id: Id, torque: Vec3) -> Result<(), Error> {
        each_mut!(self, w => w.add_torque(id, torque))
    }

    /// Kilograms of a dynamic body.
    pub fn mass(&self, id: Id) -> Option<f32> {
        each!(self, w => w.mass(id))
    }

    /// Places an entity. A kinematic body travels there during the next step,
    /// pushing and carrying what is in the way; everything else jumps at once.
    /// The scale given when it was added is kept.
    pub fn set_transform(&mut self, id: Id, position: Vec3, turn: Quat) -> Result<(), Error> {
        each_mut!(self, w => w.set_transform(id, position, turn))
    }

    /// Moves an entity at once, without touching what lies between.
    pub fn teleport(&mut self, id: Id, position: Vec3, turn: Quat) -> Result<(), Error> {
        each_mut!(self, w => w.teleport(id, position, turn))
    }

    /// Forbids or allows a dynamic body to turn about each world axis. A turn
    /// under way about a locked axis stops.
    pub fn set_rotation_lock(&mut self, id: Id, locked: [bool; 3]) -> Result<(), Error> {
        each_mut!(self, w => w.set_rotation_lock(id, locked))
    }

    /// Resizes what was added, to `scale` times its original size. The mass
    /// stays, joints keep their anchors and a character keeps its feet where
    /// they are.
    pub fn set_scale(&mut self, id: Id, scale: Vec3) -> Result<(), Error> {
        each_mut!(self, w => w.set_scale(id, scale))
    }

    /// Advances by `dt` seconds. Use the same `dt` every step.
    pub fn step(&mut self, dt: f32) -> Result<(), Error> {
        each_mut!(self, w => w.step(dt))
    }

    /// What began and stopped touching in the last step, ordered by pair.
    pub fn events(&self) -> &[ContactEvent] {
        each!(self, w => w.events())
    }

    /// A hash of every body's position and motion, for comparing two runs.
    pub fn state_hash(&self) -> u64 {
        each!(self, w => w.state_hash())
    }

    /// Joins two bodies as they stand now. They no longer collide with each
    /// other.
    pub fn add_joint(&mut self, a: Id, b: Id, spec: &JointSpec) -> Result<JointId, Error> {
        each_mut!(self, w => w.add_joint(a, b, spec))
    }

    /// Joins two bodies, or one to the world.
    pub fn join(&mut self, joining: &Joining) -> Result<JointId, Error> {
        each_mut!(self, w => w.join(joining))
    }

    pub fn remove_joint(&mut self, joint: JointId) -> Result<(), Error> {
        each_mut!(self, w => w.remove_joint(joint))
    }

    /// Sets what moves a hinge or slider from now on, or lets it swing freely.
    pub fn set_joint_drive(
        &mut self,
        joint: JointId,
        change: Option<&JointDrive>,
    ) -> Result<(), Error> {
        each_mut!(self, w => w.set_joint_drive(joint, change))
    }

    /// Lets a joint that turns pull itself into a pose from now on, as far as its limits allow, or
    /// hang without strength. A hinge has either this or a drive.
    pub fn set_muscle(&mut self, joint: JointId, muscle: Option<&Muscle>) -> Result<(), Error> {
        each_mut!(self, w => w.set_muscle(joint, muscle))
    }

    pub fn joint(&self, joint: JointId) -> Option<JointState> {
        each!(self, w => w.joint(joint))
    }

    /// The joints that gave way in the last step. They are gone.
    pub fn broken_joints(&self) -> &[BrokenJoint] {
        each!(self, w => w.broken_joints())
    }

    /// Adds every bone and joint of a ragdoll, or nothing if one is refused.
    pub fn add_ragdoll(&mut self, ragdoll: &RagdollSpec) -> Result<Vec<JointId>, Error> {
        each_mut!(self, w => w.add_ragdoll(ragdoll))
    }

    /// Two bodies do not collide with each other from now on, for as long as both exist.
    pub fn let_through(&mut self, a: Id, b: Id) -> Result<(), Error> {
        each_mut!(self, w => w.let_through(a, b))
    }

    /// The first thing a ray meets within `max_distance`. A ray starting inside
    /// a solid hits it at distance zero.
    pub fn raycast(
        &self,
        origin: Vec3,
        direction: Vec3,
        max_distance: f32,
        filter: &QueryFilter<'_>,
    ) -> Option<Hit> {
        each!(self, w => w.raycast(origin, direction, max_distance, filter))
    }

    /// Where a ray would meet a single body if it were somewhere else, such as where it was a moment
    /// ago. Nothing else is looked at.
    pub fn raycast_moved(
        &self,
        id: Id,
        (position, turn): (Vec3, Quat),
        origin: Vec3,
        direction: Vec3,
        max_distance: f32,
    ) -> Option<Hit> {
        each!(self, w => w.raycast_moved(id, (position, turn), origin, direction, max_distance))
    }

    /// The first thing a shape meets when swept without turning.
    pub fn shape_cast(
        &self,
        shape: &Shape,
        position: Vec3,
        turn: Quat,
        direction: Vec3,
        max_distance: f32,
        filter: &QueryFilter<'_>,
    ) -> Result<Option<Hit>, Error> {
        each!(self, w => w.shape_cast(shape, position, turn, direction, max_distance, filter))
    }

    /// Everything whose bounds come within `reach` of those of a body, by ascending id.
    pub fn near(&self, id: Id, reach: f32) -> Vec<Id> {
        each!(self, w => w.near(id, reach))
    }

    /// Everything a shape placed here overlaps, by ascending id.
    pub fn overlap(
        &self,
        shape: &Shape,
        position: Vec3,
        turn: Quat,
        filter: &QueryFilter<'_>,
    ) -> Result<Vec<Id>, Error> {
        each!(self, w => w.overlap(shape, position, turn, filter))
    }

    /// Adds fixed ground without any tiles yet.
    pub fn add_ground(&mut self, id: Id) -> Result<(), Error> {
        each_mut!(self, w => w.add_ground(id))
    }

    /// Puts a tile into the ground, with its middle at `at`. `key` is up to the caller. A tile that
    /// has the same one is replaced, and what lies on it stays there if the new one is under it.
    pub fn put_ground_tile(
        &mut self,
        id: Id,
        key: [u32; 2],
        tile: &GroundTile,
        at: Vec3,
    ) -> Result<(), Error> {
        each_mut!(self, w => w.put_ground_tile(id, key, tile, at))
    }

    /// Puts other posts on a tile and leaves its ground as it is. There may also be posts under a
    /// key that has no ground.
    pub fn put_posts(
        &mut self,
        id: Id,
        key: [u32; 2],
        posts: &[Post],
        at: Vec3,
    ) -> Result<(), Error> {
        each_mut!(self, w => w.put_posts(id, key, posts, at))
    }

    /// Takes a tile out of the ground. Returns whether there was one.
    pub fn take_ground_tile(&mut self, id: Id, key: [u32; 2]) -> Result<bool, Error> {
        each_mut!(self, w => w.take_ground_tile(id, key))
    }

    /// Puts wheels on the dynamic body `chassis`. It faces its +z, with its
    /// right hand side at -x, unless `backwards` turns that around.
    pub fn add_vehicle(&mut self, chassis: Id, spec: &VehicleSpec) -> Result<(), Error> {
        each_mut!(self, w => w.add_vehicle(chassis, spec))
    }

    /// Takes the wheels off again. The body stays.
    pub fn remove_vehicle(&mut self, chassis: Id) -> Result<(), Error> {
        each_mut!(self, w => w.remove_vehicle(chassis))
    }

    /// Sets the pedals and wheel, which stay where put.
    pub fn drive(&mut self, chassis: Id, input: VehicleInput) -> Result<(), Error> {
        each_mut!(self, w => w.drive(chassis, input))
    }

    /// What of a vehicle goes on by itself, next to its body.
    pub fn vehicle_motion(&self, chassis: Id) -> Option<&VehicleMotion> {
        each!(self, w => w.vehicle_motion(chassis))
    }

    /// Lets a vehicle go on from there. Together with the body and the input that is all of it.
    /// Without speeds for its wheels they turn as fast as the body moves now.
    pub fn set_vehicle_motion(&mut self, chassis: Id, motion: &VehicleMotion) -> Result<(), Error> {
        each_mut!(self, w => w.set_vehicle_motion(chassis, motion))
    }

    pub fn vehicle(&self, chassis: Id) -> Option<VehicleState> {
        each!(self, w => w.vehicle(chassis))
    }

    /// Adds a character standing at `position`.
    pub fn add_character(
        &mut self,
        id: Id,
        spec: &CharacterSpec,
        position: Vec3,
    ) -> Result<(), Error> {
        each_mut!(self, w => w.add_character(id, spec, position))
    }

    /// Sets the horizontal velocity the character tries to walk at, until told
    /// otherwise. The vertical part is ignored: falling goes on as before.
    /// [`World::set_velocity`] sets that too.
    pub fn walk(&mut self, id: Id, velocity: Vec3) -> Result<(), Error> {
        each_mut!(self, w => w.walk(id, velocity))
    }

    /// Leaves the ground at `speed` metres per second, if standing on it at the
    /// next step.
    pub fn jump(&mut self, id: Id, speed: f32) -> Result<(), Error> {
        each_mut!(self, w => w.jump(id, speed))
    }

    pub fn character(&self, id: Id) -> Option<CharacterState> {
        each!(self, w => w.character(id))
    }

    /// All that the next step of a character depends on, apart from the world around it.
    pub fn motion(&self, id: Id) -> Option<CharacterMotion> {
        each!(self, w => w.motion(id))
    }

    /// Puts a character back into a state that [`World::motion`] gave, here or in another world. From
    /// there on it moves as it did then, if the world around it is the same.
    pub fn set_motion(&mut self, id: Id, motion: &CharacterMotion) -> Result<(), Error> {
        each_mut!(self, w => w.set_motion(id, motion))
    }
}
