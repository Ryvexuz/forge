//! Joints that hold two bodies (or a body and the world) together.
//!
//! Follows Box3D's soft-step joint formulations (MIT, © Erin Catto) for fixed, ball, hinge,
//! slider, distance, motor and lock joints, and Jolt's constraint parts (MIT, © Jorrit Rouwe)
//! for elliptical swing-twist limits, 6-DOF joints, gears, racks and pulleys.

mod ball;
mod coupled;
mod distance;
mod fixed;
mod free;
mod hinge;
mod slider;
mod swing_twist;
pub mod wide;

use crate::NONE;
use crate::body::{Body, State, flag};
use crate::math::{
    HELD, Mat3, PLAIN, Pose, Quat, Vec3, invert, near_one, skew, solve_what_moves, some, unit,
    usable, usable_vec,
};
use crate::solver::HARD_HIT_SQ;
use crate::step::{Soft, Step};
use crate::tuning::{CLOSING_SPEED, CLOSING_TURN, MASSES, MOST_CARRIED};

pub use ball::Ball;
pub use coupled::{Gear, Pulley, RackAndPinion};
pub use distance::Distance;
pub use fixed::Fixed;
pub use free::{AxisMotion, Free};
pub use hinge::Hinge;
pub use slider::Slider;
pub use swing_twist::SwingTwist;

/// Why a joint or its settings could not be accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JointError {
    /// A number was NaN, infinite, negative where it cannot be, or out of order.
    Invalid(&'static str),
    /// Both ends named the same body.
    SameBody,
}

impl std::fmt::Display for JointError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            JointError::Invalid(what) => write!(f, "invalid {what}"),
            JointError::SameBody => write!(f, "joint between a body and itself"),
        }
    }
}

impl std::error::Error for JointError {}

/// What drives a single axis (hinge angle, slider travel, distance length, or a 6-DOF axis).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Drive {
    /// Holds a target speed (rad/s or m/s) up to `max_force` (N·m or N).
    Motor { speed: f32, max_force: f32 },
    /// Pulls toward `target` (rad or m) like a damped spring, optionally capped at `max_force`.
    Spring {
        target: f32,
        /// Natural frequency in hertz, independent of mass.
        hertz: f32,
        /// Damping ratio: 0 never calms down, 1 does not overshoot.
        damping: f32,
        /// Optional maximum torque (N·m) or force (N).
        max_force: Option<f32>,
    },
}

/// Whether something can push with at most this much. Any number will do, but it needs one.
pub(crate) fn is_force(most: f32) -> bool {
    (0.0..=f32::MAX).contains(&most)
}

impl Drive {
    pub fn check(&self) -> Result<(), JointError> {
        match *self {
            Drive::Motor { speed, max_force } => {
                if usable(speed) && is_force(max_force) {
                    Ok(())
                } else {
                    Err(JointError::Invalid("motor drive"))
                }
            }
            Drive::Spring {
                target,
                hertz,
                damping,
                max_force,
            } => {
                let force_ok = max_force.is_none_or(is_force);
                if usable(target) && some(hertz) && hertz > 0.0 && some(damping) && force_ok {
                    Ok(())
                } else {
                    Err(JointError::Invalid("spring drive"))
                }
            }
        }
    }
}

/// Pulls a turning joint (ball, swing-twist, or hinge) toward a relative pose with force-based
/// stiffness, damping, and maximum torque.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Muscle {
    /// Target rotation of frame B in frame A (`frame_a^-1 * frame_b`).
    pub target: Quat,
    /// Torque per radian away from `target`, in N·m/rad.
    pub stiffness: f32,
    /// Torque per radian per second, in N·m·s/rad.
    pub damping: f32,
    /// Maximum torque in N·m.
    pub max_torque: f32,
}

impl Muscle {
    /// Builds a muscle targeting the relative turn between two world body orientations `pose_a`
    /// and `pose_b`, given the joint's local frames.
    pub fn from_poses(
        pose_a: Quat,
        pose_b: Quat,
        frame_a: Quat,
        frame_b: Quat,
        stiffness: f32,
        damping: f32,
        max_torque: f32,
    ) -> Result<Self, JointError> {
        let ok = |q: Quat| q.is_finite() && (q.norm() - 1.0).abs() < 1e-3;
        if !ok(pose_a) || !ok(pose_b) {
            return Err(JointError::Invalid("muscle pose"));
        }
        let target = unit((pose_a * frame_a).conjugate() * (pose_b * frame_b));
        let muscle = Self {
            target,
            stiffness,
            damping,
            max_torque,
        };
        muscle.check()?;
        Ok(muscle)
    }

    pub fn check(&self) -> Result<(), JointError> {
        let valid = |v: f32| (0.0..=MASSES[1]).contains(&v);
        if self.target.is_finite()
            && (self.target.norm() - 1.0).abs() < 1e-3
            && valid(self.stiffness)
            && valid(self.damping)
            && is_force(self.max_torque)
            && self.stiffness + self.damping > 0.0
        {
            Ok(())
        } else {
            Err(JointError::Invalid("muscle"))
        }
    }
}

/// Which kind of constraint a [`Joint`] enforces, together with its settings and cached impulses.
#[derive(Debug, Clone, PartialEq)]
pub enum JointKind {
    Fixed(Fixed),
    Ball(Ball),
    Hinge(Hinge),
    Slider(Slider),
    Distance(Distance),
    SwingTwist(SwingTwist),
    Free(Box<Free>),
    Gear(Gear),
    RackAndPinion(RackAndPinion),
    Pulley(Pulley),
}

/// A constraint joining two bodies, or one body (`bodies[1]`) to the world (`bodies[0] == NONE`).
///
/// The joint's primary axis (hinge rotation axis, slider travel axis, twist axis) is local `+X` of
/// `frames[0]` and `frames[1]`.
#[derive(Debug, Clone, PartialEq)]
pub struct Joint {
    /// Hot per-step data read by `warm` and `solve`, kept contiguous with `kind`.
    pub(crate) common: Common,
    /// Constraint kind, settings, and accumulated impulses.
    pub kind: JointKind,
    /// Indices of the two bodies (`NONE` stands for the immobile world at [`Pose::IDENTITY`]).
    pub bodies: [u32; 2],
    /// Anchor and orientation in each body's local space (or world space when the body is `NONE`).
    pub frames: [Pose; 2],
    /// Whether the two bodies may collide with each other.
    pub collide: bool,
    /// Reaction force in newtons above which the joint breaks (`f32::INFINITY` never breaks).
    pub break_force: f32,
    /// Reaction torque in newton metres above which the joint breaks (`f32::INFINITY` never breaks).
    pub break_torque: f32,
    /// Optional custom `(hertz, damping)` for hard constraints. `None` uses [`Step::joint`].
    pub softness: Option<(f32, f32)>,
    /// Its ends were put apart by somebody and not by a load, and have not come together since.
    pub(crate) torn: bool,
    /// Where it sits in the constraint graph, if it is awake.
    pub colour: u32,
    pub place: u32,
    /// Its slot in each body's `joints` list.
    pub in_body: [u32; 2],
    pub generation: u32,
    /// Caller's own tag.
    pub user: u64,
}

/// `push`, but not harder than `most` either way. What is not a number goes on as it is, see
/// [`Joint::strains`]; `clamp` would end the program.
#[inline]
pub(crate) fn held(push: f32, most: f32) -> f32 {
    if push < -most {
        -most
    } else if push > most {
        most
    } else {
        push
    }
}

/// See [`Common::gives`]: this part of what moves the easiest.
const GIVES: f32 = 1e-3;
/// With an axis about which one may not turn it is the same for turning, so many times [`Common::least_turn`]:
/// a hinge can stand so that its two hardly turn any more in a way that it forbids.
pub(crate) const TURN_GIVES: f32 = GIVES / HELD;

/// Per-step quantities computed in [`Joint::prepare`] and read in `warm` and `solve`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Common {
    /// Per-axis linear inverse mass in world space (zero on static, kinematic, or locked axes).
    pub inv_m_a: Vec3,
    pub inv_m_b: Vec3,
    /// Effective world-space inverse inertia (zero on static, kinematic, or locked axes).
    pub inv_i_a: Mat3,
    pub inv_i_b: Mat3,
    /// Initial anchor offset from each body's centre of mass, in world space.
    pub r_a: Vec3,
    pub r_b: Vec3,
    /// `body_b.centre - body_a.centre` at the start of the step.
    pub delta_centre: Vec3,
    /// Initial frame orientation in world space (`body.pose.turn * local_frame.turn`).
    pub q_a: Quat,
    pub q_b: Quat,
    /// Softness for hard constraint rows during this step.
    pub soft: Soft,
    /// Last measured joint coordinate (hinge angle, slider travel, distance length).
    pub position: f32,
    /// Fastest spin of the two.
    pub spins: f32,
    /// True when neither body can rotate about any axis.
    pub fixed_rotation: bool,
    /// True when either dynamic body has at least one locked linear axis.
    pub linear_locked: bool,
    /// A push or a turn along one axis that moves the two no faster than this is not given: see
    /// [`HELD`]. Zero as long as none of their axes is locked.
    pub least_move: f32,
    pub least_turn: f32,
    /// With an axis along which one may not move, there are places from which an end can hardly be moved
    /// any more in some direction, only by turning about a short arm. So an end gives way a little: with this
    /// speed for each unit it is pushed with. Zero without such an axis.
    pub gives: f32,
    /// See [`Joint::torn`].
    pub torn: bool,
}

impl Default for Common {
    fn default() -> Self {
        Self {
            inv_m_a: Vec3::ZERO,
            inv_m_b: Vec3::ZERO,
            inv_i_a: Mat3::ZERO,
            inv_i_b: Mat3::ZERO,
            r_a: Vec3::ZERO,
            r_b: Vec3::ZERO,
            delta_centre: Vec3::ZERO,
            q_a: Quat::IDENTITY,
            q_b: Quat::IDENTITY,
            soft: Soft::RIGID,
            position: 0.0,
            spins: 0.0,
            fixed_rotation: true,
            linear_locked: false,
            least_move: 0.0,
            least_turn: 0.0,
            gives: 0.0,
            torn: false,
        }
    }
}

/// A static body at the origin representing the immobile world when `bodies[0] == NONE`.
pub fn world_body() -> Body {
    Body {
        kind: crate::body::Kind::Static,
        flags: 0,
        generation: 0,
        awake: NONE,
        island: NONE,
        pose: Pose::IDENTITY,
        centre: Vec3::ZERO,
        local_centre: Vec3::ZERO,
        velocity: Vec3::ZERO,
        spin: Vec3::ZERO,
        force: Vec3::ZERO,
        torque: Vec3::ZERO,
        inverse_mass: 0.0,
        local_inertia: Mat3::ZERO,
        local_inverse_inertia: Mat3::ZERO,
        inverse_inertia: Mat3::ZERO,
        gravity_scale: 0.0,
        linear_damping: 0.0,
        angular_damping: 0.0,
        last_centre: Vec3::ZERO,
        last_turn: Quat::IDENTITY,
        inner: 0.0,
        roam: 0.0,
        outer: 0.0,
        sleep_speed: 0.0,
        sleep_after: 0.0,
        still: 0.0,
        colliders: Vec::new(),
        contacts: Vec::new(),
        joints: Vec::new(),
        user: 0,
        axle: Default::default(),
        whole_turns: 0,
    }
}

impl Joint {
    /// Creates a new joint with default settings (no self-collision, unbreakable).
    pub fn new(bodies: [u32; 2], frames: [Pose; 2], kind: JointKind) -> Result<Self, JointError> {
        if bodies[0] != NONE && bodies[0] == bodies[1] {
            return Err(JointError::SameBody);
        }
        for frame in &frames {
            let turn = (frame.turn.norm() - 1.0).abs();
            if !usable_vec(frame.at) || turn.is_nan() || turn > 1e-2 {
                return Err(JointError::Invalid("joint frame"));
            }
        }
        kind.check()?;
        Ok(Self {
            bodies,
            frames: [
                Pose::new(frames[0].at, unit(frames[0].turn)),
                Pose::new(frames[1].at, unit(frames[1].turn)),
            ],
            kind,
            collide: false,
            break_force: f32::INFINITY,
            break_torque: f32::INFINITY,
            softness: None,
            torn: false,
            colour: NONE,
            place: NONE,
            in_body: [NONE; 2],
            generation: 0,
            user: 0,
            common: Common::default(),
        })
    }

    /// Reads the bodies' poses and masses once per step, before substeps begin.
    pub fn prepare(&mut self, a: &Body, b: &Body, step: &Step) {
        self.common = Common::prepare(a, b, &self.frames, self.softness, step);
        // A fixed joint is moved first, and a pulley pulls each of the two another way.
        self.common.torn = self.torn;
        if !matches!(self.kind, JointKind::Fixed(_) | JointKind::Pulley(_)) {
            let ends = [Vec3::ZERO, self.common.apart()];
            let open = self.kind.open(ends, self.common.q_a);
            self.common.ease(open, step);
        }
        match &mut self.kind {
            JointKind::Fixed(j) => j.prepare(&mut self.common, step),
            JointKind::Ball(j) => j.prepare(&self.common, step),
            JointKind::Hinge(j) => j.prepare(&mut self.common, a, b, step),
            JointKind::Slider(j) => j.prepare(&mut self.common, a, b, step),
            JointKind::Distance(j) => j.prepare(&mut self.common, a, b, step),
            JointKind::SwingTwist(j) => j.prepare(&self.common, step),
            JointKind::Free(j) => j.prepare(&self.common, step),
            JointKind::Gear(j) => j.prepare(&self.common, step),
            JointKind::RackAndPinion(j) => j.prepare(&self.common, b.centre, step),
            JointKind::Pulley(j) => j.prepare(&mut self.common, [a.centre, b.centre], step),
        }
    }

    /// Takes the inertia that its bodies have now, where one has turned far since the step began. With that
    /// of before, a push across a thin limb would be partly one along it, about which it turns a hundred
    /// times as easily, and energy would come from nowhere.
    pub(crate) fn weigh(&mut self, a: &State, b: &State, inverses: [Option<Mat3>; 2]) {
        if matches!(self.kind, JointKind::Ball(_)) {
            // `Ball` rotates its start-of-step inverse inertias by each body's incremental turn on
            // every substep, so they stay aligned with the anchor arms even under small swings.
            return;
        }
        let common = &mut self.common;
        common.inv_i_a = inverses[0].unwrap_or(common.inv_i_a);
        common.inv_i_b = inverses[1].unwrap_or(common.inv_i_b);
        match &mut self.kind {
            JointKind::Fixed(j) => j.weigh(common),
            JointKind::Ball(_) => unreachable!(),
            JointKind::Hinge(j) => {
                j.axis = quat_axis_x(common.rotations(a, b).0);
                j.weigh(common);
            }
            JointKind::Slider(j) => j.weigh(common),
            JointKind::SwingTwist(j) => j.weigh(common),
            JointKind::Free(j) => j.weigh(common),
            // These work out what they need each time.
            JointKind::Distance(_)
            | JointKind::Gear(_)
            | JointKind::RackAndPinion(_)
            | JointKind::Pulley(_) => {}
        }
    }

    /// Applies the previous substep's accumulated impulses to the body velocities.
    pub fn warm(&mut self, a: &mut State, b: &mut State) {
        match &mut self.kind {
            JointKind::Fixed(j) => j.warm(&self.common, a, b),
            JointKind::Ball(j) => j.warm(&self.common, a, b),
            JointKind::Hinge(j) => j.warm(&self.common, a, b),
            JointKind::Slider(j) => j.warm(&self.common, a, b),
            JointKind::Distance(j) => j.warm(&self.common, a, b),
            JointKind::SwingTwist(j) => j.warm(&self.common, a, b),
            JointKind::Free(j) => j.warm(&self.common, a, b),
            JointKind::Gear(j) => j.warm(&self.common, a, b),
            JointKind::RackAndPinion(j) => j.warm(&self.common, a, b),
            JointKind::Pulley(j) => j.warm(&self.common, a, b),
        }
    }

    /// Solves the constraint for one substep. When `push` is true, position error is corrected;
    /// when false (the relax pass after moving), only velocity error is removed.
    pub fn solve(&mut self, a: &mut State, b: &mut State, step: &Step, push: bool) {
        match &mut self.kind {
            JointKind::Fixed(j) => j.solve(&self.common, a, b, step, push),
            JointKind::Ball(j) => j.solve(&self.common, a, b, step, push),
            JointKind::Hinge(j) => j.solve(&mut self.common, a, b, step, push),
            JointKind::Slider(j) => j.solve(&mut self.common, a, b, step, push),
            JointKind::Distance(j) => j.solve(&mut self.common, a, b, step, push),
            JointKind::SwingTwist(j) => j.solve(&self.common, a, b, step, push),
            JointKind::Free(j) => j.solve(&self.common, a, b, step, push),
            JointKind::Gear(j) => j.solve(&self.common, a, b, step, push),
            JointKind::RackAndPinion(j) => j.solve(&self.common, a, b, step, push),
            JointKind::Pulley(j) => j.solve(&mut self.common, a, b, step, push),
        }
    }

    /// Reaction force (newtons) and torque (newton metres) held in the last step, in world space.
    pub fn load(&self, step: &Step) -> (Vec3, Vec3) {
        let inv_h = step.per_h;
        match &self.kind {
            JointKind::Fixed(j) => j.load(inv_h),
            JointKind::Ball(j) => j.load(inv_h),
            JointKind::Hinge(j) => j.load(inv_h),
            JointKind::Slider(j) => j.load(inv_h),
            JointKind::Distance(j) => j.load(&self.common, inv_h),
            JointKind::SwingTwist(j) => j.load(inv_h),
            JointKind::Free(j) => j.load(inv_h),
            JointKind::Gear(j) => j.load(inv_h),
            JointKind::RackAndPinion(j) => j.load(inv_h),
            JointKind::Pulley(j) => j.load(inv_h),
        }
    }

    /// Whether going through it once in a substep is not enough: what it carries would make the lighter of the two
    /// much faster in that time, as a light link does that hangs between heavy ones, or its ends are apart.
    ///
    /// If it carries more than any load it forgets that. Joints that want opposite things of a body that can
    /// hardly move push harder in each step, until no number says how hard any more.
    pub(crate) fn strains(&mut self, a: &Body, b: &Body, step: &Step) -> bool {
        let (force, torque) = self.load(step);
        let push = force * (step.h * a.inverse_mass.max(b.inverse_mass));
        let twist = torque * step.h;
        let turns = [a, b].map(|body| (body.inverse_inertia * twist).length_sq());
        let most = MOST_CARRIED * MOST_CARRIED;
        // Neither if one of them is not a number.
        let fine = push.length_sq() <= most && turns[0] <= most && turns[1] <= most;
        if !fine {
            self.reset_impulses();
        }
        self.torn || !fine || push.length_sq() > HARD_HIT_SQ
    }

    /// Magnitude of the muscle torque held in the last substep, in newton metres (zero if the
    /// joint has no muscle).
    pub fn muscle_torque(&self, step: &Step) -> f32 {
        let inv_h = step.per_h;
        match &self.kind {
            JointKind::Ball(j) if j.muscle.is_some() => j.muscle_impulse.length() * inv_h,
            JointKind::SwingTwist(j) if j.muscle.is_some() => j.muscle_impulse.length() * inv_h,
            JointKind::Hinge(j) if j.muscle.is_some() => j.drive_impulse.abs() * inv_h,
            JointKind::Free(j) if j.muscle.is_some() => j.muscle_impulse.length() * inv_h,
            _ => 0.0,
        }
    }

    /// Current joint coordinate (hinge angle in radians, slider travel in metres, or distance
    /// between anchor points in metres; zero for kinds without a single scalar coordinate).
    pub fn position(&self) -> f32 {
        self.common.position
    }

    /// Exact joint coordinate computed directly from the bodies' current poses, useful even before
    /// the first step.
    pub fn position_of(&self, a: &Body, b: &Body) -> f32 {
        let fa = a.pose.then(&self.frames[0]);
        let fb = b.pose.then(&self.frames[1]);
        match &self.kind {
            JointKind::Fixed(_)
            | JointKind::Ball(_)
            | JointKind::SwingTwist(_)
            | JointKind::Free(_)
            | JointKind::Gear(_)
            | JointKind::RackAndPinion(_) => 0.0,
            JointKind::Hinge(_) => {
                let mut qb = fb.turn;
                if fa.turn.dot(qb) < 0.0 {
                    qb = -qb;
                }
                twist_angle_x(fa.turn.conjugate() * qb)
            }
            JointKind::Slider(_) => {
                let axis = fa.turn.rotate_vec(Vec3::X);
                (fb.at - fa.at).dot(axis)
            }
            JointKind::Distance(_) => (fb.at - fa.at).length(),
            JointKind::Pulley(j) => {
                (fa.at - j.fixed_a).length() + j.ratio * (fb.at - j.fixed_b).length()
            }
        }
    }

    /// Clears all warm-start impulses (for example after teleporting a body or changing limits).
    pub fn reset_impulses(&mut self) {
        match &mut self.kind {
            JointKind::Fixed(j) => j.reset_impulses(),
            JointKind::Ball(j) => j.reset_impulses(),
            JointKind::Hinge(j) => j.reset_impulses(),
            JointKind::Slider(j) => j.reset_impulses(),
            JointKind::Distance(j) => j.reset_impulses(),
            JointKind::SwingTwist(j) => j.reset_impulses(),
            JointKind::Free(j) => j.reset_impulses(),
            JointKind::Gear(j) => j.reset_impulses(),
            JointKind::RackAndPinion(j) => j.reset_impulses(),
            JointKind::Pulley(j) => j.reset_impulses(),
        }
    }

    /// Sets or clears the drive of a hinge or slider.
    pub fn set_drive(&mut self, drive: Option<Drive>) -> Result<(), JointError> {
        if let Some(d) = &drive {
            d.check()?;
        }
        match &mut self.kind {
            JointKind::Hinge(h) => {
                if h.drive != drive {
                    h.drive_impulse = 0.0;
                    h.muscle = None;
                    h.drive = drive;
                }
                Ok(())
            }
            JointKind::Slider(s) => {
                if s.drive != drive {
                    s.drive_impulse = 0.0;
                    s.drive = drive;
                }
                Ok(())
            }
            _ => Err(JointError::Invalid("joint does not take a single drive")),
        }
    }

    /// Sets or clears the pose muscle of a ball, swing-twist, hinge, or free joint.
    pub fn set_muscle(&mut self, muscle: Option<Muscle>) -> Result<(), JointError> {
        if let Some(m) = &muscle {
            m.check()?;
        }
        match &mut self.kind {
            JointKind::Ball(b) => {
                b.muscle = muscle;
                if b.muscle.is_none() {
                    b.muscle_impulse = Vec3::ZERO;
                }
                Ok(())
            }
            JointKind::SwingTwist(s) => {
                s.muscle = muscle;
                if s.muscle.is_none() {
                    s.muscle_impulse = Vec3::ZERO;
                }
                Ok(())
            }
            JointKind::Hinge(h) => {
                h.drive = None;
                h.muscle = muscle;
                if h.muscle.is_none() {
                    h.drive_impulse = 0.0;
                }
                Ok(())
            }
            JointKind::Free(f) => {
                f.muscle = muscle;
                if f.muscle.is_none() {
                    f.muscle_impulse = Vec3::ZERO;
                }
                Ok(())
            }
            _ => Err(JointError::Invalid("joint cannot have a muscle")),
        }
    }
}

impl JointKind {
    /// How much of the way from the end on the first to that on the second must not be, for a frame on the
    /// first that is turned like this. For a pulley how much rope is too much, along that on the first.
    pub(crate) fn open(&self, ends: [Vec3; 2], turn: Quat) -> Vec3 {
        let apart = ends[1] - ends[0];
        let beyond = |at: f32, [low, high]: [f32; 2]| at - at.min(high).max(low);
        match self {
            JointKind::Ball(_) | JointKind::Hinge(_) | JointKind::SwingTwist(_) => apart,
            JointKind::Fixed(j) if j.linear_hertz == 0.0 => apart,
            JointKind::Slider(j) => {
                let axis = turn.rotate_vec(Vec3::X);
                let along = apart.dot(axis);
                let limits = j.limits.unwrap_or([f32::NEG_INFINITY, f32::INFINITY]);
                apart - axis * (along - beyond(along, limits))
            }
            JointKind::Distance(j) => {
                let long = apart.length();
                let rod = j.spring.is_none().then_some([j.length; 2]);
                match j.limits.or(rod) {
                    Some(limits) if long > 0.0 => apart * (beyond(long, limits) / long),
                    _ => Vec3::ZERO,
                }
            }
            JointKind::Free(j) => {
                let axes = [Vec3::X, Vec3::Y, Vec3::Z].map(|axis| turn.rotate_vec(axis));
                let mut open = Vec3::ZERO;
                for (axis, motion) in axes.into_iter().zip(&j.linear) {
                    let limits = match *motion {
                        AxisMotion::Free => continue,
                        AxisMotion::Locked => [0.0; 2],
                        AxisMotion::Limited { lower, upper } => [lower, upper],
                    };
                    open += axis * beyond(apart.dot(axis), limits);
                }
                open
            }
            JointKind::Pulley(j) => {
                let [a, b] = [ends[0] - j.fixed_a, ends[1] - j.fixed_b];
                let long = a.length() + j.ratio * b.length();
                normalize_or_zero(a) * beyond(long, [j.min_length, j.max_length])
            }
            _ => Vec3::ZERO,
        }
    }

    /// Whether the two go the same way in the long run.
    pub(crate) fn holds(&self) -> bool {
        match self {
            JointKind::Gear(_) | JointKind::RackAndPinion(_) | JointKind::Pulley(_) => false,
            JointKind::Free(j) => !j.linear.iter().any(|m| matches!(m, AxisMotion::Free)),
            _ => true,
        }
    }

    pub fn check(&self) -> Result<(), JointError> {
        match self {
            JointKind::Fixed(j) => j.check(),
            JointKind::Ball(j) => j.check(),
            JointKind::Hinge(j) => j.check(),
            JointKind::Slider(j) => j.check(),
            JointKind::Distance(j) => j.check(),
            JointKind::SwingTwist(j) => j.check(),
            JointKind::Free(j) => j.check(),
            JointKind::Gear(j) => j.check(),
            JointKind::RackAndPinion(j) => j.check(),
            JointKind::Pulley(j) => j.check(),
        }
    }
}

impl Common {
    pub(crate) fn prepare(
        a: &Body,
        b: &Body,
        frames: &[Pose; 2],
        softness: Option<(f32, f32)>,
        step: &Step,
    ) -> Self {
        let inv_m_a = effective_inv_mass(a);
        let inv_m_b = effective_inv_mass(b);
        let inv_i_a = effective_inv_inertia(a);
        let inv_i_b = effective_inv_inertia(b);
        let fixed_rotation = (a.flags & flag::DYNAMIC == 0
            || a.flags & (8 | 16 | 32) == (8 | 16 | 32))
            && (b.flags & flag::DYNAMIC == 0 || b.flags & (8 | 16 | 32) == (8 | 16 | 32));
        let linear_locked = ((a.flags & flag::DYNAMIC != 0) && (a.flags & 7 != 0))
            || ((b.flags & flag::DYNAMIC != 0) && (b.flags & 7 != 0));

        let q_a = a.pose.turn * frames[0].turn;
        let q_b = b.pose.turn * frames[1].turn;
        let r_a = a.pose.turn.rotate_vec(frames[0].at - a.local_centre);
        let r_b = b.pose.turn.rotate_vec(frames[1].at - b.local_centre);
        let delta_centre = b.centre - a.centre;

        let trace = |m: &Mat3| m.cols[0].x + m.cols[1].y + m.cols[2].z;
        let (turn_a, turn_b) = (trace(&inv_i_a), trace(&inv_i_b));
        let (mut least_move, mut least_turn, mut gives) = (0.0, 0.0, 0.0);
        if (a.flags | b.flags) & (8 | 16 | 32) != 0 {
            least_turn = HELD * (turn_a + turn_b);
        }
        if linear_locked {
            let arms = turn_a * r_a.length_sq() + turn_b * r_b.length_sq();
            let most = a.inverse_mass + b.inverse_mass + arms;
            least_move = HELD * most;
            gives = GIVES * most;
        }

        let soft = match softness {
            Some((hertz, damping)) if hertz > 0.0 => {
                Soft::new(hertz.min(0.25 * step.per_h), damping, step.h)
            }
            _ => step.joint,
        };

        Self {
            inv_m_a,
            inv_m_b,
            inv_i_a,
            inv_i_b,
            r_a,
            r_b,
            delta_centre,
            q_a,
            q_b,
            soft,
            position: 0.0,
            spins: a.spin.length_sq().max(b.spin.length_sq()).sqrt(),
            fixed_rotation,
            linear_locked,
            least_move,
            least_turn,
            gives,
            torn: false,
        }
    }

    /// What it weighs to turn the two about an axis about which a twist of one makes them turn this fast.
    pub(crate) fn turned(&self, k: f32) -> f32 {
        1.0 / (k + self.gives_turn())
    }

    /// See [`TURN_GIVES`].
    pub(crate) fn gives_turn(&self) -> f32 {
        self.least_turn * TURN_GIVES
    }

    /// As [`Common::prepare`], for joints that hold two ends together.
    pub(crate) fn of_ends(a: &Body, b: &Body, joint: &Joint, step: &Step) -> Self {
        let mut common = Self::prepare(a, b, &joint.frames, joint.softness, step);
        common.torn = joint.torn;
        common.ease(common.apart(), step);
        common
    }

    /// From the end on the first to that on the second when the step begins.
    pub(crate) fn apart(&self) -> Vec3 {
        (self.r_b - self.r_a) + self.delta_centre
    }

    /// Closes what is far open more slowly. `open` is what must close.
    ///
    /// The speed with which a joint closes is taken away again at the end of a substep, but only as long
    /// as the two lie as before. If closing turns them far, what is taken away is something else than what
    /// was given: a lamp that was pulled over three metres circled at 339 m/s for ever.
    ///
    /// Only for what somebody put there. A joint that is open because it carries much needs all its speed.
    pub(crate) fn ease(&mut self, open: Vec3, step: &Step) {
        if !self.torn {
            return;
        }
        let close = open * self.soft.bias;
        let close_sq = close.length_sq();
        let least = self.r_a.length_sq().min(self.r_b.length_sq());
        let [most, turn] = self.closing(step);
        if close_sq <= most * most && close_sq <= turn * turn * least {
            return;
        }
        let push = solve_point_constraint(
            self.inv_m_a,
            self.inv_m_b,
            &self.inv_i_a,
            &self.inv_i_b,
            self.r_a,
            self.r_b,
            close,
        );
        let turns_a = (self.inv_i_a * self.r_a.cross(push)).length_sq();
        let turns_b = (self.inv_i_b * self.r_b.cross(push)).length_sq();
        let turns = turns_a.max(turns_b).sqrt();
        let part = (most / close_sq.sqrt()).min(turn / turns);
        if part < 1.0 {
            self.soft.bias *= part;
        }
    }

    /// How fast the ends of a joint may close, and how fast that may turn the two.
    pub(crate) fn closing(&self, step: &Step) -> [f32; 2] {
        let turn = CLOSING_TURN * step.per_h;
        // The faster they spin, the more of it goes elsewhere.
        [CLOSING_SPEED * (turn / self.spins.max(turn)), turn]
    }

    /// What a limit gives on top of what it has `given`, so that the two do not go further than the `room` that
    /// is left. It grows with `speed`, and a push of one gives a speed of one over `mass`.
    #[inline]
    pub(crate) fn stop(
        &self,
        step: &Step,
        push: bool,
        mass: f32,
        room: f32,
        speed: f32,
        given: f32,
    ) -> f32 {
        let (bias, share, back) = if room > 0.0 {
            (room * step.per_h, 1.0, 0.0)
        } else if push {
            (self.soft.bias * room, self.soft.mass, self.soft.impulse)
        } else {
            (0.0, 1.0, 0.0)
        };
        (-share * mass * (speed + bias) - back * given).max(-given)
    }

    /// The speed that a motor wants, but no faster towards a limit than `room` to the lower and to the upper one
    /// lets it, and back out of one as fast as [`Self::stop`] pushes. A motor that wants to go on against its limit
    /// makes both push harder from round to round, and an endless one got through.
    pub(crate) fn wanted(&self, step: &Step, push: bool, speed: f32, room: [f32; 2]) -> f32 {
        let [down, up] = room.map(|room| match room > 0.0 {
            true => room * step.per_h,
            false if push => room * self.soft.bias,
            false => 0.0,
        });
        speed.min(up).max(-down)
    }

    /// How much heavier it is to turn the two about `axis` with their ends held together, and no
    /// other turn left to them, than each about its own centre.
    pub(crate) fn times_to_turn(&self, axis: Vec3) -> f32 {
        let (shift, both, turn) = self.weights(self.r_a);
        let free = less(&turn, &(both * invert(&shift) * both.transpose()));
        let held = invert(&free);
        (axis.dot(turn * axis) * axis.dot(held * axis)).max(1.0)
    }

    /// How much heavier it is to move the two apart along `axis` while neither can turn or move
    /// aside, than to push them at their ends, the first at `r_a`.
    pub(crate) fn times_to_shift(&self, r_a: Vec3, axis: Vec3) -> f32 {
        let (shift, both, turn) = self.weights(r_a);
        let free = less(&shift, &(both.transpose() * invert(&turn) * both));
        let held = invert(&free);
        (axis.dot(shift * axis) * axis.dot(held * axis)).max(1.0)
    }

    /// What a push at the ends does to their speed, what it does to the spin, and what a turn does
    /// to the spin.
    fn weights(&self, r_a: Vec3) -> (Mat3, Mat3, Mat3) {
        let (a, b) = (skew(r_a), skew(self.r_b));
        let (spin_a, spin_b) = (self.inv_i_a * a, self.inv_i_b * b);
        let mass = Mat3::from_diagonal(self.inv_m_a + self.inv_m_b);
        let turned = add_mat3(&(a.transpose() * spin_a), &(b.transpose() * spin_b));
        (
            add_mat3(&mass, &turned),
            add_mat3(&spin_a, &spin_b),
            add_mat3(&self.inv_i_a, &self.inv_i_b),
        )
    }

    #[inline]
    pub(crate) fn anchors(&self, a: &State, b: &State) -> (Vec3, Vec3) {
        (a.turn().rotate_vec(self.r_a), b.turn().rotate_vec(self.r_b))
    }

    #[inline]
    pub(crate) fn rotations(&self, a: &State, b: &State) -> (Quat, Quat) {
        (a.turn() * self.q_a, b.turn() * self.q_b)
    }

    #[inline]
    pub(crate) fn separation(&self, a: &State, b: &State, r_a: Vec3, r_b: Vec3) -> Vec3 {
        (b.moved - a.moved) + (r_b - r_a) + self.delta_centre
    }
}

/// Per-axis linear inverse mass in world space, zeroing locked or non-dynamic axes.
#[inline]
pub(crate) fn effective_inv_mass(body: &Body) -> Vec3 {
    if body.flags & flag::DYNAMIC == 0 {
        return Vec3::ZERO;
    }
    let m = body.inverse_mass;
    Vec3::new(
        if body.flags & 1 != 0 { 0.0 } else { m },
        if body.flags & 2 != 0 { 0.0 } else { m },
        if body.flags & 4 != 0 { 0.0 } else { m },
    )
}

/// World-space inverse inertia with locked world rotation axes masked out (`M * I^-1 * M`),
/// explicitly symmetrized so scalar `Mat3` and wide `SymW` see identical off-diagonals.
#[inline]
pub(crate) fn effective_inv_inertia(body: &Body) -> Mat3 {
    if body.flags & flag::DYNAMIC == 0 {
        return Mat3::ZERO;
    }
    let lock = body.flags & (8 | 16 | 32);
    if lock == (8 | 16 | 32) {
        return Mat3::ZERO;
    }
    let i = body.inverse_inertia;
    let sym = Mat3::from_cols(
        Vec3::new(i.cols[0].x, i.cols[0].y, i.cols[0].z),
        Vec3::new(i.cols[0].y, i.cols[1].y, i.cols[1].z),
        Vec3::new(i.cols[0].z, i.cols[1].z, i.cols[2].z),
    );
    if lock == 0 {
        return sym;
    }
    let m = Vec3::new(
        if body.flags & 8 != 0 { 0.0 } else { 1.0 },
        if body.flags & 16 != 0 { 0.0 } else { 1.0 },
        if body.flags & 32 != 0 { 0.0 } else { 1.0 },
    );
    Mat3::from_cols(
        sym.cols[0] * m * m.x,
        sym.cols[1] * m * m.y,
        sym.cols[2] * m * m.z,
    )
}

/// Local `+X` axis rotated by unit quaternion `q` (matches wide `QuatW::axis_x` bit-for-bit).
#[inline]
pub(crate) fn quat_axis_x(q: Quat) -> Vec3 {
    Vec3::new(
        1.0 - 2.0 * (q.y * q.y + q.z * q.z),
        2.0 * (q.x * q.y + q.w * q.z),
        2.0 * (q.x * q.z - q.w * q.y),
    )
}

#[inline]
pub(crate) fn add_mat3(a: &Mat3, b: &Mat3) -> Mat3 {
    Mat3::from_cols(
        a.cols[0] + b.cols[0],
        a.cols[1] + b.cols[1],
        a.cols[2] + b.cols[2],
    )
}

/// Writes velocity and spin back to `state` only if it is dynamic.
#[inline]
pub(crate) fn write_back(state: &mut State, v: Vec3, w: Vec3) {
    if state.flags & flag::DYNAMIC != 0 {
        state.velocity = v;
        state.spin = w;
    }
}

/// Pushes the two ends at `arms` so that they no longer go apart with the speed `apart`, adds that to what
/// was `given` before and returns it. `soft` is the share of the mass and of the impulse, see [`Soft`].
#[inline]
pub(crate) fn hold_ends(
    common: &Common,
    [i_a, i_b]: [&Mat3; 2],
    [r_a, r_b]: [Vec3; 2],
    apart: Vec3,
    [mass, impulse]: [f32; 2],
    given: &mut Vec3,
) -> Vec3 {
    let (mut m_a, mut apart) = (common.inv_m_a, apart);
    if common.gives > 0.0 {
        m_a += Vec3::splat(common.gives);
        apart += *given * common.gives;
    }
    let sol = solve_point_constraint(m_a, common.inv_m_b, i_a, i_b, r_a, r_b, apart);
    let push = sol * (-mass) - *given * impulse;
    *given += push;
    push
}

/// Solves `K * x = rhs` for a 3D point-to-point constraint:
/// `K = diag(mA + mB) - skew(rA) * iA * skew(rA) - skew(rB) * iB * skew(rB)`.
#[inline]
pub(crate) fn solve_point_constraint(
    m_a: Vec3,
    m_b: Vec3,
    i_a: &Mat3,
    i_b: &Mat3,
    r_a: Vec3,
    r_b: Vec3,
    rhs: Vec3,
) -> Vec3 {
    let axy = r_a.z * i_a.cols[1].y - r_a.y * i_a.cols[2].y;
    let axz = r_a.z * i_a.cols[1].z - r_a.y * i_a.cols[2].z;
    let ay = i_a.cols[2] * r_a.x - i_a.cols[0] * r_a.z;
    let az = i_a.cols[0] * r_a.y - i_a.cols[1] * r_a.x;

    let bxy = r_b.z * i_b.cols[1].y - r_b.y * i_b.cols[2].y;
    let bxz = r_b.z * i_b.cols[1].z - r_b.y * i_b.cols[2].z;
    let by = i_b.cols[2] * r_b.x - i_b.cols[0] * r_b.z;
    let bz = i_b.cols[0] * r_b.y - i_b.cols[1] * r_b.x;

    let m = m_a + m_b;
    let kxx = (axy * r_a.z - axz * r_a.y) + (bxy * r_b.z - bxz * r_b.y) + m.x;
    let kyy = (ay.z * r_a.x - ay.x * r_a.z) + (by.z * r_b.x - by.x * r_b.z) + m.y;
    let kzz = (az.x * r_a.y - az.y * r_a.x) + (bz.x * r_b.y - bz.y * r_b.x) + m.z;
    let kxy = (ay.y * r_a.z - ay.z * r_a.y) + (by.y * r_b.z - by.z * r_b.y);
    let kxz = (az.y * r_a.z - az.z * r_a.y) + (bz.y * r_b.z - bz.z * r_b.y);
    let kyz = (az.z * r_a.x - az.x * r_a.z) + (bz.z * r_b.x - bz.x * r_b.z);

    let near = near_one(kxx + kyy + kzz);
    let [kxx, kyy, kzz, kxy, kxz, kyz] = [kxx, kyy, kzz, kxy, kxz, kyz].map(|k| k * near);

    let cxx = kyy * kzz - kyz * kyz;
    let cyy = kxx * kzz - kxz * kxz;
    let czz = kxx * kyy - kxy * kxy;
    let cxy = kxz * kyz - kxy * kzz;
    let cxz = kxy * kyz - kyy * kxz;
    let cyz = kxy * kxz - kxx * kyz;

    let det = kxx * cxx + kxy * cxy + kxz * cxz;
    if det > PLAIN {
        let inv = near / det;
        return Vec3::new(
            inv * (cxx * rhs.x + cxy * rhs.y + cxz * rhs.z),
            inv * (cxy * rhs.x + cyy * rhs.y + cyz * rhs.z),
            inv * (cxz * rhs.x + cyz * rhs.y + czz * rhs.z),
        );
    }

    let k = [[kxx, kxy, kxz], [kxy, kyy, kyz], [kxz, kyz, kzz]];
    Vec3::from_array(solve_what_moves(k, (rhs * near).to_array()))
}

fn less(a: &Mat3, b: &Mat3) -> Mat3 {
    let [x, y, z] = [0, 1, 2].map(|i| a.cols[i] - b.cols[i]);
    Mat3::from_cols(x, y, z)
}

/// Solves a 3D rotational muscle (force-based PD controller) toward `muscle.target`, updating
/// `impulse`, `w_a`, and `w_b`.
#[inline]
pub(crate) fn solve_muscle_3d(
    muscle: &Muscle,
    common: &Common,
    quat_a: Quat,
    rel_q: Quat,
    h: f32,
    impulse: &mut Vec3,
    w: &mut [Vec3; 2],
) {
    let denom = muscle.stiffness * h + muscle.damping;
    if denom <= 0.0 || muscle.max_torque <= 0.0 {
        *impulse = Vec3::ZERO;
        return;
    }
    let gamma = 1.0 / (h * denom);
    let beta = muscle.stiffness / denom;

    // Error vector in world space: positive when B must rotate negatively to reach target.
    let delta_rot = delta_quat_to_rotation(rel_q, muscle.target);
    let c = -quat_a.rotate_vec(delta_rot);

    let k = Mat3::from_cols(
        common.inv_i_a.cols[0] + common.inv_i_b.cols[0] + Vec3::new(gamma, 0.0, 0.0),
        common.inv_i_a.cols[1] + common.inv_i_b.cols[1] + Vec3::new(0.0, gamma, 0.0),
        common.inv_i_a.cols[2] + common.inv_i_b.cols[2] + Vec3::new(0.0, 0.0, gamma),
    );
    let k_inv = invert(&k);

    let cdot = w[1] - w[0];
    let rhs = cdot + c * beta + *impulse * gamma;
    let delta = -(k_inv * rhs);

    let old = *impulse;
    let mut next = old + delta;
    let max_imp = muscle.max_torque * h;
    let len_sq = next.length_sq();
    if len_sq > max_imp * max_imp {
        next *= max_imp / len_sq.sqrt();
    }
    let applied = next - old;
    *impulse = next;

    w[0] -= common.inv_i_a * applied;
    w[1] += common.inv_i_b * applied;
}

/// Pseudo angular velocity from `q` to `target`: `2 * ((target - s) * conj(s)).v`.
/// Follows Box3D's `b3DeltaQuatToRotation`.
#[inline]
pub(crate) fn delta_quat_to_rotation(q: Quat, target: Quat) -> Vec3 {
    let s = if q.dot(target) < 0.0 { -q } else { q };
    let diff = Quat::new(
        target.w - s.w,
        target.x - s.x,
        target.y - s.y,
        target.z - s.z,
    );
    let prod = diff * s.conjugate();
    Vec3::new(2.0 * prod.x, 2.0 * prod.y, 2.0 * prod.z)
}

/// Twist angle around local `+X` in `[-π, π]`.
#[inline]
pub(crate) fn twist_angle_x(q: Quat) -> f32 {
    let twist = if q.w < 0.0 {
        crate::math::atan2(-q.x, -q.w)
    } else {
        crate::math::atan2(q.x, q.w)
    };
    2.0 * twist
}

/// Normalizes a vector, returning [`Vec3::ZERO`] when it is nearly zero.
#[inline]
pub(crate) fn normalize_or_zero(v: Vec3) -> Vec3 {
    let len_sq = v.length_sq();
    if len_sq > 1000.0 * f32::MIN_POSITIVE {
        v * (1.0 / len_sq.sqrt())
    } else {
        Vec3::ZERO
    }
}
