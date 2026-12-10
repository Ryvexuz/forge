//! Dual-Quaternion Skinning (DQS) with antipodal hemisphere alignment for volume-preserving
//! joint deformation.

use crate::skeleton::{Quat, Vec3, WorldPose};
use crate::weights::{SkinWeightTable, WeightError};

/// Unit/general dual quaternion `real + eps * dual` representing rigid 3D transformation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DualQuat {
    pub real: Quat,
    pub dual: Quat,
}

impl DualQuat {
    pub const ZERO: Self = Self {
        real: Quat { x: 0.0, y: 0.0, z: 0.0, w: 0.0 },
        dual: Quat { x: 0.0, y: 0.0, z: 0.0, w: 0.0 },
    };

    pub const IDENTITY: Self = Self {
        real: Quat::IDENTITY,
        dual: Quat { x: 0.0, y: 0.0, z: 0.0, w: 0.0 },
    };

    #[must_use]
    pub fn from_rotation_translation(rot: Quat, trans: Vec3) -> Self {
        let r = rot.try_normalize(1e-12).unwrap_or(Quat::IDENTITY);
        let t_q = Quat {
            x: trans.x,
            y: trans.y,
            z: trans.z,
            w: 0.0,
        };
        let tr = t_q * r;
        Self {
            real: r,
            dual: Quat {
                x: 0.5 * tr.x,
                y: 0.5 * tr.y,
                z: 0.5 * tr.z,
                w: 0.5 * tr.w,
            },
        }
    }

    /// Constructs the relative rigid transform dual quaternion moving from `rest` to `curr`.
    #[must_use]
    pub fn from_world_poses(rest: WorldPose, curr: WorldPose) -> Self {
        let inv = invert_world_pose(rest);
        Self::from_pose_and_inverse(curr, inv)
    }

    /// Constructs the relative rigid transform `curr * rest_inverse`.
    #[must_use]
    pub fn from_pose_and_inverse(curr: WorldPose, rest_inverse: WorldPose) -> Self {
        let dq_curr = Self::from_rotation_translation(curr.rot, curr.pos);
        let dq_inv = Self::from_rotation_translation(rest_inverse.rot, rest_inverse.pos);
        dq_curr.mul(dq_inv)
    }

    #[must_use]
    #[allow(clippy::should_implement_trait)]
    pub fn mul(self, rhs: Self) -> Self {
        let real = self.real * rhs.real;
        let a = self.real * rhs.dual;
        let b = self.dual * rhs.real;
        Self {
            real,
            dual: Quat {
                x: a.x + b.x,
                y: a.y + b.y,
                z: a.z + b.z,
                w: a.w + b.w,
            },
        }
    }

    #[must_use]
    pub fn normalized(self) -> Option<Self> {
        let len = (self.real.x * self.real.x
            + self.real.y * self.real.y
            + self.real.z * self.real.z
            + self.real.w * self.real.w)
            .sqrt();
        if !len.is_finite() || len <= 1e-14 {
            return None;
        }
        let inv = 1.0 / len;
        let r = Quat {
            x: self.real.x * inv,
            y: self.real.y * inv,
            z: self.real.z * inv,
            w: self.real.w * inv,
        };
        let d = Quat {
            x: self.dual.x * inv,
            y: self.dual.y * inv,
            z: self.dual.z * inv,
            w: self.dual.w * inv,
        };
        // Project out any radial component along `r` from `d` so `r . d == 0`.
        let dot_rd = r.x * d.x + r.y * d.y + r.z * d.z + r.w * d.w;
        Some(Self {
            real: r,
            dual: Quat {
                x: d.x - dot_rd * r.x,
                y: d.y - dot_rd * r.y,
                z: d.z - dot_rd * r.z,
                w: d.w - dot_rd * r.w,
            },
        })
    }

    #[must_use]
    pub fn to_rotation_translation(self) -> (Quat, Vec3) {
        let n = self.normalized().unwrap_or(Self::IDENTITY);
        let t_q = n.dual * n.real.conjugate();
        let trans = Vec3::new(2.0 * t_q.x, 2.0 * t_q.y, 2.0 * t_q.z);
        (n.real, trans)
    }

    #[must_use]
    pub fn transform_point(self, p: Vec3) -> Vec3 {
        let (rot, trans) = self.to_rotation_translation();
        rot.rotate_vec(p) + trans
    }

    #[must_use]
    pub fn transform_normal(self, n: Vec3) -> Vec3 {
        let (rot, _) = self.to_rotation_translation();
        rot.rotate_vec(n)
            .try_normalize(1e-12)
            .unwrap_or(Vec3::new(0.0, 1.0, 0.0))
    }

    /// Blends weighted dual quaternions with antipodal hemisphere alignment against
    /// the highest-weight influence.
    #[must_use]
    pub fn blend(items: &[(DualQuat, f64)]) -> Self {
        let Some((pivot_dq, _)) = items
            .iter()
            .filter(|(_, w)| *w > 0.0)
            .max_by(|a, b| a.1.total_cmp(&b.1))
        else {
            return Self::IDENTITY;
        };
        let ref_r = pivot_dq.real;
        let mut acc = Self::ZERO;
        for &(dq, w) in items {
            if w <= 0.0 {
                continue;
            }
            let dot = ref_r.x * dq.real.x
                + ref_r.y * dq.real.y
                + ref_r.z * dq.real.z
                + ref_r.w * dq.real.w;
            let sign = if dot < 0.0 { -w } else { w };
            acc.real.x += dq.real.x * sign;
            acc.real.y += dq.real.y * sign;
            acc.real.z += dq.real.z * sign;
            acc.real.w += dq.real.w * sign;
            acc.dual.x += dq.dual.x * sign;
            acc.dual.y += dq.dual.y * sign;
            acc.dual.z += dq.dual.z * sign;
            acc.dual.w += dq.dual.w * sign;
        }
        acc.normalized().unwrap_or(Self::IDENTITY)
    }
}

#[must_use]
pub fn invert_world_pose(pose: WorldPose) -> WorldPose {
    let inv_rot = pose.rot.conjugate().try_normalize(1e-12).unwrap_or(Quat::IDENTITY);
    let inv_pos = inv_rot.rotate_vec(pose.pos * -1.0);
    WorldPose {
        pos: inv_pos,
        rot: inv_rot,
    }
}

#[must_use]
pub fn invert_world_poses(rest_world: &[WorldPose]) -> Vec<WorldPose> {
    rest_world.iter().copied().map(invert_world_pose).collect()
}

/// Evaluates Dual-Quaternion Skinning (DQS) on `rest_positions` and `rest_normals` using
/// 4-bone-per-vertex `skin_indices` and `skin_weights` with antipodal hemisphere alignment.
pub fn deform_dqs(
    rest_positions: &[Vec3],
    rest_normals: &[Vec3],
    world_bone_transforms: &[WorldPose],
    rest_world_inverse: &[WorldPose],
    skin_indices: &[[usize; 4]],
    skin_weights: &[[f64; 4]],
) -> Result<(Vec<Vec3>, Vec<Vec3>), WeightError> {
    let v_count = rest_positions.len();
    let b_count = world_bone_transforms.len();
    if v_count == 0
        || b_count == 0
        || rest_normals.len() != v_count
        || skin_indices.len() != v_count
        || skin_weights.len() != v_count
        || rest_world_inverse.len() != b_count
    {
        return Err(WeightError::DimensionMismatch);
    }

    let mut bone_dqs = Vec::with_capacity(b_count);
    for (curr, inv) in world_bone_transforms.iter().zip(rest_world_inverse.iter()) {
        if !curr.pos.is_finite()
            || !curr.rot.is_finite()
            || curr.rot.try_normalize(1e-12).is_none()
            || !inv.pos.is_finite()
            || !inv.rot.is_finite()
            || inv.rot.try_normalize(1e-12).is_none()
        {
            return Err(WeightError::DimensionMismatch);
        }
        bone_dqs.push(DualQuat::from_pose_and_inverse(*curr, *inv));
    }

    let mut out_pos = Vec::with_capacity(v_count);
    let mut out_norm = Vec::with_capacity(v_count);

    for vi in 0..v_count {
        let p = rest_positions[vi];
        let n = rest_normals[vi];
        if !p.is_finite() || !n.is_finite() {
            return Err(WeightError::InvalidWeightValue(vi));
        }
        let idxs = skin_indices[vi];
        let ws = skin_weights[vi];
        let mut items = [(DualQuat::IDENTITY, 0.0_f64); 4];
        let mut sum = 0.0_f64;
        for k in 0..4 {
            let b = idxs[k];
            let w = ws[k];
            if !w.is_finite() || w < 0.0 {
                return Err(WeightError::InvalidWeightValue(vi));
            }
            if w > 0.0 {
                if b >= b_count {
                    return Err(WeightError::InvalidBoneIndex(b));
                }
                items[k] = (bone_dqs[b], w);
                sum += w;
            }
        }
        if sum <= 1e-12 {
            return Err(WeightError::EmptyVertexWeights(vi));
        }
        if (sum - 1.0).abs() > 1e-3 {
            return Err(WeightError::SumOutOfTolerance {
                vertex: vi,
                sum: format!("{sum:.8}"),
            });
        }
        let blended = DualQuat::blend(&items);
        out_pos.push(blended.transform_point(p));
        out_norm.push(blended.transform_normal(n));
    }

    Ok((out_pos, out_norm))
}

impl SkinWeightTable {
    /// Evaluates Dual-Quaternion Skinning using this sparse weight table relative to `rest_world`.
    pub fn deform_dqs(
        &self,
        rest_positions: &[Vec3],
        rest_normals: &[Vec3],
        rest_world: &[WorldPose],
        curr_world: &[WorldPose],
    ) -> Result<(Vec<Vec3>, Vec<Vec3>), WeightError> {
        if rest_positions.len() != self.vertex_count
            || rest_normals.len() != self.vertex_count
            || rest_world.len() != self.bone_count
            || curr_world.len() != self.bone_count
        {
            return Err(WeightError::DimensionMismatch);
        }
        let bone_dqs: Vec<DualQuat> = rest_world
            .iter()
            .zip(curr_world.iter())
            .map(|(&rw, &cw)| DualQuat::from_world_poses(rw, cw))
            .collect();

        let mut out_pos = Vec::with_capacity(self.vertex_count);
        let mut out_norm = Vec::with_capacity(self.vertex_count);
        let mut scratch = Vec::with_capacity(8);

        for vi in 0..self.vertex_count {
            let infs = &self.influences[vi];
            if infs.is_empty() {
                return Err(WeightError::EmptyVertexWeights(vi));
            }
            scratch.clear();
            for inf in infs {
                scratch.push((bone_dqs[inf.bone], inf.weight));
            }
            let blended = DualQuat::blend(&scratch);
            out_pos.push(blended.transform_point(rest_positions[vi]));
            out_norm.push(blended.transform_normal(rest_normals[vi]));
        }

        Ok((out_pos, out_norm))
    }
}
