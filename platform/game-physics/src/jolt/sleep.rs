//! Putting bodies to sleep. Jolt has one sleep speed and time for a whole world, so it is told
//! never to, and each body's own are applied here, by Rapier's measure: the farthest point of the
//! body moves slower than twice its sleep speed, for its time, and so does all that touches it.

use super::{Jolt, Kind, vec3};
use crate::types::{BodySpec, Id};
use foundation::quat::Quat;
use foundation::vec::Vec3;
use jolt_bridge::{BodyId, State};
use std::collections::BTreeMap;

/// A body turning faster than this, in radians per second, is not still.
const SPINNING: f32 = std::f32::consts::FRAC_PI_2;

pub(crate) struct Sleep {
    speed: f32,
    after: f32,
    still: f32,
    /// Jolt had it asleep after the last step.
    asleep: bool,
    centre: Vec3,
    turn: Quat,
    /// How far the body reaches from its centre of mass.
    extent: f32,
}

impl Sleep {
    pub(crate) fn new(spec: &BodySpec, state: &State, bounds: [[f32; 3]; 2]) -> Self {
        let centre = vec3(state.centre);
        let [low, high] = bounds.map(vec3);
        let far = (high - centre).max(centre - low);
        Self {
            speed: spec.sleep_speed,
            after: spec.sleep_after,
            still: 0.0,
            asleep: false,
            centre,
            turn: Quat::from_xyzw(state.rotation),
            extent: far.length(),
        }
    }

    pub(crate) fn restart(&mut self) {
        self.still = 0.0;
    }

    pub(crate) fn set(&mut self, speed: f32, after: f32) {
        (self.speed, self.after) = (speed, after);
    }

    /// Takes in where an awake body got to in a step, and says whether it may sleep.
    fn ready(&mut self, state: &State, dt: f32) -> bool {
        let centre = vec3(state.centre);
        let turn = Quat::from_xyzw(state.rotation);
        if std::mem::take(&mut self.asleep) {
            self.still = 0.0;
        } else {
            // The most that any point of it can have moved.
            let moved = (centre - self.centre).length();
            let turned = turn.angular_distance(self.turn) * self.extent;
            let slow =
                (moved + turned) * 0.5 < self.speed * dt && vec3(state.spin).length() < SPINNING;
            self.still = if slow { self.still + dt } else { 0.0 };
        }
        (self.centre, self.turn) = (centre, turn);
        self.still >= self.after
    }
}

/// The island that a body is in.
fn root(islands: &mut [usize], mut at: usize) -> usize {
    while islands[at] != at {
        islands[at] = islands[islands[at]];
        at = islands[at];
    }
    at
}

impl Jolt {
    /// Puts to sleep every island of touching bodies of which all have been still long enough.
    pub(super) fn rest(&mut self, dt: f32) {
        let states = self.states();
        let mut awake: BTreeMap<Id, usize> = BTreeMap::new();
        let mut bodies: Vec<(BodyId, bool)> = Vec::new();
        for (id, state) in states {
            let Some(entity) = self.entities.get_mut(&id) else {
                continue;
            };
            let Some(body) = entity.body().filter(|_| entity.kind == Kind::Dynamic) else {
                continue;
            };
            if state.active == 0 {
                if let Some(sleep) = &mut entity.sleep {
                    sleep.asleep = true;
                }
                continue;
            }
            let ready = entity.sleep.as_mut().is_some_and(|s| s.ready(&state, dt));
            awake.insert(id, bodies.len());
            bodies.push((body, ready));
        }
        let mut islands: Vec<usize> = (0..bodies.len()).collect();
        let touching = self.touching.iter().filter(|(_, sensor)| !**sensor);
        let joined = self.joints.values().filter_map(|j| Some((j.a?, j.b)));
        for (a, b) in touching.map(|(&pair, _)| pair).chain(joined) {
            if let (Some(&a), Some(&b)) = (awake.get(&a), awake.get(&b)) {
                let (a, b) = (root(&mut islands, a), root(&mut islands, b));
                islands[a.max(b)] = a.min(b);
            }
        }
        let mut restless = vec![false; bodies.len()];
        for (at, &(_, ready)) in bodies.iter().enumerate() {
            let island = root(&mut islands, at);
            restless[island] |= !ready;
        }
        let mut asleep: Vec<BodyId> = bodies
            .iter()
            .enumerate()
            .filter(|&(at, _)| !restless[root(&mut islands, at)])
            .map(|(_, &(body, _))| body)
            .collect();
        // Jolt wakes what is joined to a body that is awake, so a kinematic one that is not
        // going anywhere sleeps too.
        let ends = self.joints.values();
        let ends = ends.flat_map(|joint| joint.a.into_iter().chain([joint.b]));
        asleep.extend(ends.filter_map(|id| self.entities.get(&id)?.idle()));
        self.jolt.sleep(&asleep);
    }
}
