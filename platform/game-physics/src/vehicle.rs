//! A wheeled vehicle: a dynamic chassis on ray-cast wheels.

use crate::shape::{finite, vec3, vector};
use crate::types::{Error, Id, VehicleInput, VehicleSpec, VehicleState, WheelSpec, WheelState};
use crate::world::{Kind, World};
use rapier3d::control::{DynamicRayCastVehicleController, WheelTuning};
use rapier3d::prelude::*;

pub(crate) struct Vehicle {
    spec: VehicleSpec,
    input: VehicleInput,
    controller: DynamicRayCastVehicleController,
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

/// Whether something under the wheels went away or moves. Nothing else touches it there, so nothing
/// else would wake it.
fn ground_moves(controller: &DynamicRayCastVehicleController, rapier: &PhysicsWorld) -> bool {
    let wheels = controller.wheels().iter();
    let mut below = wheels.filter_map(|wheel| wheel.raycast_info().ground_object);
    below.any(|ground| {
        let Some(ground) = rapier.colliders.get(ground) else {
            return true;
        };
        let body = ground.parent().and_then(|body| rapier.bodies.get(body));
        body.is_some_and(|body| !body.is_fixed() && !body.is_sleeping() && body.is_moving())
    })
}

impl World {
    /// Puts wheels on the dynamic body `chassis`. It faces its +z, with its
    /// right hand side at -x, unless `backwards` turns that around.
    pub fn add_vehicle(&mut self, chassis: Id, spec: &VehicleSpec) -> Result<(), Error> {
        let entity = self
            .entities
            .get(&chassis)
            .filter(|e| e.kind == Kind::Dynamic)
            .ok_or(Error::Unknown(chassis))?;
        if self.vehicles.contains_key(&chassis) {
            return Err(Error::Exists(chassis));
        }
        let ok = !spec.wheels.is_empty()
            && spec.wheels.iter().all(wheel_ok)
            && spec.drive_force >= 0.0
            && spec.top_speed > 0.0
            && spec.brake_force >= 0.0
            && spec.max_steer >= 0.0
            && spec.grip >= 0.0
            && spec.drag >= 0.0;
        if !ok {
            return Err(Error::Invalid("vehicle"));
        }
        let mass = self
            .rapier
            .bodies
            .get(entity.body)
            .map_or(0.0, RigidBody::mass);
        let mut controller = DynamicRayCastVehicleController::new(entity.body);
        controller.index_up_axis = 1;
        controller.index_forward_axis = 2;
        // It drives the way that is up x axle.
        let axle = -Vector::X * facing(spec);
        for wheel in &spec.wheels {
            let tuning = WheelTuning {
                suspension_stiffness: wheel.stiffness,
                suspension_compression: wheel.damping,
                suspension_damping: wheel.damping,
                max_suspension_travel: wheel.travel,
                side_friction_stiffness: 1.0,
                friction_slip: spec.grip,
                // Enough for the chassis to land on one wheel without bottoming.
                max_suspension_force: mass * 100.0,
            };
            controller.add_wheel(
                vector(wheel.attach),
                -Vector::Y,
                axle,
                wheel.rest_length,
                wheel.radius,
                &tuning,
            );
        }
        self.vehicles.insert(
            chassis,
            Vehicle {
                spec: spec.clone(),
                input: VehicleInput::default(),
                controller,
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
        let VehicleInput {
            throttle,
            steer,
            brake,
        } = input;
        if !(throttle.is_finite() && steer.is_finite() && brake.is_finite()) {
            return Err(Error::Invalid("vehicle input"));
        }
        let vehicle = self
            .vehicles
            .get_mut(&chassis)
            .ok_or(Error::Unknown(chassis))?;
        let input = VehicleInput {
            throttle: throttle.clamp(-1.0, 1.0),
            steer: steer.clamp(-1.0, 1.0),
            brake: brake.clamp(0.0, 1.0),
        };
        if vehicle.input != input {
            vehicle.input = input;
            let body = self.entities.get(&chassis).map(|entity| entity.body);
            if let Some(body) = body.and_then(|body| self.rapier.bodies.get_mut(body)) {
                body.wake_up(true);
            }
        }
        Ok(())
    }

    pub fn vehicle(&self, chassis: Id) -> Option<VehicleState> {
        let vehicle = self.vehicles.get(&chassis)?;
        let body = self.rapier.bodies.get(self.entities.get(&chassis)?.body)?;
        let forward = body.position().rotation * Vector::Z * facing(&vehicle.spec);
        Some(VehicleState {
            speed: body.linvel().dot(forward),
            wheels: vehicle
                .controller
                .wheels()
                .iter()
                .map(|w| WheelState {
                    // The controller has it for the place before the last step.
                    position: vec3(
                        body.position()
                            * (w.chassis_connection_point_cs
                                + w.direction_cs * w.raycast_info().suspension_length),
                    ),
                    spin: w.rotation,
                    steer: -w.steering,
                    on_ground: w.raycast_info().is_in_contact,
                })
                .collect(),
        })
    }

    pub(crate) fn step_vehicles(&mut self, dt: f32) {
        for (id, vehicle) in &mut self.vehicles {
            let Some(entity) = self.entities.get(id) else {
                continue;
            };
            let Some(layer) = self
                .rapier
                .colliders
                .get(entity.collider)
                .map(Collider::collision_groups)
            else {
                continue;
            };
            let carried_off = ground_moves(&vehicle.controller, &self.rapier);
            let Some(body) = self.rapier.bodies.get_mut(entity.body) else {
                continue;
            };
            let spec = &vehicle.spec;
            let input = vehicle.input;
            let velocity = body.linvel();
            let speed = velocity.dot(body.position().rotation * Vector::Z) * facing(spec);

            // Drive falls to nothing at top speed, in either direction.
            let towards = (speed * input.throttle.signum()).max(0.0);
            let engine = if input.brake > 0.0 {
                0.0
            } else {
                input.throttle * spec.drive_force * (1.0 - towards / spec.top_speed).max(0.0)
            };
            let driven = spec.wheels.iter().filter(|w| w.driven).count().max(1) as f32;
            let braked = spec.wheels.iter().filter(|w| w.braked).count().max(1) as f32;
            for (wheel, place) in vehicle.controller.wheels_mut().iter_mut().zip(&spec.wheels) {
                wheel.engine_force = if place.driven { engine / driven } else { 0.0 };
                wheel.brake = if place.braked {
                    input.brake * spec.brake_force / braked * dt
                } else {
                    0.0
                };
                // Rapier steers to the left for positive angles.
                wheel.steering = if place.steered {
                    -input.steer * spec.max_steer
                } else {
                    0.0
                };
            }
            // With the brake on it may come to rest, on a slope as well.
            if engine != 0.0 || carried_off {
                body.wake_up(true);
            }
            if body.is_sleeping() {
                continue;
            }
            let drag = velocity * (-spec.drag * velocity.length() * dt);
            body.apply_impulse(drag, false);

            let own = entity.body;
            let filter = QueryFilter::default()
                .exclude_rigid_body(own)
                .exclude_sensors()
                .groups(layer);
            let queries = self.rapier.broad_phase.as_query_pipeline_mut(
                self.rapier.narrow_phase.query_dispatcher(),
                &mut self.rapier.bodies,
                &mut self.rapier.colliders,
                filter,
            );
            vehicle.controller.update_vehicle(dt, queries);
        }
    }
}
