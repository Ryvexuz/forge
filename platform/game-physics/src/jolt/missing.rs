//! What Jolt does not do yet.

use super::Jolt;
use crate::types::*;
use foundation::vec::Vec3;

const MISSING: Error = Error::Invalid("not on Jolt yet");

impl Jolt {
    pub(crate) fn add_joint(
        &mut self,
        _a: Id,
        _b: Id,
        _spec: &JointSpec,
    ) -> Result<JointId, Error> {
        Err(MISSING)
    }

    pub(crate) fn join(&mut self, _joining: &Joining) -> Result<JointId, Error> {
        Err(MISSING)
    }

    pub(crate) fn remove_joint(&mut self, _joint: JointId) -> Result<(), Error> {
        Err(MISSING)
    }

    pub(crate) fn set_joint_drive(
        &mut self,
        _joint: JointId,
        _change: Option<&JointDrive>,
    ) -> Result<(), Error> {
        Err(MISSING)
    }

    pub(crate) fn set_muscle(
        &mut self,
        _joint: JointId,
        _muscle: Option<&Muscle>,
    ) -> Result<(), Error> {
        Err(MISSING)
    }

    pub(crate) fn joint(&self, _joint: JointId) -> Option<JointState> {
        None
    }

    pub(crate) fn broken_joints(&self) -> &[BrokenJoint] {
        &[]
    }

    pub(crate) fn add_ragdoll(&mut self, _ragdoll: &RagdollSpec) -> Result<Vec<JointId>, Error> {
        Err(MISSING)
    }

    pub(crate) fn let_through(&mut self, _a: Id, _b: Id) -> Result<(), Error> {
        Err(MISSING)
    }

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

    pub(crate) fn add_character(
        &mut self,
        _id: Id,
        _spec: &CharacterSpec,
        _position: Vec3,
    ) -> Result<(), Error> {
        Err(MISSING)
    }

    pub(crate) fn walk(&mut self, _id: Id, _velocity: Vec3) -> Result<(), Error> {
        Err(MISSING)
    }

    pub(crate) fn jump(&mut self, _id: Id, _speed: f32) -> Result<(), Error> {
        Err(MISSING)
    }

    pub(crate) fn character(&self, _id: Id) -> Option<CharacterState> {
        None
    }

    pub(crate) fn motion(&self, _id: Id) -> Option<CharacterMotion> {
        None
    }

    pub(crate) fn set_motion(&mut self, _id: Id, _motion: &CharacterMotion) -> Result<(), Error> {
        Err(MISSING)
    }
}
