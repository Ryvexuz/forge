//! Vector/Quaternion math, skeletal hierarchy, forward kinematics, and biped builder.

use std::fmt;

pub use foundation::quat::DQuat as Quat;
pub use foundation::vec::DVec3 as Vec3;

#[derive(Debug, Clone, PartialEq)]
pub struct Bone {
    pub name: String,
    pub parent: Option<usize>,
    pub rest_local_pos: Vec3,
    pub rest_local_rot: Quat,
    pub length: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LocalPose {
    pub pos: Vec3,
    pub rot: Quat,
}

impl Default for LocalPose {
    fn default() -> Self {
        Self { pos: Vec3::ZERO, rot: Quat::IDENTITY }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WorldPose {
    pub pos: Vec3,
    pub rot: Quat,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Skeleton {
    pub rest_height: f64,
    pub bones: Vec<Bone>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RigError {
    InvalidHierarchy(&'static str),
    DuplicateBoneName,
    InvalidPose(&'static str),
    BoneLimitExceeded,
}

impl fmt::Display for RigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidHierarchy(m) => write!(f, "invalid skeleton hierarchy: {m}"),
            Self::DuplicateBoneName => write!(f, "duplicate bone name"),
            Self::InvalidPose(m) => write!(f, "invalid pose: {m}"),
            Self::BoneLimitExceeded => write!(f, "bone count exceeds max_bones"),
        }
    }
}

impl std::error::Error for RigError {}

impl Skeleton {
    pub fn validate(&self, max_bones: usize) -> Result<(), RigError> {
        if self.bones.is_empty() {
            return Err(RigError::InvalidHierarchy("empty skeleton"));
        }
        if self.bones.len() > max_bones {
            return Err(RigError::BoneLimitExceeded);
        }
        if !self.rest_height.is_finite() || self.rest_height <= 0.0 {
            return Err(RigError::InvalidHierarchy("rest_height must be > 0"));
        }
        for i in 0..self.bones.len() {
            for j in (i + 1)..self.bones.len() {
                if self.bones[i].name == self.bones[j].name {
                    return Err(RigError::DuplicateBoneName);
                }
            }
            let b = &self.bones[i];
            if b.name.trim().is_empty()
                || !b.rest_local_pos.is_finite()
                || !b.rest_local_rot.is_finite()
                || b.rest_local_rot.try_normalize(1e-12).is_none()
                || !b.length.is_finite()
                || b.length < 0.0
            {
                return Err(RigError::InvalidHierarchy("corrupt bone transform"));
            }
            if let Some(p) = b.parent
                && p >= self.bones.len()
            {
                return Err(RigError::InvalidHierarchy("parent index out of bounds"));
            }
            // Cycle guard
            let mut cur = b.parent;
            let mut steps = 0;
            while let Some(p) = cur {
                if p >= self.bones.len() {
                    return Err(RigError::InvalidHierarchy("parent index out of bounds"));
                }
                if p == i || steps >= self.bones.len() {
                    return Err(RigError::InvalidHierarchy("cycle in bone parenting"));
                }
                cur = self.bones[p].parent;
                steps += 1;
            }
        }
        Ok(())
    }

    #[must_use]
    pub fn bone_index(&self, name: &str) -> Option<usize> {
        self.bones.iter().position(|b| b.name == name)
    }

    #[must_use]
    pub fn rest_local_poses(&self) -> Vec<LocalPose> {
        self.bones
            .iter()
            .map(|b| LocalPose { pos: b.rest_local_pos, rot: b.rest_local_rot })
            .collect()
    }

    pub fn eval_world_poses(&self, locals: &[LocalPose]) -> Result<Vec<WorldPose>, RigError> {
        if locals.len() != self.bones.len() {
            return Err(RigError::InvalidPose("local pose length mismatch"));
        }
        for p in locals {
            if !p.pos.is_finite()
                || !p.rot.is_finite()
                || p.rot.try_normalize(1e-12).is_none()
            {
                return Err(RigError::InvalidPose("non-finite or zero pose quaternion"));
            }
        }
        // Topological order evaluation (supports any valid non-cyclic parent ordering).
        let mut solved = vec![None::<WorldPose>; self.bones.len()];
        let mut remaining = self.bones.len();
        while remaining > 0 {
            let mut progress = false;
            for i in 0..self.bones.len() {
                if solved[i].is_some() {
                    continue;
                }
                match self.bones[i].parent {
                    None => {
                        let rot = locals[i].rot.try_normalize(1e-12).unwrap();
                        solved[i] = Some(WorldPose { pos: locals[i].pos, rot });
                        remaining -= 1;
                        progress = true;
                    }
                    Some(p) => {
                        if let Some(pw) = *solved.get(p).ok_or(RigError::InvalidHierarchy("parent index out of bounds"))? {
                            let rot = (pw.rot * locals[i].rot).try_normalize(1e-12).unwrap();
                            let pos = pw.pos + pw.rot.rotate_vec(locals[i].pos);
                            solved[i] = Some(WorldPose { pos, rot });
                            remaining -= 1;
                            progress = true;
                        }
                    }
                }
            }
            if !progress {
                return Err(RigError::InvalidHierarchy("unresolvable cycle"));
            }
        }
        Ok(solved.into_iter().map(|s| s.unwrap()).collect())
    }
}

/// Canonical 14-bone biped rig (height 1.8m, hip height 0.96m, 0.48m thigh + 0.48m shin).
#[must_use]
pub fn default_biped_skeleton() -> Skeleton {
    let id = Quat::IDENTITY;
    Skeleton {
        rest_height: 1.80,
        bones: vec![
            Bone { name: "pelvis".into(), parent: None, rest_local_pos: Vec3::new(0.0, 0.96, 0.0), rest_local_rot: id, length: 0.16 },
            Bone { name: "spine".into(), parent: Some(0), rest_local_pos: Vec3::new(0.0, 0.16, 0.0), rest_local_rot: id, length: 0.34 },
            Bone { name: "chest".into(), parent: Some(1), rest_local_pos: Vec3::new(0.0, 0.34, 0.0), rest_local_rot: id, length: 0.18 },
            Bone { name: "head".into(), parent: Some(2), rest_local_pos: Vec3::new(0.0, 0.18, 0.0), rest_local_rot: id, length: 0.16 },
            Bone { name: "shoulder_l".into(), parent: Some(2), rest_local_pos: Vec3::new(-0.18, 0.14, 0.0), rest_local_rot: id, length: 0.28 },
            Bone { name: "hand_l".into(), parent: Some(4), rest_local_pos: Vec3::new(0.0, -0.28, 0.0), rest_local_rot: id, length: 0.24 },
            Bone { name: "shoulder_r".into(), parent: Some(2), rest_local_pos: Vec3::new(0.18, 0.14, 0.0), rest_local_rot: id, length: 0.28 },
            Bone { name: "hand_r".into(), parent: Some(6), rest_local_pos: Vec3::new(0.0, -0.28, 0.0), rest_local_rot: id, length: 0.24 },
            Bone { name: "thigh_l".into(), parent: Some(0), rest_local_pos: Vec3::new(-0.11, 0.0, 0.0), rest_local_rot: id, length: 0.48 },
            Bone { name: "shin_l".into(), parent: Some(8), rest_local_pos: Vec3::new(0.0, -0.48, 0.0), rest_local_rot: id, length: 0.48 },
            Bone { name: "foot_l".into(), parent: Some(9), rest_local_pos: Vec3::new(0.0, -0.48, 0.0), rest_local_rot: id, length: 0.14 },
            Bone { name: "thigh_r".into(), parent: Some(0), rest_local_pos: Vec3::new(0.11, 0.0, 0.0), rest_local_rot: id, length: 0.48 },
            Bone { name: "shin_r".into(), parent: Some(11), rest_local_pos: Vec3::new(0.0, -0.48, 0.0), rest_local_rot: id, length: 0.48 },
            Bone { name: "foot_r".into(), parent: Some(12), rest_local_pos: Vec3::new(0.0, -0.48, 0.0), rest_local_rot: id, length: 0.14 },
        ],
    }
}
