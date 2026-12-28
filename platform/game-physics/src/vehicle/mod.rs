//! A wheeled vehicle: a dynamic chassis on springs, with tyres that hold as well as their load and
//! slip allow.
//!
//! Wheels are no bodies. A ray finds the ground under each, and what spring and tyre do there acts
//! on the chassis. One step of the world is some smaller ones for them, because a wheel is light
//! and answers fast.

mod engine;
mod tyre;

use crate::cover::grip_on;
use crate::rapier::Rapier;
use crate::shape::{finite, vec3, vector};
use crate::types::{
    Error, Id, VehicleInput, VehicleMotion, VehicleSpec, VehicleState, WheelSpec, WheelState,
};
use crate::world::Kind;
use rapier3d::prelude::*;
use std::collections::BTreeMap;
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

/// `On` is what the engine calls what a wheel stands on.
pub(crate) struct Vehicle<On> {
    spec: VehicleSpec,
    input: VehicleInput,
    motion: VehicleMotion,
    wheels: Vec<Wheel<On>>,
    /// Pairs of wheels that share an axle.
    axles: Vec<(usize, usize)>,
}

/// How a wheel is after the last step.
#[derive(Clone, Debug)]
struct Wheel<On> {
    /// From where the spring is fixed to the middle of the wheel.
    length: f32,
    angle: f32,
    /// In radians, to the left.
    steer: f32,
    ground: Option<Ground<On>>,
}

#[derive(Clone, Debug)]
struct Ground<On> {
    on: On,
    at: Vector,
    normal: Vector,
    /// How the ground moves there.
    moves: Vector,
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
pub(crate) struct Chassis {
    pub(crate) velocity: Vector,
    pub(crate) spin: Vector,
    pub(crate) centre: Vector,
    pub(crate) inv_mass: f32,
    pub(crate) inv_inertia: AngularInertia,
}

/// The chassis of an awake vehicle before its wheels have acted on it.
pub(crate) struct Riding {
    /// Of the origin of the body.
    pub(crate) pose: Pose,
    pub(crate) mass: f32,
    pub(crate) gravity: Vector,
    pub(crate) chassis: Chassis,
}

/// What a ray found under a wheel.
pub(crate) struct Under<On> {
    pub(crate) on: On,
    pub(crate) distance: f32,
    /// As the ray met it: of either side, and zero from inside.
    pub(crate) normal: Vector,
    /// How what is there moves.
    pub(crate) moves: Vector,
    /// What the tyres hold here in parts of what they usually do.
    pub(crate) grip: f32,
}

/// What the wheels need of the engine whose world they stand in.
pub(crate) trait Roads {
    type On: Copy;

    fn vehicles_mut(&mut self) -> &mut BTreeMap<Id, Vehicle<Self::On>>;
    /// Whether the chassis sleeps; `None` without one.
    fn asleep(&self, chassis: Id) -> Option<bool>;
    fn rouse(&mut self, chassis: Id);
    fn riding(&self, chassis: Id) -> Option<Riding>;
    /// The first thing that the wheels of this chassis can stand on along a ray.
    fn under(&self, chassis: Id, ray: &Ray, reach: f32) -> Option<Under<Self::On>>;
    /// Whether something went away or moves.
    fn shifts(&self, on: Self::On) -> bool;
    /// Gives the chassis its speed after the wheels, without waking it.
    fn send(&mut self, chassis: Id, velocity: Vector, spin: Vector);
    /// An impulse on what a wheel stands on, if that can move.
    fn throw(&mut self, on: Self::On, impulse: Vector, at: Vector);
}

impl Chassis {
    fn at(&self, point: Vector) -> Vector {
        self.velocity + self.spin.cross(point - self.centre)
    }

    fn push(&mut self, impulse: Vector, point: Vector) {
        self.velocity += impulse * self.inv_mass;
        self.spin += self.inv_inertia * (point - self.centre).cross(impulse);
    }

    /// How much faster it gets there for one newton second in some direction.
    fn answers(&self, way: Vector, point: Vector) -> f32 {
        let arm = (point - self.centre).cross(way);
        self.inv_mass + arm.dot(self.inv_inertia * arm)
    }
}

/// How fast the wheels turn that roll along with a body.
fn rolling(pose: &Pose, velocity: Vector, spec: &VehicleSpec) -> Vec<f32> {
    let ahead = pose.rotation * Vector::Z * facing(spec);
    let speed = velocity.dot(ahead);
    spec.wheels
        .iter()
        .map(|wheel| speed / wheel.radius)
        .collect()
}

/// Whether something under the wheels went away or moves. Nothing else touches it there, so nothing
/// else would wake it.
fn ground_moves<W: Roads>(wheels: &[Wheel<W::On>], world: &W) -> bool {
    let mut below = wheels.iter().filter_map(|wheel| wheel.ground.as_ref());
    below.any(|ground| world.shifts(ground.on))
}

pub(crate) fn step_vehicles<W: Roads>(world: &mut W, dt: f32) {
    let mut vehicles = std::mem::take(world.vehicles_mut());
    for (id, vehicle) in &mut vehicles {
        step_vehicle(world, *id, vehicle, dt);
    }
    *world.vehicles_mut() = vehicles;
}

fn step_vehicle<W: Roads>(world: &mut W, id: Id, vehicle: &mut Vehicle<W::On>, dt: f32) {
    if world.asleep(id).is_none() {
        return;
    }
    vehicle.steer();
    // With the brake on it may come to rest, on a slope as well.
    let driven = vehicle.input.throttle != 0.0 && vehicle.input.brake == 0.0;
    if ground_moves(&vehicle.wheels, world) || driven {
        world.rouse(id);
    }
    if world.asleep(id) == Some(true) {
        vehicle.motion.wheels.fill(0.0);
        return;
    }
    let Some(mut riding) = world.riding(id) else {
        return;
    };
    vehicle.find_ground(world, id, &riding.pose);
    let pushes = vehicle.roll_on(
        &mut riding.chassis,
        &riding.pose,
        riding.gravity,
        riding.mass,
        dt,
    );
    world.send(id, riding.chassis.velocity, riding.chassis.spin);
    // What the wheels stand on feels the weight, and is thrown back by tyres that spin.
    for (wheel, push) in vehicle.wheels.iter().zip(pushes) {
        if let Some(ground) = &wheel.ground {
            world.throw(ground.on, -push, ground.at);
        }
    }
}

/// The gear of a vehicle that somebody else drives at some speed, and how fast its engine turns in
/// parts of the most.
pub fn guess_engine(spec: &VehicleSpec, input: &VehicleInput, speed: f32) -> (i8, f32) {
    engine::guess(spec, input, speed)
}

impl<On: Copy> Vehicle<On> {
    /// The wheels of a chassis that may be on its way already: they roll along with it.
    pub(crate) fn new(spec: &VehicleSpec, pose: &Pose, velocity: Vector) -> Result<Self, Error> {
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
            angle: 0.0,
            steer: 0.0,
            ground: None,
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
        Ok(Self {
            spec: spec.clone(),
            input: VehicleInput::default(),
            motion: VehicleMotion {
                wheels: rolling(pose, velocity, spec),
                ..VehicleMotion::default()
            },
            wheels: spec.wheels.iter().map(wheel).collect(),
            axles,
        })
    }

    /// Takes in what the driver does, and says whether that changed.
    pub(crate) fn drive(&mut self, input: VehicleInput) -> Result<bool, Error> {
        let parts = [input.throttle, input.steer, input.brake, input.hand_brake];
        if !parts.into_iter().all(f32::is_finite) {
            return Err(Error::Invalid("vehicle input"));
        }
        let input = VehicleInput {
            throttle: input.throttle.clamp(-1.0, 1.0),
            steer: input.steer.clamp(-1.0, 1.0),
            brake: input.brake.clamp(0.0, 1.0),
            hand_brake: input.hand_brake.clamp(0.0, 1.0),
            gear: input.gear,
        };
        let changed = self.input != input;
        self.input = input;
        Ok(changed)
    }

    pub(crate) fn motion(&self) -> &VehicleMotion {
        &self.motion
    }

    pub(crate) fn set_motion(
        &mut self,
        motion: &VehicleMotion,
        pose: &Pose,
        velocity: Vector,
    ) -> Result<(), Error> {
        let mut motion = motion.clone();
        if motion.wheels.is_empty() {
            motion.wheels = rolling(pose, velocity, &self.spec);
        }
        let fits = motion.wheels.len() == self.wheels.len()
            && motion.wheels.iter().all(|speed| speed.is_finite())
            && (0.0..=1.0).contains(&motion.shift)
            && motion.gear.unsigned_abs() <= self.spec.gears;
        if !fits {
            return Err(Error::Invalid("vehicle motion"));
        }
        self.motion = motion;
        Ok(())
    }

    /// `owner` says whose what a wheel stands on is.
    pub(crate) fn state(
        &self,
        pose: &Pose,
        velocity: Vector,
        owner: impl Fn(On) -> Option<Id>,
    ) -> VehicleState {
        let spec = &self.spec;
        let forward = pose.rotation * Vector::Z * facing(spec);
        let wheels = self.wheels.iter().zip(&spec.wheels);
        let state = |(wheel, spec): (&Wheel<On>, &WheelSpec)| {
            let middle = vector(spec.attach) - Vector::Y * wheel.length;
            let ground = wheel.ground.as_ref();
            WheelState {
                position: vec3(pose * middle),
                spin: wheel.angle,
                steer: -wheel.steer,
                on_ground: ground.is_some(),
                ground: ground.and_then(|ground| owner(ground.on)),
                contact: ground.map(|ground| (vec3(ground.at), vec3(ground.normal))),
                load: ground.map_or(0.0, |ground| ground.load),
                slides: ground.map_or([0.0; 2], |g| [g.slides.along, g.slides.across]),
            }
        };
        let gas = self.input.throttle;
        VehicleState {
            speed: velocity.dot(forward),
            wheels: wheels.map(state).collect(),
            gear: self.motion.gear,
            turns: engine::turns(spec, &self.motion, gas, self.rims()),
        }
    }

    /// Looks for what is under each wheel.
    fn find_ground<W: Roads<On = On>>(&mut self, world: &W, chassis: Id, pose: &Pose) {
        let up = pose.rotation * Vector::Y;
        for (wheel, spec) in self.wheels.iter_mut().zip(&self.spec.wheels) {
            let ray = Ray::new(pose * vector(spec.attach), -up);
            let reach = spec.rest_length + spec.radius;
            wheel.ground = world.under(chassis, &ray, reach).map(|under| {
                wheel.length = under.distance - spec.radius;
                // Ground has two sides, and there is none for a ray that begins inside of it.
                let normal = under.normal * under.normal.dot(up).signum();
                Ground {
                    on: under.on,
                    at: ray.point_at(under.distance),
                    normal: normal.try_normalize().unwrap_or(up),
                    moves: under.moves,
                    load: 0.0,
                    slides: Ways::default(),
                    grip: under.grip,
                }
            });
            if wheel.ground.is_none() {
                wheel.length = spec.rest_length;
            }
        }
    }
}

impl Rapier {
    pub fn add_vehicle(&mut self, chassis: Id, spec: &VehicleSpec) -> Result<(), Error> {
        let body = self
            .entities
            .get(&chassis)
            .filter(|e| e.kind == Kind::Dynamic)
            .and_then(|e| self.rapier.bodies.get(e.body))
            .ok_or(Error::Unknown(chassis))?;
        if self.vehicles.contains_key(&chassis) {
            return Err(Error::Exists(chassis));
        }
        let vehicle = Vehicle::new(spec, body.position(), body.linvel())?;
        self.vehicles.insert(chassis, vehicle);
        Ok(())
    }

    pub fn remove_vehicle(&mut self, chassis: Id) -> Result<(), Error> {
        let gone = self.vehicles.remove(&chassis);
        gone.map(|_| ()).ok_or(Error::Unknown(chassis))
    }

    pub fn drive(&mut self, chassis: Id, input: VehicleInput) -> Result<(), Error> {
        let vehicle = self
            .vehicles
            .get_mut(&chassis)
            .ok_or(Error::Unknown(chassis))?;
        if vehicle.drive(input)? {
            self.rouse(chassis);
        }
        Ok(())
    }

    pub fn vehicle_motion(&self, chassis: Id) -> Option<&VehicleMotion> {
        self.vehicles.get(&chassis).map(Vehicle::motion)
    }

    pub fn set_vehicle_motion(&mut self, chassis: Id, motion: &VehicleMotion) -> Result<(), Error> {
        let vehicle = self
            .vehicles
            .get_mut(&chassis)
            .ok_or(Error::Unknown(chassis))?;
        let body = self.entities.get(&chassis).map(|entity| entity.body);
        let body = body.and_then(|body| self.rapier.bodies.get(body));
        let body = body.ok_or(Error::Unknown(chassis))?;
        vehicle.set_motion(motion, body.position(), body.linvel())
    }

    pub fn vehicle(&self, chassis: Id) -> Option<VehicleState> {
        let vehicle = self.vehicles.get(&chassis)?;
        let body = self.rapier.bodies.get(self.entities.get(&chassis)?.body)?;
        let owner = |on| self.owners.get(&on).copied();
        Some(vehicle.state(body.position(), body.linvel(), owner))
    }

    fn body_of(&self, chassis: Id) -> Option<&RigidBody> {
        self.rapier.bodies.get(self.entities.get(&chassis)?.body)
    }
}

impl Roads for Rapier {
    type On = ColliderHandle;

    fn vehicles_mut(&mut self) -> &mut BTreeMap<Id, Vehicle<ColliderHandle>> {
        &mut self.vehicles
    }

    fn asleep(&self, chassis: Id) -> Option<bool> {
        let entity = self.entities.get(&chassis)?;
        self.rapier.colliders.get(entity.collider)?;
        Some(self.rapier.bodies.get(entity.body)?.is_sleeping())
    }

    fn rouse(&mut self, chassis: Id) {
        let body = self.entities.get(&chassis).map(|entity| entity.body);
        if let Some(body) = body.and_then(|body| self.rapier.bodies.get_mut(body)) {
            body.wake_up(true);
        }
    }

    fn riding(&self, chassis: Id) -> Option<Riding> {
        let body = self.body_of(chassis)?;
        let pose = *body.position();
        let properties = &body.mass_properties().local_mprops;
        Some(Riding {
            pose,
            mass: body.mass(),
            gravity: self.rapier.gravity * body.gravity_scale(),
            chassis: Chassis {
                velocity: body.linvel(),
                spin: body.angvel(),
                centre: properties.world_com(&pose),
                inv_mass: properties.inv_mass,
                inv_inertia: properties.world_inv_inertia(&pose.rotation),
            },
        })
    }

    fn under(&self, chassis: Id, ray: &Ray, reach: f32) -> Option<Under<ColliderHandle>> {
        let entity = self.entities.get(&chassis)?;
        let layer = self
            .rapier
            .colliders
            .get(entity.collider)?
            .collision_groups();
        let filter = QueryFilter::default()
            .exclude_rigid_body(entity.body)
            .exclude_sensors()
            .groups(layer);
        let queries = self.rapier.broad_phase.as_query_pipeline(
            self.rapier.narrow_phase.query_dispatcher(),
            &self.rapier.bodies,
            &self.rapier.colliders,
            filter,
        );
        let (collider, hit) = queries.cast_ray_and_get_normal(ray, reach, true)?;
        let known = self.rapier.colliders.get(collider)?;
        let body = known.parent().and_then(|body| self.rapier.bodies.get(body));
        let at = ray.point_at(hit.time_of_impact);
        let grip = match self.covers.get(&collider) {
            Some(cover) => cover.at(at.x, at.z).grip,
            None => grip_on(known.friction()),
        };
        Some(Under {
            on: collider,
            distance: hit.time_of_impact,
            normal: hit.normal,
            moves: body.map_or(Vector::ZERO, |body| body.velocity_at_point(at)),
            grip,
        })
    }

    fn shifts(&self, on: ColliderHandle) -> bool {
        let Some(ground) = self.rapier.colliders.get(on) else {
            return true;
        };
        let body = ground
            .parent()
            .and_then(|body| self.rapier.bodies.get(body));
        body.is_some_and(|body| !body.is_fixed() && !body.is_sleeping() && body.is_moving())
    }

    fn send(&mut self, chassis: Id, velocity: Vector, spin: Vector) {
        let body = self.entities.get(&chassis).map(|entity| entity.body);
        if let Some(body) = body.and_then(|body| self.rapier.bodies.get_mut(body)) {
            body.set_linvel(velocity, false);
            body.set_angvel(spin, false);
        }
    }

    fn throw(&mut self, on: ColliderHandle, impulse: Vector, at: Vector) {
        let body = self.rapier.colliders.get(on);
        let body = body.and_then(Collider::parent);
        let body = body.and_then(|body| self.rapier.bodies.get_mut(body));
        if let Some(body) = body.filter(|body| body.is_dynamic()) {
            body.apply_impulse_at_point(impulse, at, true);
        }
    }
}

impl<On: Copy> Vehicle<On> {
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
                    let around = base / wanted.tan() - spec.attach.x * side;
                    let angle = (base / around).atan();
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
        gravity: Vector,
        mass: f32,
        dt: f32,
    ) -> Vec<Vector> {
        let part = dt / PARTS as f32;
        let up = pose.rotation * Vector::Y;
        let ahead = pose.rotation * Vector::Z * facing(&self.spec);
        let count = self.wheels.len();
        let mut pushes = vec![Vector::ZERO; count];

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
        let lock = self.spec.lock.powi(3);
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
        let load = |wheel: &Wheel<On>| wheel.ground.as_ref().map_or(0.0, |ground| ground.load);
        let wheels = self.wheels.iter().zip(&self.spec.wheels);
        let braked = wheels.clone().filter(|(_, spec)| spec.braked);
        let (sum, count) = braked.fold((0.0, 0.0_f32), |(sum, count), (wheel, _)| {
            (sum + load(wheel), count + 1.0)
        });
        let share = |(wheel, spec): (&Wheel<On>, &WheelSpec)| {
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
        up: Vector,
        mass: f32,
        (part, to): (f32, bool),
        travelled: &mut [f32],
        pushes: &mut [Vector],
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
        (up, ahead): (Vector, Vector),
        inertia: f32,
        brake: f32,
        part: f32,
    ) -> Vector {
        let spec = &self.spec.wheels[index];
        let speed = &mut self.motion.wheels[index];
        let wheel = &mut self.wheels[index];
        let slows = |speed: f32, by: f32| speed - speed.clamp(-by / inertia, by / inertia);
        let Some(ground) = &mut wheel.ground else {
            *speed = slows(*speed, brake);
            return Vector::ZERO;
        };
        let brake = brake + ROLLS * ground.load * spec.radius * part;
        let turned = Rotation::from_axis_angle(up, wheel.steer) * ahead;
        let along = turned - ground.normal * turned.dot(ground.normal);
        let Some(along) = along.try_normalize() else {
            return Vector::ZERO;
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
