//! What Jolt does not do yet.

use super::Jolt;
use crate::types::*;

const MISSING: Error = Error::Invalid("not on Jolt yet");

impl Jolt {
    pub(crate) fn add_vehicle(&mut self, _chassis: Id, _spec: &VehicleSpec) -> Result<(), Error> {
        Err(MISSING)
    }

    pub(crate) fn remove_vehicle(&mut self, _chassis: Id) -> Result<(), Error> {
        Err(MISSING)
    }

    pub(crate) fn drive(&mut self, _chassis: Id, _input: VehicleInput) -> Result<(), Error> {
        Err(MISSING)
    }

    pub(crate) fn vehicle_motion(&self, _chassis: Id) -> Option<&VehicleMotion> {
        None
    }

    pub(crate) fn set_vehicle_motion(
        &mut self,
        _chassis: Id,
        _motion: &VehicleMotion,
    ) -> Result<(), Error> {
        Err(MISSING)
    }

    pub(crate) fn vehicle(&self, _chassis: Id) -> Option<VehicleState> {
        None
    }
}
