//! Vehicles: the springs and tyres of [`crate::vehicle`], on rays and impulses of Jolt.

use super::{Jolt, Kind, vec3};
use crate::cover::grip_on;
use crate::shape::{pose, vector};
use crate::types::*;
use crate::vehicle::{Chassis, Riding, Roads, Under, Vehicle};
use foundation::quat::Quat;
use foundation::vec::Vec3;
use jolt_bridge::{BodyId, Filter, State};
use rapier3d::prelude::{AngularInertia, Ray, Vector};
use std::collections::BTreeMap;

/// What a wheel stands on: one body of an entity.
pub(super) type Road = (Id, BodyId);

fn turn_of(state: &State) -> Quat {
    Quat::from_xyzw(state.rotation)
}

impl Jolt {
    /// The chassis of a dynamic body, and how it is.
    fn chassis(&self, id: Id) -> Option<(BodyId, State)> {
        let body = self.dynamic(id).ok()?;
        Some((body, self.jolt.state(body)))
    }

    pub(crate) fn add_vehicle(&mut self, chassis: Id, spec: &VehicleSpec) -> Result<(), Error> {
        let (_, state) = self.chassis(chassis).ok_or(Error::Unknown(chassis))?;
        if self.vehicles.contains_key(&chassis) {
            return Err(Error::Exists(chassis));
        }
        let pose = pose(vec3(state.position), turn_of(&state));
        let vehicle = Vehicle::new(spec, &pose, vector(vec3(state.velocity)))?;
        self.vehicles.insert(chassis, vehicle);
        Ok(())
    }

    pub(crate) fn remove_vehicle(&mut self, chassis: Id) -> Result<(), Error> {
        let gone = self.vehicles.remove(&chassis);
        gone.map(|_| ()).ok_or(Error::Unknown(chassis))
    }

    pub(crate) fn drive(&mut self, chassis: Id, input: VehicleInput) -> Result<(), Error> {
        let vehicle = self
            .vehicles
            .get_mut(&chassis)
            .ok_or(Error::Unknown(chassis))?;
        if vehicle.drive(input)? {
            self.stir(&[chassis]);
        }
        Ok(())
    }

    pub(crate) fn vehicle_motion(&self, chassis: Id) -> Option<&VehicleMotion> {
        self.vehicles.get(&chassis).map(Vehicle::motion)
    }

    pub(crate) fn set_vehicle_motion(
        &mut self,
        chassis: Id,
        motion: &VehicleMotion,
    ) -> Result<(), Error> {
        let (_, state) = self.chassis(chassis).ok_or(Error::Unknown(chassis))?;
        let vehicle = self
            .vehicles
            .get_mut(&chassis)
            .ok_or(Error::Unknown(chassis))?;
        let pose = pose(vec3(state.position), turn_of(&state));
        vehicle.set_motion(motion, &pose, vector(vec3(state.velocity)))
    }

    pub(crate) fn vehicle(&self, chassis: Id) -> Option<VehicleState> {
        let vehicle = self.vehicles.get(&chassis)?;
        let (_, state) = self.chassis(chassis)?;
        let pose = pose(vec3(state.position), turn_of(&state));
        let owner = |(id, _): Road| Some(id);
        Some(vehicle.state(&pose, vector(vec3(state.velocity)), owner))
    }

    /// Whether that body is still in the world.
    fn there(&self, (id, body): Road) -> bool {
        let of_entity = self
            .entities
            .get(&id)
            .is_some_and(|e| e.bodies.contains(&Some(body)));
        of_entity
            || self
                .grounds
                .get(&id)
                .is_some_and(|tiles| tiles.values().any(|t| t.bodies.contains(&Some(body))))
    }
}

impl Roads for Jolt {
    type On = Road;

    fn vehicles_mut(&mut self) -> &mut BTreeMap<Id, Vehicle<Road>> {
        &mut self.vehicles
    }

    fn asleep(&self, chassis: Id) -> Option<bool> {
        self.chassis(chassis).map(|(_, state)| state.active == 0)
    }

    fn rouse(&mut self, chassis: Id) {
        self.stir(&[chassis]);
    }

    fn riding(&self, chassis: Id) -> Option<Riding> {
        let (body, state) = self.chassis(chassis)?;
        let answers = self.jolt.answers(body);
        let [m11, m12, m13, m22, m23, m33] = answers.inverse_inertia;
        Some(Riding {
            pose: pose(vec3(state.position), turn_of(&state)),
            mass: self.jolt.mass(body),
            gravity: vector(self.config.gravity) * answers.gravity,
            chassis: Chassis {
                velocity: vector(vec3(state.velocity)),
                spin: vector(vec3(state.spin)),
                centre: vector(vec3(state.centre)),
                inv_mass: answers.inverse_mass,
                inv_inertia: AngularInertia {
                    m11,
                    m12,
                    m13,
                    m22,
                    m23,
                    m33,
                },
            },
        })
    }

    fn under(&self, chassis: Id, ray: &Ray, reach: f32) -> Option<Under<Road>> {
        let layer = self.entities.get(&chassis)?.layer;
        let filter = Filter {
            ignore: &[chassis],
            // The matrix is the same both ways round.
            layers: self.config.layers.row(layer),
            sensors: false,
            fixed_only: false,
        };
        let travel = ray.dir * reach;
        let hit = self.jolt.cast_ray(
            [ray.origin.x, ray.origin.y, ray.origin.z],
            [travel.x, travel.y, travel.z],
            &filter,
        )?;
        let on = (hit.user, hit.body);
        let at = ray.point_at(hit.distance);
        let entity = self.entities.get(&hit.user)?;
        let moves = if matches!(entity.kind, Kind::Static) {
            Vector::ZERO
        } else {
            let state = self.jolt.state(hit.body);
            let arm = at - vector(vec3(state.centre));
            vector(vec3(state.velocity)) + vector(vec3(state.spin)).cross(arm)
        };
        Some(Under {
            on,
            distance: hit.distance,
            normal: vector(vec3(hit.normal)),
            moves,
            grip: match self.covers.get(&hit.body) {
                Some(cover) => cover.at(at.x, at.z).grip,
                None => grip_on(self.jolt.friction(hit.body)),
            },
        })
    }

    fn shifts(&self, on: Road) -> bool {
        if !self.there(on) {
            return true;
        }
        let Some(entity) = self.entities.get(&on.0) else {
            return true;
        };
        if entity.kind == Kind::Static {
            return false;
        }
        let state = self.jolt.state(on.1);
        let moving = vec3(state.velocity) != Vec3::ZERO || vec3(state.spin) != Vec3::ZERO;
        state.active != 0 && moving
    }

    fn send(&mut self, chassis: Id, velocity: Vector, spin: Vector) {
        if let Ok(body) = self.dynamic(chassis) {
            self.jolt.set_velocity(
                body,
                [velocity.x, velocity.y, velocity.z],
                [spin.x, spin.y, spin.z],
            );
        }
    }

    fn throw(&mut self, (id, body): Road, impulse: Vector, at: Vector) {
        let dynamic = self
            .entities
            .get(&id)
            .is_some_and(|e| e.kind == Kind::Dynamic);
        if dynamic {
            self.jolt.impulse(
                body,
                [impulse.x, impulse.y, impulse.z],
                Some([at.x, at.y, at.z]),
            );
            self.stir(&[id]);
        }
    }
}
