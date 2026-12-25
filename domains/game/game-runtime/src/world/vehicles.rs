//! Vehicles and their wheels.
//!
//! Where something drives is up to physics, which only knows the body of a vehicle and rays for its
//! wheels. The wheels of the level are put where those rays end. How far they have rolled is known
//! to every computer by itself, because a wheel turns too fast to send.

use std::collections::{BTreeMap, BTreeSet};
use std::f32::consts::TAU;

use foundation::quat::Quat;
use foundation::transform::Transform;
use foundation::vec::Vec3;
use game_physics::{
    VehicleInput, VehicleSpec, WheelSpec, WheelState, World as Physics, guess_engine,
};
use game_script::{EntityId, GameHost as _, LogLevel, Pedals, VehicleReport, WheelReport};

use super::state::{STEP, World, forward};

/// A vehicle that is further away than this after a step was put there, in metres.
const JUMP: f32 = 5.0;
/// The axle of a wheel, pointing so that a turn to the left about it rolls forwards.
const AXLE: Vec3 = Vec3::new(-1.0, 0.0, 0.0);

#[derive(Debug, Default)]
struct Car {
    /// In the order that physics has them.
    wheels: Vec<EntityId>,
    /// Whether physics has it.
    made: bool,
    spec: Option<VehicleSpec>,
    pedals: Pedals,
    /// Where it was after the last step.
    last: Option<Vec3>,
    /// How far each wheel has rolled, in radians.
    rolled: Vec<f32>,
}

#[derive(Debug, Default)]
pub struct Vehicles {
    all: BTreeMap<EntityId, Car>,
    /// To put on wheels before the next step.
    waiting: BTreeSet<EntityId>,
}

impl Vehicles {
    pub fn add(&mut self, id: EntityId) {
        self.all.insert(id, Car::default());
        self.waiting.insert(id);
    }

    pub fn has(&self, id: EntityId) -> bool {
        self.all.contains_key(&id)
    }

    /// What the driver of a vehicle does.
    pub fn pedals(&self, id: EntityId) -> Option<Pedals> {
        self.all.get(&id).map(|car| car.pedals)
    }

    /// The wheels of a vehicle that drives here.
    pub fn wheels(&self, id: EntityId) -> &[EntityId] {
        let car = self.all.get(&id).filter(|car| car.made);
        car.map_or(&[], |car| &car.wheels)
    }

    pub fn remove(&mut self, id: EntityId) {
        self.all.remove(&id);
    }

    /// The body of an entity or a wheel of it came, went or is another one now.
    pub fn touched(&mut self, id: EntityId) {
        if self.all.contains_key(&id) {
            self.waiting.insert(id);
        }
    }
}

fn input(pedals: Pedals) -> VehicleInput {
    VehicleInput {
        throttle: pedals.throttle,
        steer: pedals.steer,
        brake: pedals.brake,
        hand_brake: pedals.hand_brake,
        gear: pedals.gear,
    }
}

impl World {
    /// Puts vehicles on their wheels that wait for it.
    pub(super) fn mend_vehicles(&mut self) {
        for id in std::mem::take(&mut self.bodies.vehicles.waiting) {
            if let Err(why) = self.make_vehicle(id) {
                let name = self.entities.get(id).map(|entity| entity.name.clone());
                let name = name.unwrap_or_default();
                let text = format!("entity {id} `{name}` does not drive: {why}");
                self.log(LogLevel::Error, &text);
            }
        }
    }

    fn make_vehicle(&mut self, id: EntityId) -> Result<(), String> {
        let (Some(entity), true) = (
            self.entities.get(id),
            self.bodies.vehicles.all.contains_key(&id),
        ) else {
            return Ok(());
        };
        let Some(vehicle) = entity.components.vehicle else {
            return Ok(());
        };
        let scale = entity.world().scale;
        let gravity = -self.level.document.world.gravity[1];
        let mut wheels = Vec::new();
        for below in self.entities.children(id) {
            let Some(part) = self.entities.get(below) else {
                continue;
            };
            if let Some(wheel) = part.components.wheel {
                let at = part.start().translation;
                let at = Vec3::new(at.x * scale.x, at.y * scale.y, at.z * scale.z);
                let size = part.world().scale;
                wheels.push((below, wheel, at, size.y.abs().max(size.z.abs())));
            }
        }
        let count = wheels.len() as f32;
        let specs = wheels.iter().map(|(_, wheel, at, size)| {
            let rate = TAU * wheel.hertz;
            // Standing on all wheels, its weight has pushed the springs in by this much.
            let sag = (gravity / (rate * rate)).max(0.0);
            let travel = wheel.travel * size;
            WheelSpec {
                attach: *at + Vec3::Y * travel,
                radius: wheel.radius * size,
                rest_length: travel + sag,
                travel: travel + sag,
                stiffness: rate * rate / count,
                damping: 2.0 * wheel.damping * rate / count,
                steered: wheel.steered,
                driven: wheel.driven,
                braked: wheel.braked,
            }
        });
        let spec = VehicleSpec {
            wheels: specs.collect(),
            drive_force: vehicle.force,
            top_speed: vehicle.top,
            brake_force: vehicle.brake,
            max_steer: vehicle.steer.to_radians(),
            grip: vehicle.grip,
            drag: vehicle.drag,
            down_force: vehicle.down,
            stabilizer: vehicle.stabilizer,
            lock: vehicle.lock,
            roll: vehicle.roll,
            gears: vehicle.gears,
            backwards: true,
        };
        let here = self.moves_here(id) && self.bodies.is_whole(id);
        let physics = &mut self.bodies.physics;
        // It may have gone with its body. Another wheel does not stop those that it has.
        let before = physics.vehicle_motion(id).cloned();
        let _ = physics.remove_vehicle(id);
        let Some(car) = self.bodies.vehicles.all.get_mut(&id) else {
            return Ok(());
        };
        car.wheels = wheels.iter().map(|(wheel, ..)| *wheel).collect();
        car.rolled.resize(car.wheels.len(), 0.0);
        car.made = false;
        if spec.wheels.is_empty() {
            return Err("it has no wheels".to_owned());
        }
        if here {
            physics.add_vehicle(id, &spec).map_err(|e| e.to_string())?;
            let driven = physics.drive(id, input(car.pedals));
            driven.map_err(|e| e.to_string())?;
            if let Some(before) = before.filter(|before| before.wheels.len() == spec.wheels.len()) {
                let set = physics.set_vehicle_motion(id, &before);
                set.map_err(|e| e.to_string())?;
            }
            car.made = true;
        }
        car.spec = Some(spec);
        Ok(())
    }

    /// Moves the wheels along with their vehicles after a step.
    pub(super) fn turn_wheels(&mut self) {
        let mut all = std::mem::take(&mut self.bodies.vehicles.all);
        for (&id, car) in &mut all {
            let Some(at) = self.entities.get(id).map(|entity| entity.world()) else {
                continue;
            };
            let state = car.made.then(|| self.bodies.physics.vehicle(id)).flatten();
            // Ahead of the server some steps are driven twice, once a correction has put it back.
            // How far it is from there says what all of them together have rolled.
            let once = self.party.side.server || self.is_local(id);
            let way = at.translation - car.last.replace(at.translation).unwrap_or(at.translation);
            let way = if way.length() < JUMP {
                way.dot(forward(at.rotation))
            } else {
                0.0
            };
            for (i, wheel) in car.wheels.iter().enumerate() {
                let Some(part) = self.entities.get(*wheel) else {
                    continue;
                };
                let start = part.start().rotation;
                let place = part.world();
                let before = car.rolled[i];
                let rolls = part.components.wheel.map_or(1.0, |wheel| {
                    wheel.radius * place.scale.y.abs().max(place.scale.z.abs())
                });
                let mut now = before + way / rolls;
                if let Some(state) = state.as_ref().and_then(|state| state.wheels.get(i)) {
                    if once {
                        now = state.spin;
                    }
                    let steer = Quat::from_axis_angle(Vec3::Y, -state.steer);
                    let rotation = (at.rotation * steer * start).normalize();
                    let new = Transform::new(state.position, rotation, place.scale);
                    self.move_wheel(*wheel, new);
                }
                car.rolled[i] = now;
                if let Some(part) = self.entities.get_mut(*wheel) {
                    part.roll = Some((start.conjugate().rotate_vec(AXLE), [before, now]));
                }
            }
        }
        self.bodies.vehicles.all = all;
    }

    fn move_wheel(&mut self, wheel: EntityId, to: Transform) {
        /// Less than anybody sees, so that a vehicle at rest is no news.
        const STILL: f32 = 1.0e-4;
        let Some(now) = self.entities.get(wheel).map(|entity| entity.world()) else {
            return;
        };
        let turned = 1.0 - now.rotation.dot(to.rotation).abs();
        if (now.translation - to.translation).length() < STILL && turned < STILL * STILL {
            return;
        }
        self.entities
            .place(wheel, to, |_, _| false, &mut Vec::new());
        self.note(wheel);
    }

    pub(super) fn steer_vehicle(&mut self, id: EntityId, pedals: Pedals) -> Result<(), String> {
        let entity = self.known(id)?;
        if !self.bodies.vehicles.all.contains_key(&id) {
            return Err(format!("`{}` is not a vehicle", entity.name));
        }
        let Some(car) = self.bodies.vehicles.all.get_mut(&id) else {
            return Ok(());
        };
        if car.pedals == pedals {
            return Ok(());
        }
        car.pedals = pedals;
        if car.made {
            let physics: &mut Physics = &mut self.bodies.physics;
            let driven = physics.drive(id, input(pedals));
            driven.map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    pub(super) fn vehicle_report(&self, id: EntityId) -> Option<VehicleReport> {
        let car = self.bodies.vehicles.all.get(&id)?;
        if let Some(state) = car.made.then(|| self.bodies.physics.vehicle(id)).flatten() {
            let on_ground = state.wheels.iter().filter(|wheel| wheel.on_ground);
            return Some(VehicleReport {
                speed: state.speed,
                wheels_on_ground: on_ground.count() as u32,
                gear: state.gear,
                engine: state.turns,
            });
        }
        // Somebody else drives it here, who does not say more than where it is.
        let entity = self.entities.get(id)?;
        let (before, now) = (entity.before(), entity.world());
        let way = now.translation - before.translation;
        let speed = way.dot(forward(now.rotation)) / STEP as f32;
        let engine = car.spec.as_ref();
        let engine = engine.map(|spec| guess_engine(spec, &input(car.pedals), speed));
        let (gear, engine) = engine.unwrap_or_default();
        Some(VehicleReport {
            speed,
            wheels_on_ground: car.wheels.len() as u32,
            gear,
            engine,
        })
    }

    pub(super) fn wheel_reports(&self, id: EntityId) -> Option<Vec<WheelReport>> {
        let car = self.bodies.vehicles.all.get(&id)?;
        let state = car
            .made
            .then(|| self.bodies.physics.vehicle(id))
            .flatten()?;
        let wheels = car.wheels.iter().zip(state.wheels);
        let report = |(id, wheel): (&EntityId, WheelState)| WheelReport {
            wheel: *id,
            contact: wheel.contact.map(|(at, up)| [at, up]),
            ground: wheel.ground,
            load: wheel.load,
            slides: wheel.slides,
        };
        Some(wheels.map(report).collect())
    }
}
