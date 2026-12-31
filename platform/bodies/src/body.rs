//! Bodies: what moves.

use crate::NONE;
use crate::axle::Axle;
use crate::math::{Mat3, Pose, Quat, Vec3};

/// Names a body for as long as it exists. An old one never names a newer body.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BodyId {
    pub(crate) index: u32,
    pub(crate) generation: u32,
}

impl BodyId {
    /// Its place in the arrays of the world.
    pub fn index(self) -> usize {
        self.index as usize
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u32)]
pub enum Kind {
    #[default]
    Static,
    /// Moves by its velocity alone and pushes others.
    Kinematic,
    Dynamic,
}

/// Bits of [`Body::flags`] and [`State::flags`].
pub mod flag {
    /// World axes it may not move along (1, 2, 4) and turn about (8, 16, 32).
    pub const LOCKED: u32 = 0b11_1111;
    pub const DYNAMIC: u32 = 1 << 6;
    pub const MAY_SLEEP: u32 = 1 << 7;
    /// Swept against what moves too, not only against what stands.
    pub const BULLET: u32 = 1 << 8;
    /// Moved far in the last step for its size, so its contacts are made anew.
    pub const FAST: u32 = 1 << 9;
    /// Was stopped on its way in the last step.
    pub const STOPPED: u32 = 1 << 10;
    /// Its moments differ enough for spinning to change by itself.
    pub const GYROSCOPIC: u32 = 1 << 11;
    /// Its boxes in the tree are others than in the step before, so some may no longer overlap.
    pub const NEW_BOX: u32 = 1 << 12;
    /// Kinematic, and has to be somewhere at the end of the next step.
    pub const CARRIED: u32 = 1 << 13;
    /// Was carried like that in the last step.
    pub const WENT: u32 = 1 << 14;
    /// For the solver: turning about its [`Body::axle`] changes nothing in this step.
    pub const ROUND: u32 = 1 << 15;
    /// For the solver: it has joints.
    pub const JOINTED: u32 = 1 << 16;
    /// Some bodies pass through it, see [`crate::world::World::set_passing`].
    pub const PASSES: u32 = 1 << 17;
    /// Has sides and moves less than [`crate::tuning::SLOW`], so that it may soon rest on them.
    pub const SLOW: u32 = 1 << 18;
    /// For the solver: it touches with balls and is round about nothing, see [`Axle::OnBalls`].
    pub const ON_BALLS: u32 = 1 << 19;
    /// Says of [`Body::axle`] that there is one, for who does not look at that line of the body.
    pub const HAS_AXLE: u32 = 1 << 20;
    /// It touches with balls and its weight is not in the middle of those: [`Axle::Balls`] and
    /// [`Axle::OnBalls`].
    pub const LEANS: u32 = 1 << 21;
    /// For the solver: it is no larger than [`crate::tuning::SMALL`].
    pub const SMALL: u32 = 1 << 22;
    /// For the solver: it turned so far in a substep, other than about its axle, that its inertia is
    /// worked out anew and what touches it pushes from the beginning. Only together with
    /// [`TURNS`].
    pub const AFRESH: u32 = 1 << 30;
    /// For the solver: the arms of its contacts are worked out anew in each substep, because of
    /// [`AFRESH`] or because it rolls fast. The highest bit, which is the quickest to look at in eight at once.
    pub const TURNS: u32 = 1 << 31;
}

/// A body as it is kept between steps. All of them lie in one array at the index of their id, the
/// awake ones in no order. What the stages of a step need lies together, in lines of 64 bytes.
#[derive(Debug, Clone, PartialEq)]
#[repr(C, align(64))]
pub struct Body {
    // For contacts.
    /// Of what colliders and joint frames are given in.
    pub pose: Pose,
    /// Centre of mass in the world.
    pub centre: Vec3,
    /// Radius of a ball about the centre that has all inside.
    pub outer: f32,
    pub flags: u32,
    pub kind: Kind,
    /// Its place among the awake, which is also that of its [`State`]; [`NONE`] if it sleeps or is
    /// static.
    pub awake: u32,
    pub island: u32,

    // For the solver.
    /// Of the centre of mass.
    pub velocity: Vec3,
    pub spin: Vec3,
    /// With the axes of the world, for how it is turned now.
    pub inverse_inertia: Mat3,
    /// Zero for what cannot be pushed.
    pub inverse_mass: f32,
    /// For the next step only.
    pub force: Vec3,
    pub torque: Vec3,
    pub gravity_scale: f32,
    pub linear_damping: f32,
    pub angular_damping: f32,
    /// Centre of mass in the body.
    pub local_centre: Vec3,

    // For what comes after it.
    /// Where it was before the last step, for finding out what it met on the way.
    pub last_centre: Vec3,
    pub last_turn: Quat,
    /// Radius of a ball about the centre that is all inside. Zero for what never moves, as `outer` is.
    pub inner: f32,
    /// How far its points may still move before one of its boxes in the tree has to be looked at.
    pub roam: f32,
    /// Sleeps once its farthest point stayed slower than this for this long.
    pub sleep_speed: f32,
    pub sleep_after: f32,
    pub still: f32,

    pub local_inverse_inertia: Mat3,
    pub local_inertia: Mat3,
    pub generation: u32,
    pub colliders: Vec<u32>,
    pub contacts: Vec<u32>,
    pub joints: Vec<u32>,
    /// The game's own.
    pub user: u64,
    pub axle: Axle,
    /// How often it went all the way round in the last step, besides what `last_turn` and `pose`
    /// tell. Less than zero if it went the other way round than the shortest way between them.
    pub whole_turns: i8,
}

const _: () = assert!(size_of::<Body>() == 6 * 64);

impl Body {
    /// One of its boxes in the tree is new. The next step looks how much room it has in there, even if it does
    /// not move: with its middle far away it is rounded to another place.
    pub(crate) fn boxes_changed(&mut self) {
        self.flags |= flag::NEW_BOX;
        self.roam = -1.0;
    }

    pub fn is_awake(&self) -> bool {
        self.awake != NONE
    }
}

/// A body as the solver sees it, laid out so that eight of them turn into columns and back quickly.
/// Those of the awake bodies lie next to each other in the order of [`Body::awake`].
///
/// The way moved and turned since the beginning of the step is kept instead of the pose, so that
/// precision does not depend on where in the world it is, and so that [`State::STILL`] stands for
/// everything static.
#[derive(Debug, Clone, Copy, PartialEq)]
#[repr(C, align(64))]
pub struct State {
    pub velocity: Vec3,
    pub inverse_mass: f32,
    pub spin: Vec3,
    pub flags: u32,
    pub moved: Vec3,
    pub spare: f32,
    /// `x`, `y`, `z`, `w`.
    pub turned: [f32; 4],
}

impl State {
    pub const STILL: Self = Self {
        velocity: Vec3::ZERO,
        inverse_mass: 0.0,
        spin: Vec3::ZERO,
        flags: 0,
        moved: Vec3::ZERO,
        spare: 0.0,
        turned: [0.0, 0.0, 0.0, 1.0],
    };

    #[inline]
    pub fn turn(&self) -> Quat {
        Quat::from_xyzw(self.turned)
    }
}

const _: () = assert!(size_of::<State>() == 64);
