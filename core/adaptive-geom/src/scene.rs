//! Instanced multi-mesh Cluster DAG scene management (`AG-8`) without geometry duplication.

use crate::dag::{CameraView, ClusterDag, CutConfig};
use crate::quant::{
    add3, cross3, dot3, is_cone_backfacing, len3, merge_bounding_spheres, normalize3_or, scale3,
    sub3,
};

/// A deduplicated `ClusterDag` mesh slot stored once in a `DagScene`.
#[derive(Clone, Debug)]
pub struct DagMeshSlot {
    pub mesh_id: usize,
    pub name: String,
    pub dag: ClusterDag,
    pub bounds_min: [f32; 3],
    pub bounds_max: [f32; 3],
}

/// A rigid TRS (translation + Y-yaw + uniform scale) instance referencing a `DagMeshSlot`.
#[derive(Clone, Debug)]
pub struct DagInstance {
    pub id: u64,
    pub mesh_id: usize,
    pub model_matrix: [[f32; 4]; 4],
    pub inv_model_matrix: [[f32; 4]; 4],
    pub uniform_scale: f32,
    pub world_bounds_center: [f32; 3],
    pub world_bounds_radius: f32,
    pub color_tint: [f32; 3],
    pub flags: u32,
}

impl DagInstance {
    /// Builds a validated `DagInstance` from translation, Y-axis yaw (radians), and uniform scale.
    #[allow(clippy::too_many_arguments)]
    pub fn from_trs(
        id: u64,
        mesh_id: usize,
        translation: [f32; 3],
        yaw_rad: f32,
        uniform_scale: f32,
        color_tint: [f32; 3],
        mesh_bounds_center: [f32; 3],
        mesh_bounds_radius: f32,
    ) -> Result<Self, String> {
        for (k, &v) in translation.iter().enumerate() {
            if !v.is_finite() {
                return Err(format!("DagInstance translation[{k}] ({v}) must be finite"));
            }
        }
        if !yaw_rad.is_finite() {
            return Err(format!("DagInstance yaw_rad ({yaw_rad}) must be finite"));
        }
        if !uniform_scale.is_finite() || uniform_scale <= 0.0 {
            return Err(format!(
                "DagInstance uniform_scale ({uniform_scale}) must be finite and > 0"
            ));
        }
        for (k, &c) in color_tint.iter().enumerate() {
            if !c.is_finite() {
                return Err(format!("DagInstance color_tint[{k}] ({c}) must be finite"));
            }
        }
        for (k, &v) in mesh_bounds_center.iter().enumerate() {
            if !v.is_finite() {
                return Err(format!(
                    "DagInstance mesh_bounds_center[{k}] ({v}) must be finite"
                ));
            }
        }
        if !mesh_bounds_radius.is_finite() || mesh_bounds_radius < 0.0 {
            return Err(format!(
                "DagInstance mesh_bounds_radius ({mesh_bounds_radius}) must be finite and >= 0"
            ));
        }

        let (sin_y, cos_y) = yaw_rad.sin_cos();
        let s = uniform_scale;
        let [tx, ty, tz] = translation;

        // Column-major M = T * R_y(yaw) * S(s).
        let model_matrix = [
            [s * cos_y, 0.0, -s * sin_y, 0.0],
            [0.0, s, 0.0, 0.0],
            [s * sin_y, 0.0, s * cos_y, 0.0],
            [tx, ty, tz, 1.0],
        ];

        // Column-major M^-1 = S^-1 * R_y(-yaw) * T^-1.
        let inv_s = 1.0 / s;
        let inv_tx = -(cos_y * tx - sin_y * tz) * inv_s;
        let inv_ty = -ty * inv_s;
        let inv_tz = -(sin_y * tx + cos_y * tz) * inv_s;
        let inv_model_matrix = [
            [inv_s * cos_y, 0.0, inv_s * sin_y, 0.0],
            [0.0, inv_s, 0.0, 0.0],
            [-inv_s * sin_y, 0.0, inv_s * cos_y, 0.0],
            [inv_tx, inv_ty, inv_tz, 1.0],
        ];

        let world_bounds_center = transform_point(model_matrix, mesh_bounds_center);
        let world_bounds_radius = mesh_bounds_radius * s;

        Ok(Self {
            id,
            mesh_id,
            model_matrix,
            inv_model_matrix,
            uniform_scale,
            world_bounds_center,
            world_bounds_radius,
            color_tint,
            flags: 0,
        })
    }
}

/// Output of `DagScene::select_cut` routing instanced geometry across HW, SW, and voxel paths.
#[derive(Clone, Debug, Default)]
pub struct InstancedCutSelection {
    /// `(instance_index, cluster_id)` pairs routed to HW raster.
    pub hw_items: Vec<(usize, usize)>,
    /// `(instance_index, cluster_id)` pairs routed to SW micro-poly raster.
    pub sw_items: Vec<(usize, usize)>,
    /// `(instance_index, voxel_brick_idx)` pairs routed to far-field voxel bricks.
    pub voxel_items: Vec<(usize, usize)>,
    pub visible_instances: usize,
    pub culled_instances: usize,
    pub active_tris: usize,
}

/// Multi-mesh instanced Cluster DAG scene sharing unique `DagMeshSlot` buffers across instances.
#[derive(Clone, Debug, Default)]
pub struct DagScene {
    pub meshes: Vec<DagMeshSlot>,
    pub instances: Vec<DagInstance>,
}

impl DagScene {
    /// Creates an empty `DagScene`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a unique `ClusterDag` mesh slot and returns its `mesh_id`.
    pub fn add_mesh(&mut self, name: impl Into<String>, dag: ClusterDag) -> usize {
        let mesh_id = self.meshes.len();
        let (bounds_min, bounds_max) = compute_dag_aabb(&dag);
        self.meshes.push(DagMeshSlot {
            mesh_id,
            name: name.into(),
            dag,
            bounds_min,
            bounds_max,
        });
        mesh_id
    }

    /// Adds a rigid TRS instance referencing `mesh_id` without duplicating any `ClusterDag` data.
    pub fn add_instance_trs(
        &mut self,
        id: u64,
        mesh_id: usize,
        translation: [f32; 3],
        yaw_rad: f32,
        uniform_scale: f32,
        color_tint: [f32; 3],
    ) -> Result<usize, String> {
        let slot = self
            .meshes
            .get(mesh_id)
            .ok_or_else(|| format!("DagScene::add_instance_trs invalid mesh_id {mesh_id}"))?;
        let (mesh_bounds_center, mesh_bounds_radius) = compute_dag_bounding_sphere(&slot.dag);
        let inst = DagInstance::from_trs(
            id,
            mesh_id,
            translation,
            yaw_rad,
            uniform_scale,
            color_tint,
            mesh_bounds_center,
            mesh_bounds_radius,
        )?;
        let inst_idx = self.instances.len();
        self.instances.push(inst);
        Ok(inst_idx)
    }

    /// Returns the total source triangle count stored across unique `DagMeshSlot`s.
    pub fn unique_source_tri_count(&self) -> usize {
        self.meshes.iter().map(|m| m.dag.source_tri_count).sum()
    }

    /// Returns the effective triangle count summed across all placed instances.
    pub fn total_instanced_tri_count(&self) -> usize {
        self.instances
            .iter()
            .map(|inst| {
                self.meshes
                    .get(inst.mesh_id)
                    .map_or(0, |m| m.dag.source_tri_count)
            })
            .sum()
    }

    /// Evaluates an instanced screen-space cut across all instances in `self`.
    pub fn select_cut(&self, view: &CameraView, cfg: &CutConfig) -> InstancedCutSelection {
        let mut sel = InstancedCutSelection::default();
        if self.instances.is_empty() || self.meshes.is_empty() {
            return sel;
        }

        let world_frustum = if view.enable_frustum {
            Some(SceneFrustum::from_camera(view, 0.02))
        } else {
            None
        };

        let half_fov = (view.fov_y_rad.clamp(0.05, 3.0) * 0.5).tan().max(1e-4);
        let proj_scale = (view.viewport_h.max(1) as f32) / (2.0 * half_fov);

        for (inst_idx, inst) in self.instances.iter().enumerate() {
            if let Some(ref wf) = world_frustum
                && !wf.intersects_sphere(inst.world_bounds_center, inst.world_bounds_radius)
            {
                sel.culled_instances += 1;
                continue;
            }

            let Some(slot) = self.meshes.get(inst.mesh_id) else {
                continue;
            };
            sel.visible_instances += 1;
            if slot.dag.clusters.is_empty() {
                continue;
            }

            let eye_local = transform_point(inst.inv_model_matrix, view.eye);
            let forward_local = normalize3_or(
                transform_dir(inst.inv_model_matrix, view.forward),
                [0.0, 0.0, -1.0],
            );

            let local_frustum = if view.enable_frustum {
                let local_view = CameraView {
                    eye: eye_local,
                    forward: forward_local,
                    fov_y_rad: view.fov_y_rad,
                    viewport_w: view.viewport_w,
                    viewport_h: view.viewport_h,
                    enable_frustum: true,
                    enable_backface: view.enable_backface,
                };
                Some(SceneFrustum::from_camera(
                    &local_view,
                    0.02 / inst.uniform_scale,
                ))
            } else {
                None
            };

            let s = inst.uniform_scale;
            let mut stack: Vec<usize> = slot
                .dag
                .clusters
                .iter()
                .filter_map(|c| {
                    if c.parent_group.is_none() {
                        Some(c.id)
                    } else {
                        None
                    }
                })
                .collect();
            let mut visited_groups = vec![false; slot.dag.groups.len()];

            while let Some(cid) = stack.pop() {
                let c = &slot.dag.clusters[cid];

                if let Some(ref fr) = local_frustum
                    && !fr.intersects_sphere(c.sphere_center, c.sphere_radius)
                {
                    continue;
                }

                if let Some(gid) = c.child_group {
                    let g = &slot.dag.groups[gid];
                    let dist_surf_world =
                        (s * (len3(sub3(g.sphere_center, eye_local)) - g.sphere_radius)).max(0.1);
                    let group_err_px = ((g.parent_error * s) * proj_scale) / dist_surf_world;
                    if group_err_px > cfg.target_err_px {
                        if !visited_groups[gid] {
                            visited_groups[gid] = true;
                            stack.extend_from_slice(&g.child_clusters);
                        }
                        continue;
                    }
                }

                if view.enable_backface
                    && is_cone_backfacing(
                        eye_local,
                        c.sphere_center,
                        c.sphere_radius,
                        c.cone_axis,
                        c.cone_cos_half_angle,
                    )
                {
                    continue;
                }

                let dist_center_world = (s * len3(sub3(c.sphere_center, eye_local))).max(0.1);
                let radius_world = s * c.sphere_radius;
                let cluster_px = (2.0 * radius_world * proj_scale) / dist_center_world;
                let tri_count = c.tris.len().max(1) as f32;
                let avg_tri_px =
                    (2.0 * radius_world / tri_count.sqrt()) * proj_scale / dist_center_world;

                if cluster_px < cfg.subpixel_cull_px {
                    continue;
                }

                let use_voxel = c.voxel_brick_idx.is_some()
                    && (avg_tri_px <= cfg.voxel_crossover_px
                        || (c.is_foliage && avg_tri_px <= cfg.voxel_crossover_px * 1.5)
                        || cluster_px <= cfg.voxel_crossover_px * 4.0);

                if use_voxel {
                    if let Some(vi) = c.voxel_brick_idx {
                        sel.voxel_items.push((inst_idx, vi));
                    }
                } else if avg_tri_px <= cfg.sw_threshold_px {
                    sel.sw_items.push((inst_idx, cid));
                    sel.active_tris += c.tris.len();
                } else {
                    sel.hw_items.push((inst_idx, cid));
                    sel.active_tris += c.tris.len();
                }
            }
        }

        sel
    }
}

#[inline]
fn transform_point(m: [[f32; 4]; 4], p: [f32; 3]) -> [f32; 3] {
    [
        m[0][0] * p[0] + m[1][0] * p[1] + m[2][0] * p[2] + m[3][0],
        m[0][1] * p[0] + m[1][1] * p[1] + m[2][1] * p[2] + m[3][1],
        m[0][2] * p[0] + m[1][2] * p[1] + m[2][2] * p[2] + m[3][2],
    ]
}

#[inline]
fn transform_dir(m: [[f32; 4]; 4], d: [f32; 3]) -> [f32; 3] {
    [
        m[0][0] * d[0] + m[1][0] * d[1] + m[2][0] * d[2],
        m[0][1] * d[0] + m[1][1] * d[1] + m[2][1] * d[2],
        m[0][2] * d[0] + m[1][2] * d[1] + m[2][2] * d[2],
    ]
}

fn compute_dag_aabb(dag: &ClusterDag) -> ([f32; 3], [f32; 3]) {
    if dag.clusters.is_empty() {
        return ([0.0; 3], [0.0; 3]);
    }
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    for c in &dag.clusters {
        if c.level != 0 {
            continue;
        }
        for k in 0..3 {
            let lo = c.origin[k];
            let hi = c.origin[k] + c.extent[k];
            if lo < min[k] {
                min[k] = lo;
            }
            if hi > max[k] {
                max[k] = hi;
            }
        }
    }
    if !min[0].is_finite() {
        ([0.0; 3], [0.0; 3])
    } else {
        (min, max)
    }
}

fn compute_dag_bounding_sphere(dag: &ClusterDag) -> ([f32; 3], f32) {
    let root_spheres: Vec<([f32; 3], f32)> = dag
        .clusters
        .iter()
        .filter(|c| c.parent_group.is_none())
        .map(|c| (c.sphere_center, c.sphere_radius))
        .collect();
    merge_bounding_spheres(&root_spheres)
}

struct SceneFrustum {
    planes: [([f32; 3], f32); 5],
    eye: [f32; 3],
}

impl SceneFrustum {
    fn from_camera(view: &CameraView, near_dist: f32) -> Self {
        let f = normalize3_or(view.forward, [0.0, 0.0, -1.0]);
        let world_up = if f[1].abs() > 0.99 {
            [0.0, 0.0, 1.0]
        } else {
            [0.0, 1.0, 0.0]
        };
        let right = normalize3_or(cross3(f, world_up), [1.0, 0.0, 0.0]);
        let up = cross3(right, f);

        let half_v = view.fov_y_rad.clamp(0.05, 3.0) * 0.5;
        let aspect = (view.viewport_w.max(1) as f32) / (view.viewport_h.max(1) as f32);
        let half_h = (half_v.tan() * aspect).atan();

        let (sv, cv) = half_v.sin_cos();
        let (sh, ch) = half_h.sin_cos();

        let top_n = normalize3_or(add3(scale3(up, -cv), scale3(f, sv)), f);
        let bot_n = normalize3_or(add3(scale3(up, cv), scale3(f, sv)), f);
        let right_n = normalize3_or(add3(scale3(right, -ch), scale3(f, sh)), f);
        let left_n = normalize3_or(add3(scale3(right, ch), scale3(f, sh)), f);

        Self {
            planes: [
                (f, near_dist),
                (left_n, 0.0),
                (right_n, 0.0),
                (bot_n, 0.0),
                (top_n, 0.0),
            ],
            eye: view.eye,
        }
    }

    #[inline]
    fn intersects_sphere(&self, center: [f32; 3], radius: f32) -> bool {
        let rel = sub3(center, self.eye);
        for &(n, min_d) in &self.planes {
            if dot3(rel, n) < min_d - radius {
                return false;
            }
        }
        true
    }
}
