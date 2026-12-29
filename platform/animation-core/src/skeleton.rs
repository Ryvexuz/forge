//! Skeleton hierarchy, forward kinematics, and linear blend skinning.

use crate::AnimError;
use crate::math::{Mat4, Transform, Vec3};

/// Single skeletal joint in hierarchical topological order (parent index `< self` index).
#[derive(Debug, Clone, PartialEq)]
pub struct Joint {
    pub name: String,
    pub parent: Option<usize>,
    pub rest: Transform,
    pub inverse_bind: Mat4,
}

/// Validated articulated skeleton.
#[derive(Debug, Clone, PartialEq)]
pub struct Skeleton {
    pub joints: Vec<Joint>,
}

/// Local-space joint transforms matching `Skeleton::joints` by index.
#[derive(Debug, Clone, PartialEq)]
pub struct Pose {
    pub locals: Vec<Transform>,
}

/// Vertex with up to 4 skeletal joint influences and normalized weights.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SkinVertex {
    pub position: Vec3,
    pub joints: [u16; 4],
    pub weights: [f32; 4],
}

impl Skeleton {
    pub fn new(joints: Vec<Joint>) -> Result<Self, AnimError> {
        if joints.is_empty() {
            return Err(AnimError::InvalidInput("skeleton cannot be empty".into()));
        }
        for (idx, joint) in joints.iter().enumerate() {
            if let Some(parent) = joint.parent
                && parent >= idx
            {
                return Err(AnimError::InvalidInput(format!(
                    "joint '{}' parent index {} must precede joint index {}",
                    joint.name, parent, idx
                )));
            }
        }
        Ok(Self { joints })
    }

    pub fn rest_pose(&self) -> Pose {
        Pose {
            locals: self.joints.iter().map(|j| j.rest).collect(),
        }
    }

    pub fn joint_index(&self, name: &str) -> Option<usize> {
        self.joints.iter().position(|j| j.name == name)
    }

    /// The one of [`Skeleton::compute_world_transforms`] for `joint`, without all the others.
    pub fn world_transform(&self, pose: &Pose, joint: usize) -> Result<Mat4, AnimError> {
        self.check_length(pose)?;
        let mut line = vec![joint];
        while let Some(parent) = line.last().and_then(|joint| self.joints[*joint].parent) {
            line.push(parent);
        }
        let joints = line.into_iter().rev();
        let mut locals = joints.map(|joint| pose.locals[joint].to_matrix());
        let first = locals.next().unwrap_or(Mat4::IDENTITY);
        Ok(locals.fold(first, |above, local| above.mul_affine(&local)))
    }

    fn check_length(&self, pose: &Pose) -> Result<(), AnimError> {
        if pose.locals.len() == self.joints.len() {
            return Ok(());
        }
        Err(AnimError::InvalidInput(format!(
            "pose joint count {} does not match skeleton joint count {}",
            pose.locals.len(),
            self.joints.len()
        )))
    }

    pub fn compute_world_transforms(&self, pose: &Pose) -> Result<Vec<Mat4>, AnimError> {
        let mut world = Vec::with_capacity(self.joints.len());
        self.world_transforms_into(pose, &mut world)?;
        Ok(world)
    }

    /// Like [`Skeleton::compute_world_transforms`], reusing `world`'s storage.
    pub fn world_transforms_into(
        &self,
        pose: &Pose,
        world: &mut Vec<Mat4>,
    ) -> Result<(), AnimError> {
        self.check_length(pose)?;
        world.clear();
        for (idx, joint) in self.joints.iter().enumerate() {
            let local_mat = pose.locals[idx].to_matrix();
            let world_mat = match joint.parent {
                Some(p) => world[p].mul_affine(&local_mat),
                None => local_mat,
            };
            world.push(world_mat);
        }
        Ok(())
    }

    pub fn skin_vertices(
        &self,
        pose: &Pose,
        vertices: &[SkinVertex],
    ) -> Result<Vec<Vec3>, AnimError> {
        let world = self.compute_world_transforms(pose)?;
        let mut skin_mats = Vec::with_capacity(self.joints.len());
        for (w, j) in world.iter().zip(self.joints.iter()) {
            skin_mats.push(*w * j.inverse_bind);
        }
        let mut out = Vec::with_capacity(vertices.len());
        for v in vertices {
            let mut acc = Vec3::ZERO;
            let mut weight_sum = 0.0f64;
            for (&ji, &w) in v.joints.iter().zip(v.weights.iter()) {
                let wf = f64::from(w);
                if wf == 0.0 {
                    continue;
                }
                let idx = usize::from(ji);
                if idx >= skin_mats.len() {
                    return Err(AnimError::InvalidInput(format!(
                        "skin vertex references out-of-range joint {idx}"
                    )));
                }
                acc += skin_mats[idx].transform_point(v.position) * wf;
                weight_sum += wf;
            }
            if weight_sum > 0.0 && (weight_sum - 1.0).abs() > 1e-6 {
                acc /= weight_sum;
            } else if weight_sum == 0.0 {
                acc = v.position;
            }
            out.push(acc);
        }
        Ok(out)
    }
}
