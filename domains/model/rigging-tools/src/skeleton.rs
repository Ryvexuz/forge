//! Vector/Quaternion math, skeletal hierarchy, forward kinematics, and biped builder.

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Vec3 {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

impl Vec3 {
    pub const ZERO: Self = Self { x: 0.0, y: 0.0, z: 0.0 };

    #[must_use]
    pub const fn new(x: f64, y: f64, z: f64) -> Self {
        Self { x, y, z }
    }

    #[must_use]
    pub fn dot(self, rhs: Self) -> f64 {
        self.x * rhs.x + self.y * rhs.y + self.z * rhs.z
    }

    #[must_use]
    pub fn cross(self, rhs: Self) -> Self {
        Self {
            x: self.y * rhs.z - self.z * rhs.y,
            y: self.z * rhs.x - self.x * rhs.z,
            z: self.x * rhs.y - self.y * rhs.x,
        }
    }

    #[must_use]
    pub fn length(self) -> f64 {
        self.dot(self).sqrt()
    }

    #[must_use]
    pub fn normalized(self) -> Option<Self> {
        let len = self.length();
        if !len.is_finite() || len <= 1e-12 {
            None
        } else {
            Some(Self::new(self.x / len, self.y / len, self.z / len))
        }
    }

    #[must_use]
    pub fn vadd(self, rhs: Self) -> Self {
        Self::new(self.x + rhs.x, self.y + rhs.y, self.z + rhs.z)
    }

    #[must_use]
    pub fn vsub(self, rhs: Self) -> Self {
        Self::new(self.x - rhs.x, self.y - rhs.y, self.z - rhs.z)
    }

    #[must_use]
    pub fn scale(self, s: f64) -> Self {
        Self::new(self.x * s, self.y * s, self.z * s)
    }

    #[must_use]
    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite() && self.z.is_finite()
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Quat {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub w: f64,
}

impl Quat {
    pub const IDENTITY: Self = Self { x: 0.0, y: 0.0, z: 0.0, w: 1.0 };

    #[must_use]
    pub fn from_axis_angle(axis: Vec3, angle_rad: f64) -> Self {
        let n = axis.normalized().unwrap_or(Vec3::new(0.0, 1.0, 0.0));
        let (s, c) = (0.5 * angle_rad).sin_cos();
        Self {
            x: n.x * s,
            y: n.y * s,
            z: n.z * s,
            w: c,
        }
    }

    #[must_use]
    pub fn normalized(self) -> Option<Self> {
        let len = (self.x * self.x + self.y * self.y + self.z * self.z + self.w * self.w).sqrt();
        if !len.is_finite() || len <= 1e-12 {
            None
        } else {
            Some(Self {
                x: self.x / len,
                y: self.y / len,
                z: self.z / len,
                w: self.w / len,
            })
        }
    }

    #[must_use]
    #[allow(clippy::should_implement_trait)]
    pub fn mul(self, rhs: Self) -> Self {
        Self {
            w: self.w * rhs.w - self.x * rhs.x - self.y * rhs.y - self.z * rhs.z,
            x: self.w * rhs.x + self.x * rhs.w + self.y * rhs.z - self.z * rhs.y,
            y: self.w * rhs.y - self.x * rhs.z + self.y * rhs.w + self.z * rhs.x,
            z: self.w * rhs.z + self.x * rhs.y - self.y * rhs.x + self.z * rhs.w,
        }
    }

    #[must_use]
    pub fn conjugate(self) -> Self {
        Self { x: -self.x, y: -self.y, z: -self.z, w: self.w }
    }

    #[must_use]
    pub fn rotate_vec(self, v: Vec3) -> Vec3 {
        let qv = Vec3::new(self.x, self.y, self.z);
        let t = qv.cross(v).scale(2.0);
        v.vadd(t.scale(self.w)).vadd(qv.cross(t))
    }

    #[must_use]
    pub fn slerp(self, mut rhs: Self, t: f64) -> Self {
        let mut dot = self.x * rhs.x + self.y * rhs.y + self.z * rhs.z + self.w * rhs.w;
        if dot < 0.0 {
            rhs = Self { x: -rhs.x, y: -rhs.y, z: -rhs.z, w: -rhs.w };
            dot = -dot;
        }
        if dot > 0.999_95 {
            return Self {
                x: self.x + (rhs.x - self.x) * t,
                y: self.y + (rhs.y - self.y) * t,
                z: self.z + (rhs.z - self.z) * t,
                w: self.w + (rhs.w - self.w) * t,
            }
            .normalized()
            .unwrap_or(Self::IDENTITY);
        }
        let theta0 = dot.clamp(-1.0, 1.0).acos();
        let sin0 = theta0.sin();
        let theta = theta0 * t;
        let s0 = (theta0 - theta).sin() / sin0;
        let s1 = theta.sin() / sin0;
        Self {
            x: s0 * self.x + s1 * rhs.x,
            y: s0 * self.y + s1 * rhs.y,
            z: s0 * self.z + s1 * rhs.z,
            w: s0 * self.w + s1 * rhs.w,
        }
    }

    #[must_use]
    pub fn angular_distance(self, rhs: Self) -> f64 {
        let dot = (self.x * rhs.x + self.y * rhs.y + self.z * rhs.z + self.w * rhs.w)
            .abs()
            .clamp(0.0, 1.0);
        2.0 * dot.acos()
    }

    #[must_use]
    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite() && self.z.is_finite() && self.w.is_finite()
    }
}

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
                || b.rest_local_rot.normalized().is_none()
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
            if !p.pos.is_finite() || !p.rot.is_finite() || p.rot.normalized().is_none() {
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
                        let rot = locals[i].rot.normalized().unwrap();
                        solved[i] = Some(WorldPose { pos: locals[i].pos, rot });
                        remaining -= 1;
                        progress = true;
                    }
                    Some(p) => {
                        if let Some(pw) = solved[p] {
                            let rot = pw.rot.mul(locals[i].rot).normalized().unwrap();
                            let pos = pw.pos.vadd(pw.rot.rotate_vec(locals[i].pos));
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

/// Canonical 13-bone biped rig (height 1.8m, hip height 0.96m, 0.48m thigh + 0.48m shin).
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
