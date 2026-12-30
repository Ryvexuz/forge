//! What a step tells the game.

use crate::body::Body;
use crate::collider::ColliderId;
use crate::contact::Contact;
use crate::math::Vec3;
use crate::world::JointId;

/// Two colliders, and what the game calls their bodies. Of a sensor and what it noticed, the sensor
/// is first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pair {
    pub colliders: [ColliderId; 2],
    pub users: [u64; 2],
    pub sensor: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Event {
    /// They touch since this step.
    Began { pair: Pair, blow: Blow },
    /// They no longer do, or one of them is gone.
    Ended { pair: Pair },
    /// It held more than it can, with so many newtons and newton metres, and is gone.
    Broke {
        joint: JointId,
        user: u64,
        force: f32,
        torque: f32,
    },
}

/// How two met. All zero for sensors.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Blow {
    /// The middle of where they pushed, in the world.
    pub at: Vec3,
    /// Of length one, from the first to the second.
    pub normal: Vec3,
    /// Newton seconds along the normal in the whole step.
    pub impulse: f32,
    /// How fast they closed in along the normal before the step, in metres per second. Zero if they
    /// did not.
    pub speed: f32,
}

impl Blow {
    /// After the solver was there.
    pub fn of(contact: &Contact, bodies: &[Body]) -> Self {
        let mut blow = Self::default();
        let mut most = -1.0;
        let (mut nearest, mut middle) = (Vec3::ZERO, Vec3::ZERO);
        let centre = bodies[contact.bodies[0] as usize].last_centre;
        for manifold in contact.manifolds() {
            blow.speed = blow.speed.max(manifold.pushes.met);
            for (point, &total) in manifold.points().iter().zip(&manifold.pushes.total) {
                blow.impulse += total;
                middle += point.a * total;
                if total > most {
                    most = total;
                    nearest = point.a;
                    blow.normal = manifold.normal;
                }
            }
        }
        // A box that lands flat hits with the middle of its side, not with one of its corners.
        let at = if blow.impulse > 0.0 {
            middle * (1.0 / blow.impulse)
        } else {
            nearest
        };
        blow.at = centre + at;
        blow
    }
}
