//! Vertex skinning weight table, paint brush, normalization, and linear blend skinning.

use std::fmt;

use crate::skeleton::{Quat, Skeleton, Vec3, WorldPose};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoneInfluence {
    pub bone: usize,
    pub weight: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SkinWeightTable {
    pub vertex_count: usize,
    pub bone_count: usize,
    pub influences: Vec<Vec<BoneInfluence>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WeightError {
    DimensionMismatch,
    EmptyVertexWeights(usize),
    InvalidBoneIndex(usize),
    InvalidWeightValue(usize),
    SumOutOfTolerance { vertex: usize, sum: String },
    VertexLimitExceeded,
}

impl fmt::Display for WeightError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DimensionMismatch => write!(f, "vertex/weight buffer dimension mismatch"),
            Self::EmptyVertexWeights(v) => write!(f, "vertex {v} has zero bone weights"),
            Self::InvalidBoneIndex(b) => write!(f, "invalid bone index {b}"),
            Self::InvalidWeightValue(v) => write!(f, "invalid non-finite/negative weight at vertex {v}"),
            Self::SumOutOfTolerance { vertex, sum } => {
                write!(f, "vertex {vertex} weight sum {sum} out of tolerance")
            }
            Self::VertexLimitExceeded => write!(f, "vertex count exceeds max_vertices"),
        }
    }
}

impl std::error::Error for WeightError {}

impl SkinWeightTable {
    pub fn empty(vertex_count: usize, bone_count: usize, max_vertices: usize) -> Result<Self, WeightError> {
        if vertex_count == 0 || bone_count == 0 {
            return Err(WeightError::DimensionMismatch);
        }
        if vertex_count > max_vertices {
            return Err(WeightError::VertexLimitExceeded);
        }
        Ok(Self {
            vertex_count,
            bone_count,
            influences: vec![Vec::new(); vertex_count],
        })
    }

    pub fn assign_vertex(&mut self, vertex: usize, list: &[(usize, f64)]) -> Result<(), WeightError> {
        if vertex >= self.vertex_count {
            return Err(WeightError::DimensionMismatch);
        }
        if list.is_empty() {
            return Err(WeightError::EmptyVertexWeights(vertex));
        }
        let mut parsed = Vec::with_capacity(list.len());
        let mut sum = 0.0_f64;
        for &(bone, w) in list {
            if bone >= self.bone_count {
                return Err(WeightError::InvalidBoneIndex(bone));
            }
            if !w.is_finite() || w < 0.0 {
                return Err(WeightError::InvalidWeightValue(vertex));
            }
            if w > 0.0 {
                parsed.push(BoneInfluence { bone, weight: w });
                sum += w;
            }
        }
        if parsed.is_empty() || sum <= 1e-12 {
            return Err(WeightError::EmptyVertexWeights(vertex));
        }
        for inf in &mut parsed {
            inf.weight /= sum;
        }
        self.influences[vertex] = parsed;
        Ok(())
    }

    pub fn paint_vertex(&mut self, vertex: usize, bone: usize, target_weight: f64, alpha: f64) -> Result<(), WeightError> {
        if vertex >= self.vertex_count {
            return Err(WeightError::DimensionMismatch);
        }
        if bone >= self.bone_count {
            return Err(WeightError::InvalidBoneIndex(bone));
        }
        if !target_weight.is_finite() || !(0.0..=1.0).contains(&target_weight)
            || !alpha.is_finite() || !(0.0..=1.0).contains(&alpha)
        {
            return Err(WeightError::InvalidWeightValue(vertex));
        }
        if self.influences[vertex].is_empty() {
            self.influences[vertex].push(BoneInfluence { bone, weight: 1.0 });
            return Ok(());
        }
        let mut next = self.influences[vertex].clone();
        if let Some(pos) = next.iter().position(|i| i.bone == bone) {
            next[pos].weight = next[pos].weight * (1.0 - alpha) + target_weight * alpha;
        } else {
            next.push(BoneInfluence { bone, weight: target_weight * alpha });
        }
        let pairs: Vec<(usize, f64)> = next.into_iter().map(|i| (i.bone, i.weight)).collect();
        self.assign_vertex(vertex, &pairs)
    }

    pub fn validate(&self, tol: f64) -> Result<(), WeightError> {
        if self.influences.len() != self.vertex_count {
            return Err(WeightError::DimensionMismatch);
        }
        for (vi, list) in self.influences.iter().enumerate() {
            if list.is_empty() {
                return Err(WeightError::EmptyVertexWeights(vi));
            }
            let mut sum = 0.0_f64;
            for inf in list {
                if inf.bone >= self.bone_count {
                    return Err(WeightError::InvalidBoneIndex(inf.bone));
                }
                if !inf.weight.is_finite() || inf.weight < 0.0 || inf.weight > 1.0 + tol {
                    return Err(WeightError::InvalidWeightValue(vi));
                }
                sum += inf.weight;
            }
            if (sum - 1.0).abs() > tol {
                return Err(WeightError::SumOutOfTolerance {
                    vertex: vi,
                    sum: format!("{sum:.8}"),
                });
            }
        }
        Ok(())
    }

    /// Generates smooth geodesic/inverse-distance-squared bind weights from rest vertex positions.
    pub fn bind_by_distance(
        skel: &Skeleton,
        rest_vertices: &[Vec3],
        max_vertices: usize,
    ) -> Result<Self, WeightError> {
        let rest_local = skel.rest_local_poses();
        let rest_world = skel
            .eval_world_poses(&rest_local)
            .map_err(|_| WeightError::DimensionMismatch)?;
        let mut table = Self::empty(rest_vertices.len(), skel.bones.len(), max_vertices)?;
        for (vi, &vp) in rest_vertices.iter().enumerate() {
            let mut scored: Vec<(usize, f64)> = rest_world
                .iter()
                .enumerate()
                .map(|(bi, bw)| {
                    let d2 = vp.vsub(bw.pos).dot(vp.vsub(bw.pos)) + 1e-4;
                    (bi, 1.0 / d2)
                })
                .collect();
            scored.sort_by(|a, b| b.1.total_cmp(&a.1));
            scored.truncate(4);
            table.assign_vertex(vi, &scored)?;
        }
        Ok(table)
    }

    /// Evaluates Linear Blend Skinning vertex positions relative to bind `rest_world` poses.
    pub fn deform_lbs(
        &self,
        rest_vertices: &[Vec3],
        rest_world: &[WorldPose],
        curr_world: &[WorldPose],
    ) -> Result<Vec<Vec3>, WeightError> {
        if rest_vertices.len() != self.vertex_count
            || rest_world.len() != self.bone_count
            || curr_world.len() != self.bone_count
        {
            return Err(WeightError::DimensionMismatch);
        }
        let mut out = Vec::with_capacity(self.vertex_count);
        for (vi, &vp) in rest_vertices.iter().enumerate() {
            let mut acc = Vec3::ZERO;
            for inf in &self.influences[vi] {
                let rw = rest_world[inf.bone];
                let cw = curr_world[inf.bone];
                let local_pt = rw.rot.conjugate().rotate_vec(vp.vsub(rw.pos));
                let moved = cw.pos.vadd(cw.rot.rotate_vec(local_pt));
                acc = acc.vadd(moved.scale(inf.weight));
            }
            out.push(acc);
        }
        Ok(out)
    }
}

#[must_use]
pub fn default_biped_mesh_vertices(skel: &Skeleton) -> Vec<Vec3> {
    let rest_local = skel.rest_local_poses();
    let rest_world = skel.eval_world_poses(&rest_local).unwrap();
    let mut verts = Vec::with_capacity(rest_world.len() * 2);
    for bw in &rest_world {
        verts.push(bw.pos.vadd(Vec3::new(0.0, 0.0, 0.04)));
        verts.push(bw.pos.vadd(Vec3::new(0.0, 0.0, -0.04)));
    }
    let _ = Quat::IDENTITY;
    verts
}
