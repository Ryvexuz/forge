//! What a game hands to the simulation and reads back. Shapes, sizes and body
//! kinds follow `live_link::level_document`, so a level converts field by field.

use std::sync::Arc;

use foundation::quat::Quat;
use foundation::transform::Transform;
use foundation::vec::Vec3;

use crate::mesh::Mesh;

/// The caller's id for a body, character or vehicle: an entity id.
pub type Id = u64;

/// One of 32 collision layers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct Layer(pub u8);

impl Layer {
    pub(crate) fn bit(self) -> u32 {
        1 << u32::from(self.0 & 31)
    }
}

/// Which pairs of layers collide. Every pair collides until told otherwise.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayerMatrix {
    rows: [u32; 32],
}

impl Default for LayerMatrix {
    fn default() -> Self {
        Self {
            rows: [u32::MAX; 32],
        }
    }
}

impl LayerMatrix {
    /// Sets whether `a` and `b` collide, in both directions.
    pub fn set(&mut self, a: Layer, b: Layer, collide: bool) {
        for (from, to) in [(a, b), (b, a)] {
            let row = &mut self.rows[usize::from(from.0 & 31)];
            if collide {
                *row |= to.bit();
            } else {
                *row &= !to.bit();
            }
        }
    }

    pub fn collides(&self, a: Layer, b: Layer) -> bool {
        self.row(a) & b.bit() != 0
    }

    pub(crate) fn row(&self, layer: Layer) -> u32 {
        self.rows[usize::from(layer.0 & 31)]
    }
}

/// Collision geometry, centred on the body's `offset`.
#[derive(Debug, Clone, PartialEq)]
pub enum Shape {
    /// Full side lengths.
    Box(Vec3),
    Sphere {
        radius: f32,
    },
    /// Upright capsule. `height` includes both round ends.
    Capsule {
        radius: f32,
        height: f32,
    },
    Cylinder {
        radius: f32,
        height: f32,
    },
    ConvexHull(Vec<Vec3>),
    /// A surface without volume. A dynamic body cannot be hollow, so it
    /// collides as the convex hull of these vertices.
    TriMesh {
        vertices: Vec<Vec3>,
        indices: Vec<[u32; 3]>,
    },
    /// The same, shared between bodies.
    Mesh(Arc<Mesh>),
    /// Ground given by heights on a regular grid, centred on the body. Static
    /// bodies only.
    Heightfield {
        /// `columns` values along x for each of the rows along z.
        heights: Vec<f32>,
        columns: usize,
        /// Extent along x, factor on the heights, extent along z.
        size: Vec3,
    },
    /// Several shapes rigidly joined, each placed in the body's space.
    Compound(Vec<(Vec3, Quat, Shape)>),
    /// A shape built ahead of time. It cannot be scaled.
    Ready(crate::ReadyShape),
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum BodyType {
    #[default]
    Static,
    /// Moved by physics. Mass in kilograms.
    Dynamic { mass: f32 },
    /// Moved by the game, pushes dynamic bodies and carries characters.
    Kinematic,
    /// Reports overlaps, blocks nothing.
    Sensor,
}

/// How a dynamic body's mass is spread, measured from what it really is rather
/// than from its collision shape. Given in the entity's space, at scale 1.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MassFrame {
    /// Centre of mass.
    pub centre: Vec3,
    /// Moments of inertia about the principal axes through it, in kg·m².
    pub moments: Vec3,
    /// Turns the entity's axes onto the principal ones.
    pub axes: Quat,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BodySpec {
    pub shape: Shape,
    pub body: BodyType,
    /// World pose of the entity. Its scale resizes the shape and offset.
    pub transform: Transform,
    /// Centre of the shape in the entity's own space.
    pub offset: Vec3,
    pub friction: f32,
    /// 0 stops dead, 1 bounces back at full speed. Two touching bodies use the
    /// average of their values, as they do for friction.
    pub bounce: f32,
    pub layer: Layer,
    /// Metres per second, for dynamic and kinematic bodies.
    pub velocity: Vec3,
    /// Radians per second about each world axis, for dynamic bodies.
    pub angular_velocity: Vec3,
    /// Let a resting body stop being simulated until something touches it.
    pub can_sleep: bool,
    /// How still a dynamic body must be to sleep: the speed of its farthest
    /// point, in metres per second. Higher sleeps sooner and can stop a body
    /// that was still creeping.
    pub sleep_speed: f32,
    /// How long it must stay that still, in seconds.
    pub sleep_after: f32,
    /// Also sweep the body against what moves. Every dynamic body is kept from
    /// passing through fixed ground and walls, however thin; without this one
    /// a fast body can cross a thin moving or kinematic one within a step.
    pub continuous: bool,
    /// World axes (x, y, z) a dynamic body may not turn about.
    pub locked_rotation: [bool; 3],
    /// World axes a dynamic body may not move along.
    pub locked_translation: [bool; 3],
    /// Where the mass of a dynamic body is, in the entity's space at scale 1. How hard it is to
    /// turn about that still goes by the shape. `None` is the middle of the shape.
    pub centre: Option<Vec3>,
    /// Without one the mass is spread as if the collision shape were solid.
    pub mass_frame: Option<MassFrame>,
    pub gravity_scale: f32,
    pub linear_damping: f32,
    pub angular_damping: f32,
}

impl BodySpec {
    pub fn new(shape: Shape, body: BodyType, position: Vec3) -> Self {
        Self {
            shape,
            body,
            transform: Transform::new(position, Quat::IDENTITY, Vec3::ONE),
            offset: Vec3::ZERO,
            friction: 0.5,
            bounce: 0.0,
            layer: Layer::default(),
            velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
            can_sleep: true,
            sleep_speed: 0.05,
            sleep_after: 0.5,
            continuous: false,
            locked_rotation: [false; 3],
            locked_translation: [false; 3],
            centre: None,
            mass_frame: None,
            gravity_scale: 1.0,
            linear_damping: 0.0,
            angular_damping: 0.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BodyState {
    /// World pose of the entity, at the scale it was added with.
    pub transform: Transform,
    pub velocity: Vec3,
    pub angular_velocity: Vec3,
    pub sleeping: bool,
}

/// Two bodies beginning or ending to touch. With `sensor`, `a` is the sensor
/// and `b` what entered or left it; otherwise `a < b`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ContactEvent {
    Begin {
        a: Id,
        b: Id,
        sensor: bool,
        /// World space. Zero for sensors.
        point: Vec3,
        /// Unit vector from `a` towards `b`. Zero for sensors.
        normal: Vec3,
        /// Newton seconds along the normal during the step it began.
        impulse: f32,
        /// How fast the two were closing along the normal before the step, in
        /// metres per second. Zero for things that were only resting on each
        /// other, and for sensors.
        closing: f32,
    },
    End {
        a: Id,
        b: Id,
        sensor: bool,
    },
}

impl ContactEvent {
    pub fn pair(&self) -> (Id, Id) {
        match *self {
            ContactEvent::Begin { a, b, .. } | ContactEvent::End { a, b, .. } => (a, b),
        }
    }
}

/// What a ray, shape cast or overlap may hit.
#[derive(Debug, Clone, Copy)]
pub struct QueryFilter<'a> {
    pub ignore: &'a [Id],
    /// Bit `n` set means layer `n` can be hit.
    pub layers: u32,
    pub sensors: bool,
}

impl Default for QueryFilter<'_> {
    fn default() -> Self {
        Self {
            ignore: &[],
            layers: u32::MAX,
            sensors: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Hit {
    pub id: Id,
    pub point: Vec3,
    /// Surface normal of what was hit.
    pub normal: Vec3,
    /// Distance travelled along the unit direction before touching.
    pub distance: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CharacterSpec {
    pub radius: f32,
    /// Includes both round ends.
    pub height: f32,
    /// Centre of the capsule in the entity's own space.
    pub offset: Vec3,
    /// Steepest slope it can walk up, in radians. Steeper ground makes it slide.
    pub max_slope: f32,
    /// Tallest ledge it steps onto.
    pub step_height: f32,
    /// Walking off a drop no deeper than this keeps it on the ground.
    pub snap_distance: f32,
    /// Used when it pushes dynamic bodies, in kilograms.
    pub mass: f32,
    pub layer: Layer,
}

impl Default for CharacterSpec {
    fn default() -> Self {
        Self {
            radius: 0.3,
            height: 1.8,
            offset: Vec3::ZERO,
            max_slope: 50f32.to_radians(),
            step_height: 0.35,
            snap_distance: 0.35,
            mass: 75.0,
            layer: Layer::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CharacterState {
    /// Position of the entity.
    pub position: Vec3,
    /// How fast it actually moved in the last step.
    pub velocity: Vec3,
    pub grounded: bool,
    /// What it stands on.
    pub ground: Option<Id>,
}

/// How a character is moving, for saving it and for playing steps again. See
/// [`crate::World::motion`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CharacterMotion {
    /// Position of the entity.
    pub position: Vec3,
    /// The horizontal velocity it was told to walk at.
    pub walk: Vec3,
    /// How it moved in the last step, without the ground.
    pub own: Vec3,
    /// Speed up, or down, from jumping and falling.
    pub rise: f32,
    /// Vertical speed that it was given for the next step.
    pub vertical: Option<f32>,
    /// A jump that is due in the next step.
    pub jump: Option<f32>,
    pub grounded: bool,
    pub ground: Option<Id>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WheelSpec {
    /// Where the suspension is fixed, in chassis space. The chassis faces +z.
    pub attach: Vec3,
    pub radius: f32,
    /// Suspension length with no load.
    pub rest_length: f32,
    /// How far the suspension may move either side of rest.
    pub travel: f32,
    /// Spring rate per kilogram of chassis, in 1/s².
    pub stiffness: f32,
    /// Damping per kilogram of chassis, in 1/s.
    pub damping: f32,
    pub steered: bool,
    pub driven: bool,
    pub braked: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct VehicleSpec {
    pub wheels: Vec<WheelSpec>,
    /// Drive force at standstill, in newtons, shared by the driven wheels.
    pub drive_force: f32,
    /// Speed at which the drive force has fallen to nothing, in m/s.
    pub top_speed: f32,
    /// Brake force at full pedal, in newtons, shared by the braked wheels.
    pub brake_force: f32,
    /// Front wheel angle at full lock, in radians.
    pub max_steer: f32,
    /// Tyre grip as a friction coefficient.
    pub grip: f32,
    /// Aerodynamic drag, newtons per (m/s)².
    pub drag: f32,
    /// How hard the air presses it down, newtons per (m/s)².
    pub down_force: f32,
    /// How much harder an axle is to tilt than its springs are to press, from
    /// 0 for none.
    pub stabilizer: f32,
    /// How firmly the driven wheels of an axle turn together: 0 lets one spin
    /// alone, 1 not at all.
    pub lock: f32,
    /// How far the tyres tilt it in bends and when it brakes: 0 leaves it
    /// level, 1 is all that its shape and mass do.
    pub roll: f32,
    /// Forward gears. The first gives the full drive force, the last ends at
    /// top speed. With none the force falls evenly.
    pub gears: u8,
    /// It faces the -z of its body instead of +z.
    pub backwards: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct VehicleInput {
    /// -1 (reverse) to 1.
    pub throttle: f32,
    /// -1 (left) to 1 (right).
    pub steer: f32,
    /// 0 to 1.
    pub brake: f32,
    /// Holds the wheels that are not steered, or all if every one is. 0 to 1.
    pub hand_brake: f32,
    /// -1 for reverse, 0 for none, or from 1. Without it the gears change by
    /// themselves, and throttle against the way it goes brakes.
    pub gear: Option<i8>,
}

/// What of a vehicle goes on by itself, next to its body and input: for saving
/// it and for playing steps again.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct VehicleMotion {
    /// How fast each wheel turns, forwards, in radians per second.
    pub wheels: Vec<f32>,
    /// -1 for reverse, 0 for none.
    pub gear: i8,
    /// Seconds until the gear is in.
    pub shift: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WheelState {
    /// Wheel centre in world space.
    pub position: Vec3,
    /// Angle rolled forwards, in radians.
    pub spin: f32,
    /// Angle steered from straight ahead, positive to the right.
    pub steer: f32,
    pub on_ground: bool,
    /// What it stands on, if that has an id.
    pub ground: Option<Id>,
    /// Where it touches that, and which way is up there.
    pub contact: Option<(Vec3, Vec3)>,
    /// In newtons.
    pub load: f32,
    /// How the tyre slides over the ground along and across, in m/s.
    pub slides: [f32; 2],
}

#[derive(Debug, Clone, PartialEq)]
pub struct VehicleState {
    /// Speed the way it faces, negative in reverse.
    pub speed: f32,
    /// In the order of the spec.
    pub wheels: Vec<WheelState>,
    /// -1 for reverse, 0 without gears.
    pub gear: i8,
    /// How fast the engine turns, in parts of the most.
    pub turns: f32,
}

/// A joint between two bodies. Anchors and axes are in world space, with the
/// bodies as they stand when the joint is made or as [`Joining::rest`] says.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum JointSpec {
    Fixed {
        anchor: Vec3,
    },
    Ball {
        anchor: Vec3,
    },
    /// A shoulder or hip: swings up to `swing` radians each way from how it was
    /// built and twists about `axis` within `twist`.
    SwingTwist {
        anchor: Vec3,
        axis: Vec3,
        swing: f32,
        twist: [f32; 2],
    },
    /// A knee, elbow or door. The angle is zero as built.
    Hinge {
        anchor: Vec3,
        axis: Vec3,
        limits: Option<[f32; 2]>,
    },
    /// A drawer or lift, which only moves along `axis`. The way is zero as
    /// built.
    Slider {
        anchor: Vec3,
        axis: Vec3,
        limits: Option<[f32; 2]>,
    },
    /// Keeps two points within `length` of each other.
    Rope {
        anchor_a: Vec3,
        anchor_b: Vec3,
        length: f32,
    },
    /// Pulls and pushes two points towards `length` from each other.
    Spring {
        anchor_a: Vec3,
        anchor_b: Vec3,
        length: f32,
        /// How often it swings in a second, whatever hangs on it.
        hertz: f32,
        /// How quickly it calms down: 0 never, 1 without swinging at all.
        damping: f32,
    },
}

/// What moves a hinge or slider by itself. Angles are in radians and ways in
/// metres.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum JointDrive {
    /// Keeps a speed with at most this many newtons, or newton metres.
    Motor { speed: f32, force: f32 },
    /// Goes to an angle or place and holds it.
    Spring {
        target: f32,
        /// How often it swings in a second, whatever hangs on it.
        hertz: f32,
        /// 0 never calms down, 1 does not swing at all.
        damping: f32,
        /// The most newtons or newton metres it has, if there is a limit.
        force: Option<f32>,
    },
}

/// What a joint can have next to its kind.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct JointSettings {
    /// Only for hinges and sliders.
    pub drive: Option<JointDrive>,
    /// The newtons that pull it apart.
    pub break_force: Option<f32>,
    /// The newton metres that twist it apart.
    pub break_torque: Option<f32>,
    /// Whether the two bodies collide with each other.
    pub collide: bool,
}

/// Everything about a new joint.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Joining {
    /// `None` is the world itself.
    pub a: Option<Id>,
    /// Angles and ways are those of this body as seen from `a`.
    pub b: Id,
    pub spec: JointSpec,
    pub settings: JointSettings,
    /// Where `a` and `b` stand when the joint is at rest, if that is not where
    /// they are now.
    pub rest: Option<[Transform; 2]>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct JointState {
    /// The angle of a hinge, the way of a slider, or how far the ends of a
    /// rope or spring are apart. Zero for the others.
    pub position: f32,
    /// What it held in the last step, in newtons.
    pub force: f32,
    /// The same for turning, in newton metres.
    pub torque: f32,
}

/// A joint that gave way in the last step.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BrokenJoint {
    pub joint: JointId,
    pub force: f32,
    pub torque: f32,
}

/// Handle to a joint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct JointId(pub(crate) u64);

/// Limbs held together by joints.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RagdollSpec {
    pub bones: Vec<(Id, BodySpec)>,
    /// Joints between two bones.
    pub joints: Vec<Joining>,
    /// Pairs of bones without a joint that do not collide with each other either, such as thighs
    /// that touch already.
    pub through: Vec<(Id, Id)>,
}

/// How the joint of a limb pulls itself into a pose. The numbers are newton metres.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Muscle {
    /// How the two bodies are turned in that pose, in the order of the joint. Only how they are to
    /// each other counts.
    pub pose: [Quat; 2],
    /// For each radian away from it.
    pub stiffness: f32,
    /// For each radian per second.
    pub damping: f32,
    /// The most that it has, about each of its axes.
    pub torque: f32,
}

/// What simulates a [`crate::World`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Engine {
    Rapier,
    Jolt,
}

/// Rapier, or Jolt where the `jolt-default` feature asks for it.
impl Default for Engine {
    fn default() -> Self {
        if cfg!(feature = "jolt-default") {
            Engine::Jolt
        } else {
            Engine::Rapier
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    /// What simulates the world. Everything else means the same to both.
    pub engine: Engine,
    pub gravity: Vec3,
    pub layers: LayerMatrix,
    /// Solver threads. The result is the same for any number.
    pub threads: usize,
    /// Solver substeps: more is stiffer and slower.
    pub solver_iterations: usize,
    /// Bodies that there is room for from the start. There can be more, but making room for them
    /// copies all that are there, which takes milliseconds with thousands of them.
    pub room: usize,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            engine: Engine::default(),
            gravity: Vec3::new(0.0, -9.81, 0.0),
            layers: LayerMatrix::default(),
            threads: 1,
            solver_iterations: 4,
            room: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The id already names something.
    Exists(Id),
    /// No body, character or vehicle has this id, or not of the needed kind.
    Unknown(Id),
    UnknownJoint,
    /// A value the simulation cannot use.
    Invalid(&'static str),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Exists(id) => write!(f, "id {id} is already in the physics world"),
            Error::Unknown(id) => write!(f, "no physics object with id {id}"),
            Error::UnknownJoint => write!(f, "no such joint"),
            Error::Invalid(what) => write!(f, "invalid {what}"),
        }
    }
}

impl std::error::Error for Error {}
