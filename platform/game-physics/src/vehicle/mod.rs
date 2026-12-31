//! A wheeled vehicle: a dynamic chassis on springs, with tyres that hold as well as their load and
//! slip allow.
//!
//! Wheels are no bodies. A ray finds the ground under each, and what spring and tyre do there acts
//! on the chassis. One step of the world is some smaller ones for them, because a wheel is light
//! and answers fast.

mod engine;
mod tyre;

use crate::cover::grip_on;
use crate::shape::finite;
use crate::types::{
    Error, Id, VehicleInput, VehicleMotion, VehicleSpec, VehicleState, WheelSpec, WheelState,
};
use crate::world::{World, velocity_at};
use bodies::body::{Body, BodyId, Kind as Moves};
use bodies::math::{Mat3, Pose, atan2, outside, quat_from_axis_angle, sin_cos};
use foundation::vec::Vec3;
use tyre::{Touch, Ways};

/// Smaller steps in each step.
const PARTS: usize = 4;
/// Mass of a wheel in parts of that of the vehicle.
const WHEEL_MASS: f32 = 0.015;
/// Resistance of a rolling tyre in parts of its load.
const ROLLS: f32 = 0.01;
/// Load that the hand brake can hold, in parts of the weight.
const HAND_BRAKE: f32 = 1.5;
/// A spring that is all the way in is as hard as a stone, but does not throw the vehicle: it comes
/// out by this part of the way too far in each small step, and at most so fast.
const STOP_SOFT: f32 = 0.1;
const STOP_SPEED: f32 = 2.0;
/// Wheels that are not further apart along the vehicle share an axle.
const AXLE: f32 = 0.15;

pub(crate) struct Vehicle {
    spec: VehicleSpec,
    input: VehicleInput,
    motion: VehicleMotion,
    wheels: Vec<Wheel>,
    /// Pairs of wheels that share an axle.
    axles: Vec<(usize, usize)>,
}

/// How a wheel is after the last step.
#[derive(Clone, Debug, Default)]
struct Wheel {
    /// From where the spring is fixed to the middle of the wheel.
    length: f32,
    angle: f32,
    /// In radians, to the left.
    steer: f32,
    ground: Option<Ground>,
}

#[derive(Clone, Debug)]
struct Ground {
    body: BodyId,
    id: Id,
    at: Vec3,
    normal: Vec3,
    /// How the ground moves there.
    moves: Vec3,
    /// In newtons.
    load: f32,
    /// How the tyre slides over the ground, along and across.
    slides: Ways,
    /// What the tyres hold here in parts of what they usually do.
    grip: f32,
}

fn wheel_ok(w: &WheelSpec) -> bool {
    finite(w.attach)
        && w.radius > 0.0
        && w.rest_length > 0.0
        && w.travel >= 0.0
        && w.stiffness > 0.0
        && w.damping >= 0.0
}

fn facing(spec: &VehicleSpec) -> f32 {
    if spec.backwards { -1.0 } else { 1.0 }
}

/// The velocity of the chassis while the wheels act on it.
struct Chassis {
    velocity: Vec3,
    spin: Vec3,
    centre: Vec3,
    inv_mass: f32,
    inv_inertia: Mat3,
}

impl Chassis {
    fn at(&self, point: Vec3) -> Vec3 {
        self.velocity + self.spin.cross(point - self.centre)
    }

    fn push(&mut self, impulse: Vec3, point: Vec3) {
        self.velocity += impulse * self.inv_mass;
        self.spin += self
            .inv_inertia
            .mul_vec3((point - self.centre).cross(impulse));
    }

    /// How much faster it gets there for one newton second in some direction.
    fn answers(&self, way: Vec3, point: Vec3) -> f32 {
        let arm = (point - self.centre).cross(way);
        self.inv_mass + arm.dot(self.inv_inertia.mul_vec3(arm))
    }
}

/// How fast the wheels turn that roll along with a body.
fn rolling(body: &Body, spec: &VehicleSpec) -> Vec<f32> {
    let ahead = body.pose.way(Vec3::Z) * facing(spec);
    let speed = body.velocity.dot(ahead);
    spec.wheels
        .iter()
        .map(|wheel| speed / wheel.radius)
        .collect()
}

/// Whether something under the wheels went away or moves. Nothing else touches it there, so nothing
/// else would wake it.
fn ground_moves(wheels: &[Wheel], engine: &bodies::world::World) -> bool {
    let mut below = wheels.iter().filter_map(|wheel| wheel.ground.as_ref());
    below.any(|ground| {
        engine.body(ground.body).is_none_or(|body| {
            let moves = body.velocity != Vec3::ZERO || body.spin != Vec3::ZERO;
            body.kind != Moves::Static && body.is_awake() && moves
        })
    })
}

/// The gear of a vehicle that somebody else drives at some speed, and how fast its engine turns in
/// parts of the most.
pub fn guess_engine(spec: &VehicleSpec, input: &VehicleInput, speed: f32) -> (i8, f32) {
    engine::guess(spec, input, speed)
}

impl World {
    /// Puts wheels on the dynamic body `chassis`. It faces its +z, with its
    /// right hand side at -x, unless `backwards` turns that around.
    pub fn add_vehicle(&mut self, chassis: Id, spec: &VehicleSpec) -> Result<(), Error> {
        let (_, body) = self.dynamic(chassis)?;
        // It may be on its way already.
        let wheels = rolling(body, spec);
        if self.vehicles.contains_key(&chassis) {
            return Err(Error::Exists(chassis));
        }
        let from_zero = [
            spec.drive_force,
            spec.brake_force,
            spec.max_steer,
            spec.grip,
            spec.drag,
            spec.down_force,
            spec.stabilizer,
        ];
        let ok = !spec.wheels.is_empty()
            && spec.wheels.iter().all(wheel_ok)
            && from_zero.iter().all(|x| *x >= 0.0 && x.is_finite())
            && spec.top_speed > 0.0
            && (0.0..=1.0).contains(&spec.lock)
            && (0.0..=1.0).contains(&spec.roll)
            && spec.gears <= 12;
        if !ok {
            return Err(Error::Invalid("vehicle"));
        }
        let wheel = |wheel: &WheelSpec| Wheel {
            length: wheel.rest_length,
            ..Wheel::default()
        };
        let mut axles = Vec::new();
        for (a, left) in spec.wheels.iter().enumerate() {
            for (b, right) in spec.wheels.iter().enumerate().skip(a + 1) {
                let across = (left.attach.x - right.attach.x).abs() > AXLE;
                let along = (left.attach.z - right.attach.z).abs() <= AXLE;
                if across && along {
                    axles.push((a, b));
                }
            }
        }
        self.vehicles.insert(
            chassis,
            Vehicle {
                spec: spec.clone(),
                input: VehicleInput::default(),
                motion: VehicleMotion {
                    wheels,
                    ..VehicleMotion::default()
                },
                wheels: spec.wheels.iter().map(wheel).collect(),
                axles,
            },
        );
        Ok(())
    }

    /// Takes the wheels off again. The body stays.
    pub fn remove_vehicle(&mut self, chassis: Id) -> Result<(), Error> {
        let gone = self.vehicles.remove(&chassis);
        gone.map(|_| ()).ok_or(Error::Unknown(chassis))
    }

    /// Sets the pedals and wheel, which stay where put.
    pub fn drive(&mut self, chassis: Id, input: VehicleInput) -> Result<(), Error> {
        let parts = [input.throttle, input.steer, input.brake, input.hand_brake];
        if !parts.into_iter().all(f32::is_finite) {
            return Err(Error::Invalid("vehicle input"));
        }
        let vehicle = self
            .vehicles
            .get_mut(&chassis)
            .ok_or(Error::Unknown(chassis))?;
        let input = VehicleInput {
            throttle: input.throttle.clamp(-1.0, 1.0),
            steer: input.steer.clamp(-1.0, 1.0),
            brake: input.brake.clamp(0.0, 1.0),
            hand_brake: input.hand_brake.clamp(0.0, 1.0),
            gear: input.gear,
        };
        if vehicle.input != input {
            vehicle.input = input;
            self.wake(chassis);
        }
        Ok(())
    }

    /// What of a vehicle goes on by itself, next to its body.
    pub fn vehicle_motion(&self, chassis: Id) -> Option<&VehicleMotion> {
        self.vehicles.get(&chassis).map(|vehicle| &vehicle.motion)
    }

    /// Lets a vehicle go on from there. Together with the body and the input that is all of it.
    /// Without speeds for its wheels they turn as fast as the body moves now.
    pub fn set_vehicle_motion(&mut self, chassis: Id, motion: &VehicleMotion) -> Result<(), Error> {
        let body = self.dynamic(chassis).map(|(_, body)| body);
        let vehicle = self.vehicles.get(&chassis);
        let vehicle = vehicle.ok_or(Error::Unknown(chassis))?;
        let mut motion = motion.clone();
        if let Some(body) = body.ok().filter(|_| motion.wheels.is_empty()) {
            motion.wheels = rolling(body, &vehicle.spec);
        }
        let fits = motion.wheels.len() == vehicle.wheels.len()
            && motion.wheels.iter().all(|speed| speed.is_finite())
            && (0.0..=1.0).contains(&motion.shift)
            && motion.gear.unsigned_abs() <= vehicle.spec.gears;
        if !fits {
            return Err(Error::Invalid("vehicle motion"));
        }
        if let Some(vehicle) = self.vehicles.get_mut(&chassis) {
            vehicle.motion = motion;
        }
        Ok(())
    }

    pub fn vehicle(&self, chassis: Id) -> Option<VehicleState> {
        let vehicle = self.vehicles.get(&chassis)?;
        let (_, body) = self.dynamic(chassis).ok()?;
        let spec = &vehicle.spec;
        let forward = body.pose.way(Vec3::Z) * facing(spec);
        let wheels = vehicle.wheels.iter().zip(&spec.wheels);
        let state = |(wheel, spec): (&Wheel, &WheelSpec)| {
            let middle = spec.attach - Vec3::Y * wheel.length;
            let ground = wheel.ground.as_ref();
            WheelState {
                position: body.pose.point(middle),
                spin: wheel.angle,
                steer: -wheel.steer,
                on_ground: ground.is_some(),
                ground: ground
                    .map(|ground| ground.id)
                    .filter(|&id| self.contains(id)),
                contact: ground.map(|ground| (ground.at, ground.normal)),
                load: ground.map_or(0.0, |ground| ground.load),
                slides: ground.map_or([0.0; 2], |g| [g.slides.along, g.slides.across]),
            }
        };
        let gas = vehicle.input.throttle;
        Some(VehicleState {
            speed: body.velocity.dot(forward),
            wheels: wheels.map(state).collect(),
            gear: vehicle.motion.gear,
            turns: engine::turns(spec, &vehicle.motion, gas, vehicle.rims()),
        })
    }

    /// Wakes the vehicles whose wheels stand on what was just moved or changed. Only their wheels feel
    /// it, so the engine does not know.
    pub(crate) fn wake_vehicles_on(&mut self, ground: Id) {
        let stands = |wheel: &Wheel| wheel.ground.as_ref().is_some_and(|on| on.id == ground);
        let stand =
            |(id, vehicle): (&Id, &Vehicle)| vehicle.wheels.iter().any(stands).then_some(*id);
        let above: Vec<Id> = self.vehicles.iter().filter_map(stand).collect();
        for id in above {
            self.wake(id);
        }
    }

    pub(crate) fn step_vehicles(&mut self, dt: f32) {
        let mut vehicles = std::mem::take(&mut self.vehicles);
        for (id, vehicle) in &mut vehicles {
            self.step_vehicle(*id, vehicle, dt);
        }
        self.vehicles = vehicles;
    }

    fn step_vehicle(&mut self, id: Id, vehicle: &mut Vehicle, dt: f32) {
        vehicle.steer();
        // With the brake on it may come to rest, on a slope as well.
        if ground_moves(&vehicle.wheels, &self.engine)
            || vehicle.input.throttle != 0.0 && vehicle.input.brake == 0.0
        {
            self.wake(id);
        }
        let Ok((own, body)) = self.dynamic(id) else {
            return;
        };
        if !body.is_awake() {
            vehicle.motion.wheels.fill(0.0);
            return;
        }
        let pose = body.pose;
        let mass = 1.0 / body.inverse_mass;
        let mut chassis = Chassis {
            velocity: body.velocity,
            spin: body.spin,
            centre: body.centre,
            inv_mass: body.inverse_mass,
            inv_inertia: body.inverse_inertia,
        };
        let (velocity, spin) = (body.velocity, body.spin);
        let inertia = outside(pose.turn, &body.local_inertia);
        let gravity = self.config.gravity * body.gravity_scale;
        self.find_ground(id, own, vehicle, &pose);
        let pushes = vehicle.roll_on(&mut chassis, &pose, gravity, mass, dt);
        // The engine spreads it over its own small steps, and one that only stands there by this
        // can fall asleep.
        let force = (chassis.velocity - velocity) * (mass / dt);
        let torque = inertia.mul_vec3((chassis.spin - spin) * (1.0 / dt));
        let mut done = self.engine.press(own, force, torque);
        // What the wheels stand on feels the weight, and is thrown back by tyres that spin.
        for (wheel, push) in vehicle.wheels.iter().zip(pushes) {
            let Some(ground) = &wheel.ground else {
                continue;
            };
            let body = self.engine.body(ground.body);
            if body.is_some_and(|body| body.kind == Moves::Dynamic) {
                done = done.and(self.engine.push(ground.body, -push, Some(ground.at)));
            }
        }
        debug_assert!(done.is_ok(), "{done:?}");
    }

    /// Looks for what is under each wheel.
    fn find_ground(&self, id: Id, own: BodyId, vehicle: &mut Vehicle, pose: &Pose) {
        let first = self.engine.colliders_of(own).next();
        let Some(filter) = first.and_then(|one| Some(self.engine.collider(one)?.filter)) else {
            return;
        };
        let space = self.engine.space();
        let solid = |_, other: &bodies::collider::Collider| {
            !other.sensor && filter.lets(&other.filter) && self.owner(other) != id
        };
        let up = pose.way(Vec3::Y);
        for (wheel, spec) in vehicle.wheels.iter_mut().zip(&vehicle.spec.wheels) {
            let reach = spec.rest_length + spec.radius;
            let found = space.ray(pose.point(spec.attach), -up, reach, solid);
            wheel.length = found.map_or(spec.rest_length, |found| found.hit.part - spec.radius);
            wheel.ground = found.and_then(|found| {
                let collider = &space.colliders[found.collider as usize];
                let (at, id) = (found.hit.point, self.owner(collider));
                // Ground has two sides, and there is none for a ray that begins inside of it.
                let normal = found.hit.normal;
                let normal = normal * normal.dot(up).signum();
                let owner = self.engine.owner(self.engine.collider_id(found.collider))?;
                Some(Ground {
                    body: owner,
                    id,
                    at,
                    normal: normal.try_normalize(0.0).unwrap_or(up),
                    moves: velocity_at(&space.bodies[collider.body as usize], at),
                    load: 0.0,
                    slides: Ways::default(),
                    grip: match self.covers.get(&owner) {
                        Some(cover) => cover.at(at.x, at.z).grip,
                        None => (self.grips.get(&id).copied())
                            .unwrap_or_else(|| grip_on(collider.material.friction)),
                    },
                })
            });
        }
    }
}

impl Vehicle {
    /// How fast the rims of the driven wheels go.
    fn rims(&self) -> f32 {
        let wheels = self.spec.wheels.iter().zip(&self.motion.wheels);
        let driven = wheels.filter(|(wheel, _)| wheel.driven);
        let (sum, count) = driven.fold((0.0, 0.0), |(sum, count), (wheel, speed)| {
            (sum + speed * wheel.radius, count + 1.0_f32)
        });
        sum / count.max(1.0)
    }

    /// Turns the steered wheels. The one on the inside of the bend turns further, so that all of
    /// them go around the same point.
    fn steer(&mut self) {
        let specs = &self.spec.wheels;
        let mean = |steered: bool| {
            let along = specs.iter().filter(|wheel| wheel.steered == steered);
            let along: Vec<f32> = along.map(|wheel| wheel.attach.z).collect();
            (!along.is_empty()).then(|| along.iter().sum::<f32>() / along.len() as f32)
        };
        let (front, rear) = (mean(true), mean(false));
        // To the left.
        let wanted = -self.input.steer * self.spec.max_steer;
        let side = facing(&self.spec);
        for (wheel, spec) in self.wheels.iter_mut().zip(specs) {
            wheel.steer = match (spec.steered, front, rear) {
                (false, ..) => 0.0,
                (true, Some(front), Some(rear)) if wanted.abs() > 1e-4 => {
                    let base = (front - rear).abs();
                    // The left is +x of what faces +z.
                    let (sin, cos) = sin_cos(wanted);
                    let around = base * cos / sin - spec.attach.x * side;
                    let angle = atan2(base * around.signum(), around.abs());
                    // A point between the wheels is no bend but a turn on the spot.
                    if base > AXLE && angle * wanted > 0.0 {
                        angle
                    } else {
                        wanted
                    }
                }
                _ => wanted,
            };
        }
    }

    /// Springs, engine, brakes and tyres for a step, with what they did to the ground. The world
    /// adds gravity afterwards.
    fn roll_on(
        &mut self,
        chassis: &mut Chassis,
        pose: &Pose,
        gravity: Vec3,
        mass: f32,
        dt: f32,
    ) -> Vec<Vec3> {
        let part = dt / PARTS as f32;
        let up = pose.way(Vec3::Y);
        let ahead = pose.way(Vec3::Z) * facing(&self.spec);
        let count = self.wheels.len();
        let mut pushes = vec![Vec3::ZERO; count];

        let speed = chassis.velocity.length();
        chassis.velocity *= 1.0 / (1.0 + self.spec.drag * speed * chassis.inv_mass * dt);
        let along = chassis.velocity.dot(ahead);
        let down = self.spec.down_force * along * along * dt;
        chassis.velocity -= up * (down * chassis.inv_mass);
        let brake = engine::change(&self.spec, &self.input, &mut self.motion, along, dt);

        let weight = mass * gravity.length();
        let specs = &self.spec.wheels;
        let number = |filter: fn(&WheelSpec) -> bool| {
            let found = specs.iter().filter(|wheel| filter(wheel));
            found.count().max(1) as f32
        };
        let driven = number(|w| w.driven);
        let held = specs.iter().any(|wheel| !wheel.steered);
        let flywheel = engine::flywheel(&self.spec, &self.motion) / driven;
        let inertia: Vec<f32> = specs
            .iter()
            .map(|wheel| {
                let turned = if wheel.driven { flywheel } else { 0.0 };
                (0.5 * WHEEL_MASS + turned) * mass * wheel.radius * wheel.radius
            })
            .collect();
        let lock = self.spec.lock * self.spec.lock * self.spec.lock;
        let mut travelled = vec![0.0; count];

        for turn in 0..PARTS {
            chassis.velocity += gravity * part;
            self.spring(
                chassis,
                up,
                mass,
                (part, turn % 2 == 0),
                &mut travelled,
                &mut pushes,
            );

            let force = engine::force(
                &self.spec,
                &self.input,
                &self.motion,
                brake > 0.0,
                self.rims(),
            );
            for ((wheel, speed), inertia) in self
                .spec
                .wheels
                .iter()
                .zip(&mut self.motion.wheels)
                .zip(&inertia)
            {
                if wheel.driven {
                    *speed += force / driven * wheel.radius * part / inertia;
                }
            }
            for (a, b) in &self.axles {
                if self.spec.wheels[*a].driven && self.spec.wheels[*b].driven {
                    let speeds = &mut self.motion.wheels;
                    let apart = (speeds[*a] - speeds[*b]) * 0.5 * lock;
                    speeds[*a] -= apart;
                    speeds[*b] += apart;
                }
            }
            let brakes = self.brakes(brake, weight, held, part);
            for index in 0..count {
                // To and fro, or whoever is first would pull the vehicle to one side.
                let index = if turn % 2 == 0 {
                    index
                } else {
                    count - 1 - index
                };
                let push = self.grip(
                    chassis,
                    index,
                    (up, ahead),
                    inertia[index],
                    brakes[index],
                    part,
                );
                pushes[index] += push;
            }
        }
        chassis.velocity -= gravity * dt;
        for (wheel, speed) in self.wheels.iter_mut().zip(&self.motion.wheels) {
            wheel.angle += speed * dt;
        }
        pushes
    }

    /// The most that the brakes take from the turning of each wheel in a small step. Where more load
    /// is there is more of the brake, so that all wheels hold as long as they can.
    fn brakes(&self, brake: f32, weight: f32, held: bool, part: f32) -> Vec<f32> {
        let load = |wheel: &Wheel| wheel.ground.as_ref().map_or(0.0, |ground| ground.load);
        let wheels = self.wheels.iter().zip(&self.spec.wheels);
        let braked = wheels.clone().filter(|(_, spec)| spec.braked);
        let (sum, count) = braked.fold((0.0, 0.0_f32), |(sum, count), (wheel, _)| {
            (sum + load(wheel), count + 1.0)
        });
        let share = |(wheel, spec): (&Wheel, &WheelSpec)| {
            let foot = match spec.braked {
                true if sum > 0.0 => load(wheel) / sum,
                true => 1.0 / count,
                false => 0.0,
            };
            let hand = if held && spec.steered {
                0.0
            } else {
                self.input.hand_brake
            };
            let hand = hand * HAND_BRAKE * weight / self.wheels.len() as f32;
            (foot * brake * self.spec.brake_force + hand) * spec.radius * part
        };
        wheels.map(share).collect()
    }

    /// What the springs do in a small step, from the first wheel to the last or the other way.
    fn spring(
        &mut self,
        chassis: &mut Chassis,
        up: Vec3,
        mass: f32,
        (part, to): (f32, bool),
        travelled: &mut [f32],
        pushes: &mut [Vec3],
    ) {
        let count = self.wheels.len();
        for index in 0..count {
            let index = if to { index } else { count - 1 - index };
            let spec = &self.spec.wheels[index];
            let wheel = &mut self.wheels[index];
            let Some(ground) = &mut wheel.ground else {
                continue;
            };
            let steep = ground.normal.dot(up).max(0.3);
            let nears =
                |chassis: &Chassis| -(chassis.at(ground.at) - ground.moves).dot(ground.normal);
            let answers = chassis.answers(ground.normal, ground.at);
            let pressed = spec.rest_length - wheel.length + travelled[index];
            let (hard, damped) = (spec.stiffness * mass, spec.damping * mass);
            // As strong as it will be at the end of the small step, or stiff springs would swing.
            let gives = damped + hard * part;
            let push = part * (hard * pressed + gives * nears(chassis));
            let push = (push / (1.0 + part * gives * answers)).max(0.0);
            chassis.push(ground.normal * push, ground.at);
            let too_far = pressed - spec.travel;
            let stop = if too_far > 0.0 {
                let out = (too_far * STOP_SOFT / part).min(STOP_SPEED);
                let stop = ((nears(chassis) + out) / answers).max(0.0);
                chassis.push(ground.normal * stop, ground.at);
                stop
            } else {
                0.0
            };
            travelled[index] += nears(chassis) * part / steep;
            pushes[index] += ground.normal * (push + stop);
            ground.load = (push + stop) / part;
        }
        // A bar between the wheels of an axle keeps it level in bends.
        if self.spec.stabilizer == 0.0 {
            return;
        }
        for (a, b) in &self.axles {
            let pressed = |index: usize| {
                let spec = &self.spec.wheels[index];
                spec.rest_length - self.wheels[index].length + travelled[index]
            };
            let hard = 0.5 * (self.spec.wheels[*a].stiffness + self.spec.wheels[*b].stiffness);
            let push = self.spec.stabilizer * hard * mass * (pressed(*a) - pressed(*b)) * part;
            for (index, push) in [(*a, push), (*b, -push)] {
                if let Some(ground) = &mut self.wheels[index].ground {
                    let push = push.max(-ground.load * part);
                    chassis.push(ground.normal * push, ground.at);
                    pushes[index] += ground.normal * push;
                    ground.load += push / part;
                }
            }
        }
    }

    /// What brake and tyre of a wheel do in a small step.
    fn grip(
        &mut self,
        chassis: &mut Chassis,
        index: usize,
        (up, ahead): (Vec3, Vec3),
        inertia: f32,
        brake: f32,
        part: f32,
    ) -> Vec3 {
        let spec = &self.spec.wheels[index];
        let speed = &mut self.motion.wheels[index];
        let wheel = &mut self.wheels[index];
        let slows = |speed: f32, by: f32| speed - speed.clamp(-by / inertia, by / inertia);
        let Some(ground) = &mut wheel.ground else {
            *speed = slows(*speed, brake);
            return Vec3::ZERO;
        };
        let brake = brake + ROLLS * ground.load * spec.radius * part;
        let turned = quat_from_axis_angle(up, wheel.steer).rotate_vec(ahead);
        let along = turned - ground.normal * turned.dot(ground.normal);
        let Some(along) = along.try_normalize(0.0) else {
            return Vec3::ZERO;
        };
        let across = ground.normal.cross(along);
        // The chassis leans less than it would if the tyres pulled right at the ground.
        let low = (ground.at - chassis.centre).dot(up);
        let at = ground.at - up * (low * (1.0 - self.spec.roll));
        let runs = chassis.at(ground.at) - ground.moves;
        let runs = Ways {
            along: runs.dot(along),
            across: runs.dot(across),
        };
        let answers = [along, across].map(|way| chassis.answers(way, at));
        let most = self.spec.grip * ground.grip * ground.load * part;
        let across_stops = -runs.across / answers[1];

        // A wheel that the brake holds pulls with all that the brake can bear.
        let locked = Ways {
            along: -runs.along / answers[0],
            across: across_stops,
        };
        let slides = Ways {
            along: runs.along,
            across: runs.across,
        };
        let touch = Touch {
            slides,
            runs: runs.along,
            rolls: 0.0,
            stops: locked,
            most,
        };
        let pull = touch.holds();
        let bears = (inertia * *speed - pull.along * spec.radius).abs() <= brake;
        let pull = if bears {
            *speed = 0.0;
            ground.slides = slides;
            pull
        } else {
            *speed = slows(*speed, brake);
            let rolls = *speed * spec.radius;
            let slides = Ways {
                along: runs.along - rolls,
                across: runs.across,
            };
            let light = spec.radius * spec.radius / inertia;
            let stops = Ways {
                along: -slides.along / (answers[0] + light),
                across: across_stops,
            };
            let touch = Touch {
                slides,
                runs: runs.along,
                rolls,
                stops,
                most,
            };
            let pull = touch.holds();
            *speed -= pull.along * spec.radius / inertia;
            ground.slides = Ways {
                along: slides.along + pull.along * (answers[0] + light),
                ..slides
            };
            pull
        };
        let push = along * pull.along + across * pull.across;
        chassis.push(push, at);
        push
    }
}
