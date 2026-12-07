//! Bottom-up multi-level Cluster DAG, boundary-locked simplification, and continuous screen-space cut selection.

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};

use crate::cluster::{
    Cluster, ClusterGroup, MAX_CLUSTER_TRIS, MAX_CLUSTER_VERTS, SourceMesh, clusterize_mesh,
    clusterize_mesh_chunked, debug_assert_cluster_valid, morton_code_3d,
};
use crate::quant::{
    add3, compute_aabb, compute_scale_inv, cross3, dot3, is_cone_backfacing, len3, len_sq3,
    merge_bounding_spheres, normalize3_or, scale3, sub3,
};
use crate::voxel::VoxelBrickLod;

/// Summary of one hierarchy level in `ClusterDag`.
#[derive(Clone, Debug)]
pub struct DagLevel {
    pub level: usize,
    pub cluster_ids: Vec<usize>,
    pub group_ids: Vec<usize>,
    pub max_error: f32,
}

/// Camera parameters for screen-space DAG cut evaluation.
#[derive(Clone, Debug)]
pub struct CameraView {
    pub eye: [f32; 3],
    pub forward: [f32; 3],
    pub fov_y_rad: f32,
    pub viewport_w: u32,
    pub viewport_h: u32,
    pub enable_frustum: bool,
    pub enable_backface: bool,
}

/// Threshold configuration for continuous LOD cut selection and raster/voxel routing.
#[derive(Clone, Debug)]
pub struct CutConfig {
    pub target_err_px: f32,
    pub sw_threshold_px: f32,
    pub voxel_crossover_px: f32,
    pub subpixel_cull_px: f32,
}

impl Default for CutConfig {
    fn default() -> Self {
        Self {
            target_err_px: 1.0,
            sw_threshold_px: 8.0,
            voxel_crossover_px: 1.5,
            subpixel_cull_px: 0.5,
        }
    }
}

/// Output of `ClusterDag::select_cut` partitioning visible geometry across HW, SW, and voxel paths.
#[derive(Clone, Debug, Default)]
pub struct CutSelection {
    pub hw_clusters: Vec<usize>,
    pub sw_clusters: Vec<usize>,
    pub voxel_bricks: Vec<usize>,
    pub culled_frustum: usize,
    pub culled_backface: usize,
    pub culled_subpixel: usize,
    pub active_tris: usize,
}

/// Multi-level continuous LOD Cluster DAG with paired 4x4x4 voxel bricks.
#[derive(Clone, Debug)]
pub struct ClusterDag {
    pub levels: Vec<DagLevel>,
    pub clusters: Vec<Cluster>,
    pub groups: Vec<ClusterGroup>,
    pub voxels: Vec<VoxelBrickLod>,
    pub source_tri_count: usize,
}

/// Internal exact-precision cluster data used during bottom-up DAG construction.
#[derive(Clone)]
struct ExactClusterData {
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    colors: Vec<[f32; 3]>,
    tris: Vec<[u8; 3]>,
}

impl ClusterDag {
    /// Builds a multi-level `ClusterDag` from a single `SourceMesh`.
    pub fn build(mesh: &SourceMesh) -> Self {
        Self::build_multi(&[mesh])
    }

    /// Builds a multi-level `ClusterDag` from multiple `SourceMesh` layers (e.g. terrain + canopy),
    /// keeping foliage and opaque geometry in separate DAG branches.
    pub fn build_multi(meshes: &[&SourceMesh]) -> Self {
        let mut leaf_clusters = Vec::new();
        let mut source_tri_count = 0usize;
        for &mesh in meshes {
            source_tri_count += mesh.indices.len();
            let mut part = clusterize_mesh(mesh);
            for c in &mut part {
                c.id = leaf_clusters.len();
                leaf_clusters.push(c.clone());
            }
        }
        Self::build_from_leaves(leaf_clusters, source_tri_count)
    }

    /// Builds a chunk-aligned `ClusterDag` (`chunks_x x chunks_z`) for O(dirty chunks) refitting.
    pub(crate) fn build_chunked(mesh: &SourceMesh, chunks_x: u32, chunks_z: u32) -> Self {
        let leaf_clusters = clusterize_mesh_chunked(mesh, chunks_x, chunks_z);
        Self::build_from_leaves(leaf_clusters, mesh.indices.len())
    }

    fn build_from_leaves(mut leaf_clusters: Vec<Cluster>, source_tri_count: usize) -> Self {
        if leaf_clusters.is_empty() {
            return Self {
                levels: Vec::new(),
                clusters: Vec::new(),
                groups: Vec::new(),
                voxels: Vec::new(),
                source_tri_count,
            };
        }

        let mut clusters = Vec::with_capacity(leaf_clusters.len() * 2);
        let mut exact_data: Vec<ExactClusterData> = Vec::with_capacity(leaf_clusters.len() * 2);
        let mut groups: Vec<ClusterGroup> = Vec::new();
        let mut voxels: Vec<VoxelBrickLod> = Vec::with_capacity(leaf_clusters.len() * 2);
        let mut levels: Vec<DagLevel> = Vec::new();

        // Populate level 0 leaves and their exact decoded geometry + voxel bricks.
        let mut level_0_ids = Vec::with_capacity(leaf_clusters.len());
        for c in leaf_clusters.drain(..) {
            let cid = clusters.len();
            let n = c.verts_q.len();
            let mut pos = Vec::with_capacity(n);
            let mut norm = Vec::with_capacity(n);
            for i in 0..n {
                pos.push(c.decode_vertex_pos(i));
                norm.push(c.decode_vertex_normal(i));
            }
            let colors = c.colors.clone();
            let tris = c.tris.clone();

            let mut cluster = c;
            cluster.id = cid;
            cluster.level = 0;
            cluster.child_error = 0.0;
            let brick = VoxelBrickLod::from_cluster(&cluster);
            let brick_idx = voxels.len();
            voxels.push(brick);
            cluster.voxel_brick_idx = Some(brick_idx);
            debug_assert_cluster_valid(&cluster);

            clusters.push(cluster);
            exact_data.push(ExactClusterData {
                positions: pos,
                normals: norm,
                colors,
                tris,
            });
            level_0_ids.push(cid);
        }

        let (global_min, global_max) = compute_global_bounds(&exact_data);
        let global_extent = [
            (global_max[0] - global_min[0]).max(1e-3),
            (global_max[1] - global_min[1]).max(1e-3),
            (global_max[2] - global_min[2]).max(1e-3),
        ];
        let global_scale_inv = compute_scale_inv(global_extent);
        let max_leaf_quant_err = clusters
            .iter()
            .map(|c| c.extent[0].max(c.extent[1]).max(c.extent[2]) / 65535.0)
            .fold(1e-5_f32, f32::max);
        let cell_size = (max_leaf_quant_err * 4.0).max(1e-5);
        let key_scale = 1.0 / cell_size;

        // Maintain grouping units per branch (opaque vs foliage), where each unit is a slice of
        // sibling parent clusters created by one prior group (so they never split across parent groups).
        let mut opaque_units: Vec<Vec<usize>> = Vec::new();
        let mut foliage_units: Vec<Vec<usize>> = Vec::new();
        for &cid in &level_0_ids {
            if clusters[cid].is_foliage {
                foliage_units.push(vec![cid]);
            } else {
                opaque_units.push(vec![cid]);
            }
        }

        levels.push(DagLevel {
            level: 0,
            cluster_ids: level_0_ids,
            group_ids: Vec::new(),
            max_error: 0.0,
        });

        let mut cur_level = 0usize;
        const MAX_LEVELS: usize = 16;

        while cur_level < MAX_LEVELS {
            let mut next_opaque_units = Vec::new();
            let mut next_foliage_units = Vec::new();
            let mut cur_level_group_ids = Vec::new();
            let mut next_level_cluster_ids = Vec::new();
            let mut level_max_err = 0.0_f32;

            // Group opaque units if > 1 cluster in branch.
            let mut planned_groups: Vec<(Vec<usize>, bool)> = Vec::new();
            plan_branch_groups(
                &opaque_units,
                &clusters,
                global_min,
                global_scale_inv,
                false,
                &mut planned_groups,
            );
            plan_branch_groups(
                &foliage_units,
                &clusters,
                global_min,
                global_scale_inv,
                true,
                &mut planned_groups,
            );

            if planned_groups.is_empty() {
                break;
            }

            // Build global vertex key -> owner group map at this level to lock shared boundaries.
            let mut key_owner: HashMap<[i64; 3], usize> = HashMap::new();
            const SHARED_BOUNDARY: usize = usize::MAX;
            for (local_gi, (child_ids, _)) in planned_groups.iter().enumerate() {
                for &cid in child_ids {
                    for &p in &exact_data[cid].positions {
                        let k = quant_key(p, global_min, key_scale);
                        let mut shared = false;
                        for dx in -1..=1 {
                            for dy in -1..=1 {
                                for dz in -1..=1 {
                                    let nk = [k[0] + dx, k[1] + dy, k[2] + dz];
                                    if let Some(owner) = key_owner.get_mut(&nk)
                                        && *owner != local_gi
                                    {
                                        *owner = SHARED_BOUNDARY;
                                        shared = true;
                                    }
                                }
                            }
                        }
                        if shared {
                            key_owner.insert(k, SHARED_BOUNDARY);
                        } else {
                            key_owner.entry(k).or_insert(local_gi);
                        }
                    }
                }
            }

            // Simplify each group and emit level `cur_level + 1` parent cluster(s).
            let mut any_tri_reduction = false;
            for (local_gi, (child_ids, is_foliage)) in planned_groups.into_iter().enumerate() {
                let gid = groups.len();
                let child_spheres: Vec<([f32; 3], f32)> = child_ids
                    .iter()
                    .map(|&cid| (clusters[cid].sphere_center, clusters[cid].sphere_radius))
                    .collect();
                let (group_center, group_radius) = merge_bounding_spheres(&child_spheres);

                let (simp, geometric_step) = simplify_group_interior(
                    &child_ids,
                    &exact_data,
                    &key_owner,
                    local_gi,
                    global_min,
                    key_scale,
                    group_radius,
                    is_foliage,
                );

                let orig_tris: usize = child_ids.iter().map(|&cid| clusters[cid].tris.len()).sum();
                if simp.tris.len() < orig_tris || child_ids.len() > 1 {
                    any_tri_reduction = true;
                }

                let max_child_err = child_ids
                    .iter()
                    .map(|&cid| clusters[cid].child_error)
                    .fold(0.0_f32, f32::max);
                let step = geometric_step.max(1e-4 * group_radius.max(1e-3));
                let group_parent_error = max_child_err + step;
                if group_parent_error > level_max_err {
                    level_max_err = group_parent_error;
                }

                // Assign group error back to child clusters and link parent_group.
                for &cid in &child_ids {
                    clusters[cid].parent_error = group_parent_error;
                    clusters[cid].parent_group = Some(gid);
                }

                // Partition simplified triangles into 1..=2 valid parent clusters.
                let parent_parts = partition_simplified_into_clusters(
                    &simp,
                    cur_level + 1,
                    is_foliage,
                    group_parent_error,
                    gid,
                );

                let mut parent_cluster_ids = Vec::with_capacity(parent_parts.len());
                for (mut pcluster, pexact) in parent_parts {
                    let pid = clusters.len();
                    pcluster.id = pid;
                    // Guarantee parent cluster sphere encloses the merged child group sphere.
                    let (merged_c, merged_r) = merge_bounding_spheres(&[
                        (pcluster.sphere_center, pcluster.sphere_radius),
                        (group_center, group_radius),
                    ]);
                    pcluster.sphere_center = merged_c;
                    pcluster.sphere_radius = merged_r;

                    let brick = VoxelBrickLod::from_cluster(&pcluster);
                    let brick_idx = voxels.len();
                    voxels.push(brick);
                    pcluster.voxel_brick_idx = Some(brick_idx);
                    debug_assert_cluster_valid(&pcluster);

                    clusters.push(pcluster);
                    exact_data.push(pexact);
                    parent_cluster_ids.push(pid);
                    next_level_cluster_ids.push(pid);
                }

                // Group voxel brick summarizes the parent cluster (or child geometry).
                let group_brick = parent_cluster_ids
                    .first()
                    .and_then(|&pid| clusters[pid].voxel_brick_idx);

                groups.push(ClusterGroup {
                    id: gid,
                    level: cur_level,
                    child_clusters: child_ids,
                    parent_clusters: parent_cluster_ids.clone(),
                    sphere_center: group_center,
                    sphere_radius: group_radius,
                    parent_error: group_parent_error,
                    voxel_brick_idx: group_brick,
                });
                cur_level_group_ids.push(gid);

                if is_foliage {
                    next_foliage_units.push(parent_cluster_ids);
                } else {
                    next_opaque_units.push(parent_cluster_ids);
                }
            }

            levels[cur_level].group_ids = cur_level_group_ids;
            levels[cur_level].max_error = level_max_err;

            cur_level += 1;
            levels.push(DagLevel {
                level: cur_level,
                cluster_ids: next_level_cluster_ids,
                group_ids: Vec::new(),
                max_error: 0.0,
            });

            opaque_units = next_opaque_units;
            foliage_units = next_foliage_units;

            if !any_tri_reduction {
                break;
            }
        }

        // Root clusters (parent_group == None) get a large finite sentinel parent_error so
        // they are always selected at extreme distances instead of dropping geometry.
        for c in &mut clusters {
            if c.parent_group.is_none() {
                c.parent_error = (c.child_error + c.sphere_radius * 1e4).max(1e6);
            }
        }
        if let Some(last) = levels.last_mut() {
            last.max_error = last
                .cluster_ids
                .iter()
                .map(|&cid| clusters[cid].parent_error)
                .fold(0.0_f32, f32::max);
        }

        Self {
            levels,
            clusters,
            groups,
            voxels,
            source_tri_count,
        }
    }

    /// Evaluates a continuous screen-space cut across the DAG and classifies visible clusters
    /// into hardware raster (`hw_clusters`), software micro-poly (`sw_clusters`), and `voxel_bricks`.
    pub fn select_cut(&self, view: &CameraView, cfg: &CutConfig) -> CutSelection {
        let mut sel = CutSelection::default();
        if self.clusters.is_empty() {
            return sel;
        }

        let frustum = if view.enable_frustum {
            Some(Frustum::from_camera(view))
        } else {
            None
        };

        let half_fov = (view.fov_y_rad.clamp(0.05, 3.0) * 0.5).tan().max(1e-4);
        let proj_scale = (view.viewport_h.max(1) as f32) / (2.0 * half_fov);

        let mut stack: Vec<usize> = self
            .clusters
            .iter()
            .filter_map(|c| if c.parent_group.is_none() { Some(c.id) } else { None })
            .collect();

        let mut visited_groups = vec![false; self.groups.len()];

        while let Some(cid) = stack.pop() {
            let c = &self.clusters[cid];

            if let Some(ref fr) = frustum
                && !fr.intersects_sphere(c.sphere_center, c.sphere_radius)
            {
                sel.culled_frustum += 1;
                continue;
            }

            if let Some(gid) = c.child_group {
                let g = &self.groups[gid];
                let group_err_px = project_error_px(
                    g.parent_error,
                    g.sphere_center,
                    g.sphere_radius,
                    view.eye,
                    proj_scale,
                );
                if group_err_px > cfg.target_err_px {
                    if !visited_groups[gid] {
                        visited_groups[gid] = true;
                        stack.extend_from_slice(&g.child_clusters);
                    }
                    continue;
                }
            }

            // Cluster `cid` lies on the active cut.
            if view.enable_backface
                && is_cone_backfacing(
                    view.eye,
                    c.sphere_center,
                    c.sphere_radius,
                    c.cone_axis,
                    c.cone_cos_half_angle,
                )
            {
                sel.culled_backface += 1;
                continue;
            }

            let dist_center = len3(sub3(c.sphere_center, view.eye)).max(0.1);
            let cluster_px = (2.0 * c.sphere_radius * proj_scale) / dist_center;
            let tri_count = c.tris.len().max(1) as f32;
            let avg_tri_px = (2.0 * c.sphere_radius / tri_count.sqrt()) * proj_scale / dist_center;

            if cluster_px < cfg.subpixel_cull_px {
                sel.culled_subpixel += 1;
                continue;
            }

            let use_voxel = c.voxel_brick_idx.is_some()
                && (avg_tri_px <= cfg.voxel_crossover_px
                    || (c.is_foliage && avg_tri_px <= cfg.voxel_crossover_px * 1.5)
                    || cluster_px <= cfg.voxel_crossover_px * 4.0);

            if use_voxel {
                if let Some(vi) = c.voxel_brick_idx {
                    sel.voxel_bricks.push(vi);
                }
            } else if avg_tri_px <= cfg.sw_threshold_px {
                sel.sw_clusters.push(cid);
                sel.active_tris += c.tris.len();
            } else {
                sel.hw_clusters.push(cid);
                sel.active_tris += c.tris.len();
            }
        }

        sel
    }
}

#[inline]
fn project_error_px(
    error_world: f32,
    sphere_center: [f32; 3],
    sphere_radius: f32,
    eye: [f32; 3],
    proj_scale: f32,
) -> f32 {
    let dist_surf = (len3(sub3(sphere_center, eye)) - sphere_radius).max(0.1);
    (error_world * proj_scale) / dist_surf
}

struct Frustum {
    planes: [([f32; 3], f32); 5], // near, left, right, bottom, top (inward normals)
    eye: [f32; 3],
}

impl Frustum {
    fn from_camera(view: &CameraView) -> Self {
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
                (f, 0.02),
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

fn compute_global_bounds(data: &[ExactClusterData]) -> ([f32; 3], [f32; 3]) {
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    for d in data {
        for &p in &d.positions {
            for k in 0..3 {
                if p[k] < min[k] {
                    min[k] = p[k];
                }
                if p[k] > max[k] {
                    max[k] = p[k];
                }
            }
        }
    }
    if !min[0].is_finite() {
        ([0.0; 3], [1.0; 3])
    } else {
        (min, max)
    }
}

#[inline]
fn quant_key(p: [f32; 3], min: [f32; 3], key_scale: f32) -> [i64; 3] {
    [
        ((p[0] - min[0]) * key_scale).round() as i64,
        ((p[1] - min[1]) * key_scale).round() as i64,
        ((p[2] - min[2]) * key_scale).round() as i64,
    ]
}

fn plan_branch_groups(
    units: &[Vec<usize>],
    clusters: &[Cluster],
    global_min: [f32; 3],
    global_scale_inv: [f32; 3],
    is_foliage: bool,
    out: &mut Vec<(Vec<usize>, bool)>,
) {
    let total_clusters: usize = units.iter().map(|u| u.len()).sum();
    if total_clusters <= 1 {
        return;
    }

    // Sort grouping units spatially by Morton code of their centroid.
    let mut keyed: Vec<(u32, usize)> = units
        .iter()
        .enumerate()
        .map(|(idx, u)| {
            let mut avg = [0.0_f32; 3];
            for &cid in u {
                avg = add3(avg, clusters[cid].sphere_center);
            }
            let c = scale3(avg, 1.0 / u.len().max(1) as f32);
            (morton_code_3d(c, global_min, global_scale_inv), idx)
        })
        .collect();
    keyed.sort_unstable();

    let ordered_units: Vec<&Vec<usize>> = keyed.iter().map(|&(_, i)| &units[i]).collect();

    // Pack units into groups of 2..=4 clusters without ever stranding a 1-cluster remainder.
    let mut i = 0usize;
    let mut rem_clusters = total_clusters;
    while i < ordered_units.len() {
        let mut group = Vec::with_capacity(4);
        let first = ordered_units[i];
        group.extend_from_slice(first);
        rem_clusters -= first.len();
        i += 1;

        while i < ordered_units.len() && group.len() < 4 {
            let next_len = ordered_units[i].len();
            if group.len() + next_len > 4 {
                break;
            }
            // Avoid leaving a single isolated cluster at the end if we can stop at 2 or 3 now.
            if group.len() >= 2 && rem_clusters == next_len + 1 {
                break;
            }
            group.extend_from_slice(ordered_units[i]);
            rem_clusters -= next_len;
            i += 1;
        }
        out.push((group, is_foliage));
    }
}

struct SimplifiedGroupMesh {
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    colors: Vec<[f32; 3]>,
    tris: Vec<[usize; 3]>,
}

#[derive(Clone, Copy)]
struct CollapseCandidate {
    cost: f32,
    u: usize,
    v: usize,
    ver_u: u32,
    ver_v: u32,
}

impl PartialEq for CollapseCandidate {
    fn eq(&self, other: &Self) -> bool {
        self.cost == other.cost && self.u == other.u && self.v == other.v
    }
}

impl Eq for CollapseCandidate {}

impl PartialOrd for CollapseCandidate {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for CollapseCandidate {
    fn cmp(&self, other: &Self) -> Ordering {
        // Min-heap via reversed float order.
        other
            .cost
            .total_cmp(&self.cost)
            .then_with(|| other.u.cmp(&self.u))
            .then_with(|| other.v.cmp(&self.v))
    }
}

#[allow(clippy::too_many_arguments)]
fn simplify_group_interior(
    child_ids: &[usize],
    exact_data: &[ExactClusterData],
    key_owner: &HashMap<[i64; 3], usize>,
    local_gi: usize,
    global_min: [f32; 3],
    key_scale: f32,
    group_radius: f32,
    is_foliage: bool,
) -> (SimplifiedGroupMesh, f32) {
    // Weld vertices across child clusters by quantized position key.
    let mut key_to_v: HashMap<[i64; 3], usize> = HashMap::new();
    let mut positions: Vec<[f32; 3]> = Vec::new();
    let mut normals: Vec<[f32; 3]> = Vec::new();
    let mut colors: Vec<[f32; 3]> = Vec::new();
    let mut counts: Vec<f32> = Vec::new();
    let mut is_locked: Vec<bool> = Vec::new();
    let mut tris: Vec<[usize; 3]> = Vec::new();

    for &cid in child_ids {
        let d = &exact_data[cid];
        let mut local_to_merged = Vec::with_capacity(d.positions.len());
        for i in 0..d.positions.len() {
            let p = d.positions[i];
            let k = quant_key(p, global_min, key_scale);
            let mut locked = false;
            let mut found_mv = None;
            for dx in -1..=1 {
                for dy in -1..=1 {
                    for dz in -1..=1 {
                        let nk = [k[0] + dx, k[1] + dy, k[2] + dz];
                        if key_owner.get(&nk).copied().is_some_and(|o| o != local_gi) {
                            locked = true;
                        }
                        if found_mv.is_none()
                            && let Some(&mv) = key_to_v.get(&nk)
                        {
                            found_mv = Some(mv);
                        }
                    }
                }
            }
            if let Some(mv) = found_mv {
                if !is_locked[mv] {
                    normals[mv] = add3(normals[mv], d.normals[i]);
                    colors[mv] = add3(colors[mv], d.colors[i]);
                    counts[mv] += 1.0;
                }
                if locked {
                    is_locked[mv] = true;
                }
                local_to_merged.push(mv);
            } else {
                let mv = positions.len();
                key_to_v.insert(k, mv);
                positions.push(p);
                normals.push(d.normals[i]);
                colors.push(d.colors[i]);
                counts.push(1.0);
                is_locked.push(locked);
                local_to_merged.push(mv);
            }
        }
        for &[a, b, c] in &d.tris {
            let va = local_to_merged[a as usize];
            let vb = local_to_merged[b as usize];
            let vc = local_to_merged[c as usize];
            if va != vb && vb != vc && vc != va {
                tris.push([va, vb, vc]);
            }
        }
    }

    let vcount = positions.len();
    for i in 0..vcount {
        normals[i] = normalize3_or(normals[i], [0.0, 1.0, 0.0]);
        if counts[i] > 1.0 {
            colors[i] = scale3(colors[i], 1.0 / counts[i]);
        }
    }

    if tris.len() <= 2 || vcount == 0 {
        return (
            SimplifiedGroupMesh {
                positions,
                normals,
                colors,
                tris,
            },
            1e-4 * group_radius.max(1e-3),
        );
    }

    let target_tris = (tris.len() / 2).max(1);
    let mut alive_tri = vec![true; tris.len()];
    let mut live_tri_count = tris.len();
    let mut alive_vert = vec![true; vcount];
    let mut vert_ver = vec![0u32; vcount];
    let mut vert_tris: Vec<Vec<usize>> = vec![Vec::new(); vcount];

    for (ti, &[a, b, c]) in tris.iter().enumerate() {
        vert_tris[a].push(ti);
        vert_tris[b].push(ti);
        vert_tris[c].push(ti);
    }

    let eval_edge = |u: usize,
                     v: usize,
                     positions: &[[f32; 3]],
                     normals: &[[f32; 3]],
                     is_locked: &[bool]|
     -> Option<f32> {
        if is_locked[u] && is_locked[v] {
            return None;
        }
        let edge_len = len3(sub3(positions[u], positions[v]));
        let curv = 1.0 - dot3(normals[u], normals[v]).clamp(-1.0, 1.0);
        let lock_bias = if is_locked[u] || is_locked[v] { 1.15 } else { 1.0 };
        Some(edge_len * (1.0 + 2.0 * curv) * lock_bias)
    };

    let mut heap = BinaryHeap::with_capacity(tris.len() * 3);
    for &[a, b, c] in &tris {
        for (u, v) in [(a, b), (b, c), (c, a)] {
            let (e0, e1) = if u < v { (u, v) } else { (v, u) };
            if let Some(cost) = eval_edge(e0, e1, &positions, &normals, &is_locked) {
                heap.push(CollapseCandidate {
                    cost,
                    u: e0,
                    v: e1,
                    ver_u: 0,
                    ver_v: 0,
                });
            }
        }
    }

    let mut max_disp = 0.0_f32;

    while live_tri_count > target_tris {
        let Some(cand) = heap.pop() else {
            break;
        };
        let (u, v) = (cand.u, cand.v);
        if !alive_vert[u]
            || !alive_vert[v]
            || vert_ver[u] != cand.ver_u
            || vert_ver[v] != cand.ver_v
            || (is_locked[u] && is_locked[v])
        {
            continue;
        }

        // Verify edge (u, v) still shares at least one live triangle.
        let mut shared_tris = 0usize;
        for &ti in &vert_tris[u] {
            if alive_tri[ti] && tris[ti].contains(&v) {
                shared_tris += 1;
            }
        }
        if shared_tris == 0 {
            continue;
        }

        // Decide which vertex remains (`keep`) and which is collapsed (`drop`).
        let (keep, drop, new_p, new_n, new_c) = if is_locked[u] {
            (u, v, positions[u], normals[u], colors[u])
        } else if is_locked[v] {
            (v, u, positions[v], normals[v], colors[v])
        } else {
            (
                u,
                v,
                scale3(add3(positions[u], positions[v]), 0.5),
                normalize3_or(add3(normals[u], normals[v]), normals[u]),
                scale3(add3(colors[u], colors[v]), 0.5),
            )
        };

        // Check for triangle inversions / foldovers if not foliage.
        let mut valid = true;
        for &ti in &vert_tris[drop] {
            if !alive_tri[ti] || tris[ti].contains(&keep) {
                continue;
            }
            if !triangle_survives_cleanly(tris[ti], drop, new_p, &positions, is_foliage) {
                valid = false;
                break;
            }
        }
        if valid && !is_locked[keep] {
            for &ti in &vert_tris[keep] {
                if !alive_tri[ti] || tris[ti].contains(&drop) {
                    continue;
                }
                if !triangle_survives_cleanly(tris[ti], keep, new_p, &positions, is_foliage) {
                    valid = false;
                    break;
                }
            }
        }
        // Guard against orphaning locked boundary vertices or pulling open-mesh perimeter edges inward.
        if valid && !is_foliage {
            for &ti in &vert_tris[drop] {
                if !alive_tri[ti] || !tris[ti].contains(&keep) {
                    continue;
                }
                for &ov in &tris[ti] {
                    if ov != keep && ov != drop && is_locked[ov] {
                        let has_other_tri = vert_tris[ov]
                            .iter()
                            .any(|&oti| alive_tri[oti] && !tris[oti].contains(&drop));
                        if !has_other_tri {
                            valid = false;
                            break;
                        }
                    }
                }
                if !valid {
                    break;
                }
            }
            if valid {
                let mut drop_on_border = false;
                let mut drop_nbrs: Vec<(usize, usize)> = Vec::new();
                for &ti in &vert_tris[drop] {
                    if !alive_tri[ti] {
                        continue;
                    }
                    for &nbr in &tris[ti] {
                        if nbr != drop {
                            if let Some(e) = drop_nbrs.iter_mut().find(|x| x.0 == nbr) {
                                e.1 += 1;
                            } else {
                                drop_nbrs.push((nbr, 1));
                            }
                        }
                    }
                }
                if drop_nbrs.iter().any(|&(_, cnt)| cnt == 1) {
                    drop_on_border = true;
                }
                if drop_on_border && shared_tris > 1 {
                    valid = false;
                }
                if valid && !is_locked[keep] {
                    let mut keep_nbrs: Vec<(usize, usize)> = Vec::new();
                    for &ti in &vert_tris[keep] {
                        if !alive_tri[ti] {
                            continue;
                        }
                        for &nbr in &tris[ti] {
                            if nbr != keep {
                                if let Some(e) = keep_nbrs.iter_mut().find(|x| x.0 == nbr) {
                                    e.1 += 1;
                                } else {
                                    keep_nbrs.push((nbr, 1));
                                }
                            }
                        }
                    }
                    if keep_nbrs.iter().any(|&(_, cnt)| cnt == 1) && shared_tris > 1 {
                        valid = false;
                    }
                }
            }
        }
        if !valid {
            continue;
        }

        let disp = len3(sub3(new_p, positions[drop])).max(len3(sub3(new_p, positions[keep])));
        if disp > max_disp {
            max_disp = disp;
        }

        positions[keep] = new_p;
        normals[keep] = new_n;
        colors[keep] = new_c;
        alive_vert[drop] = false;
        vert_ver[keep] += 1;
        vert_ver[drop] += 1;

        // Update triangles incident to `drop`.
        let drop_list = std::mem::take(&mut vert_tris[drop]);
        for ti in drop_list {
            if !alive_tri[ti] {
                continue;
            }
            if tris[ti].contains(&keep) {
                alive_tri[ti] = false;
                live_tri_count -= 1;
            } else {
                for slot in &mut tris[ti] {
                    if *slot == drop {
                        *slot = keep;
                    }
                }
                let [a, b, c] = tris[ti];
                if a == b || b == c || c == a {
                    alive_tri[ti] = false;
                    live_tri_count -= 1;
                } else {
                    vert_tris[keep].push(ti);
                }
            }
        }

        // Deduplicate `vert_tris[keep]` and push updated adjacent edges.
        vert_tris[keep].retain(|&ti| alive_tri[ti]);
        vert_tris[keep].sort_unstable();
        vert_tris[keep].dedup();

        for &ti in &vert_tris[keep] {
            for &nbr in &tris[ti] {
                if nbr != keep && alive_vert[nbr] {
                    let (e0, e1) = if keep < nbr { (keep, nbr) } else { (nbr, keep) };
                    if let Some(cost) = eval_edge(e0, e1, &positions, &normals, &is_locked) {
                        heap.push(CollapseCandidate {
                            cost,
                            u: e0,
                            v: e1,
                            ver_u: vert_ver[e0],
                            ver_v: vert_ver[e1],
                        });
                    }
                }
            }
        }
    }

    // Compact surviving geometry.
    let mut remap = vec![usize::MAX; vcount];
    let mut out_pos = Vec::new();
    let mut out_norm = Vec::new();
    let mut out_col = Vec::new();
    let mut out_tris = Vec::new();

    for (ti, &[a, b, c]) in tris.iter().enumerate() {
        if !alive_tri[ti] {
            continue;
        }
        let mut out_tri = [0usize; 3];
        for (k, &vi) in [a, b, c].iter().enumerate() {
            if remap[vi] == usize::MAX {
                remap[vi] = out_pos.len();
                out_pos.push(positions[vi]);
                out_norm.push(normals[vi]);
                out_col.push(colors[vi]);
            }
            out_tri[k] = remap[vi];
        }
        out_tris.push(out_tri);
    }

    if out_tris.is_empty() {
        // Fallback: preserve first triangle to guarantee zero dropped geometry.
        let [a, b, c] = tris[0];
        out_pos = vec![positions[a], positions[b], positions[c]];
        out_norm = vec![normals[a], normals[b], normals[c]];
        out_col = vec![colors[a], colors[b], colors[c]];
        out_tris = vec![[0, 1, 2]];
    }

    (
        SimplifiedGroupMesh {
            positions: out_pos,
            normals: out_norm,
            colors: out_col,
            tris: out_tris,
        },
        max_disp,
    )
}

#[inline]
fn triangle_survives_cleanly(
    tri: [usize; 3],
    moved_vert: usize,
    new_pos: [f32; 3],
    positions: &[[f32; 3]],
    is_foliage: bool,
) -> bool {
    let pa = positions[tri[0]];
    let pb = positions[tri[1]];
    let pc = positions[tri[2]];
    let old_cross = cross3(sub3(pb, pa), sub3(pc, pa));

    let npa = if tri[0] == moved_vert { new_pos } else { pa };
    let npb = if tri[1] == moved_vert { new_pos } else { pb };
    let npc = if tri[2] == moved_vert { new_pos } else { pc };
    let new_cross = cross3(sub3(npb, npa), sub3(npc, npa));

    let new_l2 = len_sq3(new_cross);
    if new_l2 < 1e-18 {
        return false;
    }
    if is_foliage {
        return true;
    }
    let old_l2 = len_sq3(old_cross);
    if old_l2 < 1e-18 {
        return true;
    }
    let dot = dot3(old_cross, new_cross) / (old_l2.sqrt() * new_l2.sqrt());
    dot > 0.25
}

fn partition_simplified_into_clusters(
    mesh: &SimplifiedGroupMesh,
    level: usize,
    is_foliage: bool,
    child_error: f32,
    child_group: usize,
) -> Vec<(Cluster, ExactClusterData)> {
    if mesh.tris.len() <= MAX_CLUSTER_TRIS && mesh.positions.len() <= MAX_CLUSTER_VERTS {
        let tris_u8: Vec<[u8; 3]> = mesh
            .tris
            .iter()
            .map(|&[a, b, c]| [a as u8, b as u8, c as u8])
            .collect();
        let mut c = Cluster::from_local_data(
            0,
            level,
            &mesh.positions,
            &mesh.normals,
            mesh.colors.clone(),
            tris_u8.clone(),
            Vec::new(),
            is_foliage,
            None,
        );
        c.child_error = child_error;
        c.child_group = Some(child_group);
        let exact = ExactClusterData {
            positions: mesh.positions.clone(),
            normals: mesh.normals.clone(),
            colors: mesh.colors.clone(),
            tris: tris_u8,
        };
        return vec![(c, exact)];
    }

    // Morton-sort triangles and pack into <=128-tri / <=128-vert clusters.
    let (min, max) = compute_aabb(&mesh.positions);
    let extent = [
        (max[0] - min[0]).max(0.0),
        (max[1] - min[1]).max(0.0),
        (max[2] - min[2]).max(0.0),
    ];
    let scale_inv = compute_scale_inv(extent);

    let mut keys: Vec<(u32, usize)> = mesh
        .tris
        .iter()
        .enumerate()
        .map(|(ti, &[a, b, c])| {
            let cen = scale3(
                add3(add3(mesh.positions[a], mesh.positions[b]), mesh.positions[c]),
                1.0 / 3.0,
            );
            (morton_code_3d(cen, min, scale_inv), ti)
        })
        .collect();
    keys.sort_unstable();

    let mut stamp = vec![0u32; mesh.positions.len()];
    let mut local_map = vec![0u8; mesh.positions.len()];
    let mut cur_stamp = 1u32;

    let mut lpos = Vec::with_capacity(MAX_CLUSTER_VERTS);
    let mut lnorm = Vec::with_capacity(MAX_CLUSTER_VERTS);
    let mut lcol = Vec::with_capacity(MAX_CLUSTER_VERTS);
    let mut ltris = Vec::with_capacity(MAX_CLUSTER_TRIS);
    let mut out = Vec::new();

    let flush = |out: &mut Vec<(Cluster, ExactClusterData)>,
                 lpos: &mut Vec<[f32; 3]>,
                 lnorm: &mut Vec<[f32; 3]>,
                 lcol: &mut Vec<[f32; 3]>,
                 ltris: &mut Vec<[u8; 3]>| {
        if ltris.is_empty() {
            return;
        }
        let mut c = Cluster::from_local_data(
            0,
            level,
            lpos,
            lnorm,
            std::mem::take(lcol),
            std::mem::take(ltris),
            Vec::new(),
            is_foliage,
            None,
        );
        c.child_error = child_error;
        c.child_group = Some(child_group);
        let exact = ExactClusterData {
            positions: std::mem::take(lpos),
            normals: std::mem::take(lnorm),
            colors: c.colors.clone(),
            tris: c.tris.clone(),
        };
        out.push((c, exact));
    };

    for &(_, ti) in &keys {
        let tri = mesh.tris[ti];
        let mut new_v = 0usize;
        for i in 0..3 {
            let vi = tri[i];
            if !(0..i).any(|j| tri[j] == vi) && stamp[vi] != cur_stamp {
                new_v += 1;
            }
        }
        if ltris.len() + 1 > MAX_CLUSTER_TRIS || lpos.len() + new_v > MAX_CLUSTER_VERTS {
            flush(&mut out, &mut lpos, &mut lnorm, &mut lcol, &mut ltris);
            cur_stamp += 1;
        }
        let mut ltri = [0u8; 3];
        for i in 0..3 {
            let vi = tri[i];
            if stamp[vi] != cur_stamp {
                stamp[vi] = cur_stamp;
                local_map[vi] = lpos.len() as u8;
                lpos.push(mesh.positions[vi]);
                lnorm.push(mesh.normals[vi]);
                lcol.push(mesh.colors[vi]);
            }
            ltri[i] = local_map[vi];
        }
        ltris.push(ltri);
    }
    flush(&mut out, &mut lpos, &mut lnorm, &mut lcol, &mut ltris);
    out
}

/// Refits a parent cluster's bounding sphere from its child group sphere.
pub(crate) fn refit_parent_cluster_bounds(
    cluster: &mut Cluster,
    group_sphere: ([f32; 3], f32),
) {
    let (c, r) = merge_bounding_spheres(&[
        (cluster.sphere_center, cluster.sphere_radius),
        group_sphere,
    ]);
    cluster.sphere_center = c;
    cluster.sphere_radius = r;
}
