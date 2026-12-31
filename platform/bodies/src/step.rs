//! What one step is told, the same for contacts and joints.

use crate::math::Vec3;
use crate::tuning::MOST_SPEED;

/// A constraint that gives way like a damped spring, after Box2D's and Box3D's "soft step".
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Soft {
    /// Speed for each metre or radian that is wrong.
    pub bias: f32,
    pub mass: f32,
    /// How much of what it has pushed so far it lets go.
    pub impulse: f32,
}

impl Soft {
    /// Pushes with all it has and corrects no error.
    pub const RIGID: Self = Self {
        bias: 0.0,
        mass: 1.0,
        impulse: 0.0,
    };

    /// Swings `hertz` times in a second and calms down by `damping`, where 1 does not swing at all,
    /// over substeps of `h` seconds. With zero hertz it does nothing.
    pub fn new(hertz: f32, damping: f32, h: f32) -> Self {
        Self::heavier(hertz, damping, h, 1.0)
    }

    /// The same for something this many times as heavy as what the constraint sees of it.
    pub fn heavier(hertz: f32, damping: f32, h: f32, times: f32) -> Self {
        if hertz == 0.0 {
            return Self::default();
        }
        let omega = 2.0 * std::f32::consts::PI * hertz;
        let a = 2.0 * damping + h * omega;
        let b = h * omega * a * times;
        let c = 1.0 / (1.0 + b);
        Self {
            bias: omega / a,
            mass: b * c,
            impulse: c,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Step {
    /// The whole step, in seconds.
    pub dt: f32,
    pub substeps: u32,
    /// One substep.
    pub h: f32,
    pub per_h: f32,
    pub gravity: Vec3,
    /// Contacts between two that can be pushed, and with something that cannot.
    pub contact: Soft,
    pub fixed: Soft,
    /// Contacts of something [`crate::tuning::SMALL`]: as stiff as the substeps can follow.
    pub small: Soft,
    /// What keeps the ends of a joint together.
    pub joint: Soft,
    /// Fastest that an overlap is pushed apart, in metres per second.
    pub part_speed: f32,
    /// Fastest that anything moves, in metres per second.
    pub most_speed: f32,
}

impl Step {
    pub fn new(dt: f32, substeps: u32, gravity: Vec3) -> Self {
        let substeps = substeps.max(1);
        let h = dt / substeps as f32;
        let per_h = if h > 0.0 { 1.0 / h } else { 0.0 };
        // Stiffer than the substeps can follow would shake.
        let hertz = 30f32.min(0.125 * per_h);
        // Box3D uses 60 Hz at 4 substeps and scales up to 0.25 / h with more substeps; damping 3
        // keeps mass ~0.92 close to fixed contacts without over-driving thin limbs.
        let joint_hertz = 120f32.min(0.25 * per_h);
        Self {
            dt,
            substeps,
            h,
            per_h,
            gravity,
            contact: Soft::new(hertz, 10.0, h),
            fixed: Soft::new(2.0 * hertz, 5.0, h),
            small: Soft::new(0.25 * per_h, 5.0, h),
            joint: Soft::new(joint_hertz, 3.0, h),
            part_speed: 3.0,
            most_speed: MOST_SPEED,
        }
    }
}
