//! Bottom-up multi-level Cluster DAG, boundary-locked simplification, and continuous screen-space cut selection.

use crate::cluster::{
    Cluster, ClusterGroup, MAX_CLUSTER_TRIS, MAX_CLUSTER_VERTS, SourceMesh, clusterize_mesh,
    clusterize_mesh_chunked, debug_assert_cluster_valid, morton_code_3d,
};
use crate::quant::{
    FxHashMap, add3, compute_aabb, compute_scale_inv, cross3, dot3, is_cone_backfacing, len3,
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
        Self::build_layers(meshes, None)
    }

    /// Use one 16-bit position grid across a compact, static scene. Shared
    /// edges then decode identically even at cluster and layer boundaries.
    /// Prefer local grids for widely separated assets or mutable chunks.
    pub fn build_shared_grid(meshes: &[&SourceMesh]) -> Self {
        let mut lo = [f32::INFINITY; 3];
        let mut hi = [f32::NEG_INFINITY; 3];
        for p in meshes.iter().flat_map(|mesh| &mesh.positions) {
            for k in 0..3 {
                lo[k] = lo[k].min(p[k]);
                hi[k] = hi[k].max(p[k]);
            }
        }
        let extent = std::array::from_fn(|k| (hi[k] - lo[k]).max(0.));
        Self::build_layers(meshes, Some((lo, extent)))
    }

    fn build_layers(meshes: &[&SourceMesh], grid: Option<([f32; 3], [f32; 3])>) -> Self {
        let mut leaf_clusters = Vec::new();
        let mut source_tri_count = 0usize;
        for &mesh in meshes {
            source_tri_count += mesh.indices.len();
            for mut c in clusterize_mesh(mesh) {
                if let Some((origin, extent)) = grid {
                    let mut positions = Vec::with_capacity(c.verts_q.len());
                    let mut normals = Vec::with_capacity(c.verts_q.len());
                    for &v in &c.source_vert_indices {
                        positions.push(mesh.positions[v as usize]);
                        normals.push(mesh.normals.get(v as usize).copied().unwrap_or([0., 1., 0.]));
                    }
                    c.refit_in_frame(&positions, &normals, origin, extent);
                }
                c.id = leaf_clusters.len();
                leaf_clusters.push(c);
            }
        }
        Self::build_from_leaves(leaf_clusters, source_tri_count, grid)
    }

    /// Builds a chunk-aligned `ClusterDag` (`chunks_x x chunks_z`) for O(dirty chunks) refitting.
    pub(crate) fn build_chunked(mesh: &SourceMesh, chunks_x: u32, chunks_z: u32) -> Self {
        let leaf_clusters = clusterize_mesh_chunked(mesh, chunks_x, chunks_z);
        Self::build_from_leaves(leaf_clusters, mesh.indices.len(), None)
    }

    fn build_from_leaves(
        mut leaf_clusters: Vec<Cluster>,
        source_tri_count: usize,
        grid: Option<([f32; 3], [f32; 3])>,
    ) -> Self {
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
        let decode_leaf = |i: usize| {
            let c = &leaf_clusters[i];
            let n = c.verts_q.len();
            let mut pos = Vec::with_capacity(n);
            let mut norm = Vec::with_capacity(n);
            for vi in 0..n {
                pos.push(c.decode_vertex_pos(vi));
                norm.push(c.decode_vertex_normal(vi));
            }
            let brick = VoxelBrickLod::from_triangles_u8(
                &pos,
                &norm,
                &c.colors,
                &c.tris,
                c.is_foliage,
            );
            let exact = ExactClusterData {
                positions: pos,
                normals: norm,
                colors: c.colors.clone(),
                tris: c.tris.clone(),
            };
            (exact, brick)
        };
        let leaf_built = if leaf_clusters.len() >= 16 {
            threads::each(leaf_clusters.len(), decode_leaf)
        } else {
            (0..leaf_clusters.len()).map(decode_leaf).collect()
        };

        let mut level_0_ids = Vec::with_capacity(leaf_clusters.len());
        for (mut cluster, (exact, brick)) in leaf_clusters.drain(..).zip(leaf_built) {
            let cid = clusters.len();
            cluster.id = cid;
            cluster.level = 0;
            cluster.child_error = 0.0;
            let brick_idx = voxels.len();
            voxels.push(brick);
            cluster.voxel_brick_idx = Some(brick_idx);
            debug_assert_cluster_valid(&cluster);

            clusters.push(cluster);
            exact_data.push(exact);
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
            let est_verts: usize = planned_groups
                .iter()
                .flat_map(|(cids, _)| cids.iter())
                .map(|&cid| exact_data[cid].positions.len())
                .sum();
            let mut key_owner: FxHashMap<[i64; 3], usize> =
                FxHashMap::with_capacity_and_hasher(est_verts, Default::default());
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

            // Simplify each group in parallel and assemble level `cur_level + 1` deterministically.
            let base_gid = groups.len();
            let build_group = |local_gi: usize| {
                let (ref child_ids, is_foliage) = planned_groups[local_gi];
                let gid = base_gid + local_gi;
                let mut child_spheres = Vec::with_capacity(child_ids.len());
                for &cid in child_ids {
                    child_spheres.push((clusters[cid].sphere_center, clusters[cid].sphere_radius));
                }
                let (group_center, group_radius) = merge_bounding_spheres(&child_spheres);

                let (simp, geometric_step) = simplify_group_interior(
                    child_ids,
                    &exact_data,
                    &key_owner,
                    local_gi,
                    global_min,
                    key_scale,
                    group_radius,
                    is_foliage,
                );

                let orig_tris: usize = child_ids.iter().map(|&cid| clusters[cid].tris.len()).sum();
                let reduced = simp.tris.len() < orig_tris || child_ids.len() > 1;

                let max_child_err = child_ids
                    .iter()
                    .map(|&cid| clusters[cid].child_error)
                    .fold(0.0_f32, f32::max);
                let step = geometric_step.max(1e-4 * group_radius.max(1e-3));
                let group_parent_error = max_child_err + step;

                let parent_parts = partition_simplified_into_clusters(
                    &simp,
                    cur_level + 1,
                    is_foliage,
                    group_parent_error,
                    gid,
                );

                let mut built_parts = Vec::with_capacity(parent_parts.len());
                for (mut pcluster, pexact) in parent_parts {
                    if let Some((origin, extent)) = grid {
                        pcluster.refit_in_frame(&pexact.positions, &pexact.normals, origin, extent);
                    }
                    let (merged_c, merged_r) = merge_bounding_spheres(&[
                        (pcluster.sphere_center, pcluster.sphere_radius),
                        (group_center, group_radius),
                    ]);
                    pcluster.sphere_center = merged_c;
                    pcluster.sphere_radius = merged_r;
                    let brick = VoxelBrickLod::from_cluster(&pcluster);
                    built_parts.push((pcluster, pexact, brick));
                }
                (
                    gid,
                    group_center,
                    group_radius,
                    group_parent_error,
                    reduced,
                    built_parts,
                )
            };

            let built_groups = if planned_groups.len() >= 4 {
                threads::each(planned_groups.len(), build_group)
            } else {
                (0..planned_groups.len()).map(build_group).collect()
            };

            let mut any_tri_reduction = false;
            for (
                (child_ids, is_foliage),
                (gid, group_center, group_radius, group_parent_error, reduced, built_parts),
            ) in planned_groups.into_iter().zip(built_groups)
            {
                if reduced {
                    any_tri_reduction = true;
                }
                if group_parent_error > level_max_err {
                    level_max_err = group_parent_error;
                }

                // Assign group error back to child clusters and link parent_group.
                for &cid in &child_ids {
                    clusters[cid].parent_error = group_parent_error;
                    clusters[cid].parent_group = Some(gid);
                }

                let mut parent_cluster_ids = Vec::with_capacity(built_parts.len());
                for (mut pcluster, pexact, brick) in built_parts {
                    let pid = clusters.len();
                    pcluster.id = pid;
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

#[allow(clippy::too_many_arguments)]
fn simplify_group_interior(
    child_ids: &[usize],
    exact_data: &[ExactClusterData],
    key_owner: &FxHashMap<[i64; 3], usize>,
    local_gi: usize,
    global_min: [f32; 3],
    key_scale: f32,
    group_radius: f32,
    is_foliage: bool,
) -> (SimplifiedGroupMesh, f32) {
    // Weld vertices across child clusters by quantized position key.
    let est_verts: usize = child_ids.iter().map(|&cid| exact_data[cid].positions.len()).sum();
    let mut key_to_v: FxHashMap<[i64; 3], usize> =
        FxHashMap::with_capacity_and_hasher(est_verts, Default::default());
    let mut positions: Vec<[f32; 3]> = Vec::with_capacity(est_verts);
    let mut normals: Vec<[f32; 3]> = Vec::with_capacity(est_verts);
    let mut colors: Vec<[f32; 3]> = Vec::with_capacity(est_verts);
    let mut counts: Vec<f32> = Vec::with_capacity(est_verts);
    let mut is_locked: Vec<bool> = Vec::with_capacity(est_verts);
    let mut tris: Vec<[usize; 3]> = Vec::new();

    for &cid in child_ids {
        let d = &exact_data[cid];
        let mut local_to_merged = Vec::with_capacity(d.positions.len());
        for i in 0..d.positions.len() {
            let p = d.positions[i];
            let k = quant_key(p, global_min, key_scale);
            let mut locked = key_owner.get(&k).copied().is_some_and(|o| o != local_gi);
            let mut found_mv = key_to_v.get(&k).copied();
            if !locked || found_mv.is_none() {
                'neighbors: for dx in -1..=1 {
                    for dy in -1..=1 {
                        for dz in -1..=1 {
                            if dx == 0 && dy == 0 && dz == 0 {
                                continue;
                            }
                            let nk = [k[0] + dx, k[1] + dy, k[2] + dz];
                            if !locked && key_owner.get(&nk).copied().is_some_and(|o| o != local_gi) {
                                locked = true;
                            }
                            if found_mv.is_none()
                                && let Some(&mv) = key_to_v.get(&nk)
                            {
                                found_mv = Some(mv);
                            }
                            if locked && found_mv.is_some() {
                                break 'neighbors;
                            }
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
    let tris_u32: Vec<[u32; 3]> = tris
        .iter()
        .map(|&[a, b, c]| [a as u32, b as u32, c as u32])
        .collect();

    // Garland-Heckbert QEM simplification via meshopt with locked shared-boundary vertices.
    let mut simp_out = crate::optimize::simplify_qem_with_locks(
        &positions,
        &tris_u32,
        &is_locked,
        target_tris,
        0.35,
        false,
        is_foliage,
    );
    if simp_out.indices.is_empty() {
        simp_out = crate::optimize::simplify_qem_with_locks(
            &positions,
            &tris_u32,
            &is_locked,
            target_tris,
            1.0,
            false,
            false,
        );
    }

    let mut kept_tris: Vec<[usize; 3]> = if simp_out.indices.is_empty() {
        vec![tris[0]]
    } else {
        simp_out
            .indices
            .iter()
            .map(|&[a, b, c]| [a as usize, b as usize, c as usize])
            .collect()
    };

    // Ensure every locked boundary vertex remains referenced (zero boundary cracks) even if an
    // adjacent unlocked edge collapsed a corner triangle.
    let mut used = vec![false; vcount];
    for &[a, b, c] in &kept_tris {
        used[a] = true;
        used[b] = true;
        used[c] = true;
    }
    for (vi, &locked) in is_locked.iter().enumerate() {
        if locked
            && !used[vi]
            && let Some(&orig_tri) = tris.iter().find(|t| t.contains(&vi))
        {
            kept_tris.push(orig_tri);
            used[orig_tri[0]] = true;
            used[orig_tri[1]] = true;
            used[orig_tri[2]] = true;
        }
    }

    // Compact surviving vertices.
    let mut remap = vec![usize::MAX; vcount];
    let mut out_pos = Vec::new();
    let mut out_norm = Vec::new();
    let mut out_col = Vec::new();
    let mut out_tris = Vec::with_capacity(kept_tris.len());

    for [a, b, c] in kept_tris {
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

    let (bmin, bmax) = compute_aabb(&positions);
    let extent = (bmax[0] - bmin[0])
        .max(bmax[1] - bmin[1])
        .max(bmax[2] - bmin[2])
        .max(1e-4);
    let geometric_step = (simp_out.relative_error * extent).max(1e-4 * group_radius.max(1e-3));

    (
        SimplifiedGroupMesh {
            positions: out_pos,
            normals: out_norm,
            colors: out_col,
            tris: out_tris,
        },
        geometric_step,
    )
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

#[cfg(test)]
mod grid_tests {
    use super::*;

    #[test]
    fn shared_grid_keeps_duplicate_source_vertices_bit_identical() {
        let terrain = SourceMesh::terrain_grid(40, 40, 96., 9.);
        let dag = ClusterDag::build_shared_grid(&[&terrain]);
        assert!(dag.levels.len() > 1);
        let mut seen = std::collections::HashMap::new();
        let mut shared = 0;
        for c in &dag.clusters {
            assert_eq!(c.origin, dag.clusters[0].origin);
            assert_eq!(c.extent, dag.clusters[0].extent);
            for (i, &id) in c.source_vert_indices.iter().enumerate() {
                let bits = c.decode_vertex_pos(i).map(f32::to_bits);
                if let Some(previous) = seen.insert(id, bits) {
                    assert_eq!(previous, bits);
                    shared += 1;
                }
            }
        }
        assert!(shared > 0);
    }
}
