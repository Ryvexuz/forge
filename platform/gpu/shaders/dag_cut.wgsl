// Adaptive Geometry AG-6: Parallel Lock-Free GPU Cluster DAG Cut Selection.
//
// Each thread evaluates one cluster `cid in 0..cluster_count` in O(1) using Nanite's
// monotonic parent/child error predicate:
//   child_ok     = !has_child  || project_error_px(child_error,  child_sphere)  <= target_err_px
//   parent_split = !has_parent || project_error_px(parent_error, parent_sphere) >  target_err_px
// A cluster lies on the active LOD cut iff `child_ok && parent_split`.
// Surviving cut clusters undergo Frustum + Normal-Cone Backface + Subpixel + optional Hi-Z
// occlusion culling, then route to:
//   0 = culled / inactive
//   1 = HW triangle raster cluster
//   2 = SW triangle raster cluster
//   3 = 4x4x4 VoxelBrickLod far-field ray/splat representation

struct DagCutUniforms {
    view_proj: mat4x4<f32>,
    frustum_planes: array<vec4<f32>, 6>,
    cam_eye_proj_scale: vec4<f32>, // xyz = eye, w = proj_scale
    cut_params: vec4<f32>,         // x = target_err_px, y = sw_threshold_px, z = voxel_crossover_px, w = subpixel_cull_px
    depth_params: vec4<f32>,       // x = near_z, y = far_z, z = 0, w = 0
    screen_and_flags: vec4<u32>,   // x = width, y = height, z = cluster_count, w = flags (bit0=frustum, bit1=backface, bit2=hiz, bit3=two_pass)
    mip_info_hdr: vec4<u32>,       // x = mip_count, y = 0, z = 0, w = 0
    mip_table: array<vec4<u32>, 16>,
};

struct GpuCluster {
    origin: vec3<f32>,
    vert_offset: u32,
    extent: vec3<f32>,
    tri_offset: u32,
    sphere_center: vec3<f32>,
    sphere_radius: f32,
    tri_count: u32,
    vert_count: u32,
    level: u32,
    flags: u32,
};

struct GpuDagClusterMeta {
    child_sphere_center: vec3<f32>,
    child_sphere_radius: f32,
    parent_sphere_center: vec3<f32>,
    parent_sphere_radius: f32,
    cone_axis: vec3<f32>,
    cone_cos_half_angle: f32,
    child_error: f32,
    parent_error: f32,
    voxel_brick_idx: u32,
    dag_flags: u32, // bit0 = has_child, bit1 = has_parent, bit2 = is_foliage, bit3 = has_voxel
};

@group(0) @binding(0) var<uniform> dcu: DagCutUniforms;
@group(0) @binding(1) var<storage, read> clusters: array<GpuCluster>;
@group(0) @binding(2) var<storage, read> dag_meta: array<GpuDagClusterMeta>;
@group(0) @binding(3) var<storage, read> hiz_pyramid: array<u32>;
@group(0) @binding(4) var<storage, read_write> out_route: array<u32>;
@group(0) @binding(5) var<storage, read_write> out_stats: array<atomic<u32>>;

fn project_error_px(err_world: f32, sphere_center: vec3<f32>, sphere_radius: f32) -> f32 {
    let dist_surf = max(length(sphere_center - dcu.cam_eye_proj_scale.xyz) - sphere_radius, 0.1);
    return (err_world * dcu.cam_eye_proj_scale.w) / dist_surf;
}

fn is_cone_backfacing(
    eye: vec3<f32>,
    sphere_center: vec3<f32>,
    sphere_radius: f32,
    cone_axis: vec3<f32>,
    cone_cos_half_angle: f32,
) -> bool {
    if (cone_cos_half_angle <= 0.0) {
        return false;
    }
    let to_eye = eye - sphere_center;
    let dist_sq = dot(to_eye, to_eye);
    if (dist_sq <= sphere_radius * sphere_radius) {
        return false;
    }
    let dist = sqrt(dist_sq);
    let dir_to_eye = to_eye / dist;
    let sin_beta = min(sphere_radius / dist, 1.0);
    if (cone_cos_half_angle <= sin_beta) {
        return false;
    }
    let cos_beta = sqrt(max(1.0 - sin_beta * sin_beta, 0.0));
    let sin_alpha = sqrt(max(1.0 - cone_cos_half_angle * cone_cos_half_angle, 0.0));
    let sin_sum = sin_alpha * cos_beta + cone_cos_half_angle * sin_beta;
    return dot(cone_axis, dir_to_eye) < -sin_sum;
}

fn encode_obj_depth(z_view: f32) -> u32 {
    let near_z = dcu.depth_params.x;
    let far_z = dcu.depth_params.y;
    let two_pass = (dcu.screen_and_flags.w & 8u) != 0u;
    if (two_pass) {
        return bitcast<u32>(near_z / max(z_view, near_z));
    }
    let log_ratio = log2(max(far_z / near_z, 2.0));
    let z_clamped = clamp(z_view, near_z, far_z);
    let t = 1.0 - log2(z_clamped / near_z) / log_ratio;
    return u32(clamp(t * 8190.0 + 1.0, 1.0, 8191.0));
}

@compute @workgroup_size(64, 1, 1)
fn select_dag_cut(
    @builtin(global_invocation_id) gid: vec3<u32>,
    @builtin(num_workgroups) nwg: vec3<u32>,
) {
    let cid = gid.y * (nwg.x * 64u) + gid.x;
    if (cid >= dcu.screen_and_flags.z) {
        return;
    }

    let dm = dag_meta[cid];
    let target_err = dcu.cut_params.x;

    let has_child = (dm.dag_flags & 1u) != 0u;
    let has_parent = (dm.dag_flags & 2u) != 0u;
    let is_foliage = (dm.dag_flags & 4u) != 0u;
    let has_voxel = (dm.dag_flags & 8u) != 0u;

    let child_ok = !has_child
        || project_error_px(dm.child_error, dm.child_sphere_center, dm.child_sphere_radius) <= target_err;
    let parent_split = !has_parent
        || project_error_px(dm.parent_error, dm.parent_sphere_center, dm.parent_sphere_radius) > target_err;

    if (!(child_ok && parent_split)) {
        out_route[cid] = 0u;
        return;
    }

    atomicAdd(&out_stats[7], 1u);

    let cl = clusters[cid];

    // 1. Frustum cull on 5/6 planes.
    let enable_frustum = (dcu.screen_and_flags.w & 1u) != 0u;
    if (enable_frustum) {
        for (var p = 0u; p < 6u; p = p + 1u) {
            let pl = dcu.frustum_planes[p];
            if (dot(pl.xyz, cl.sphere_center) + pl.w < -cl.sphere_radius) {
                out_route[cid] = 0u;
                atomicAdd(&out_stats[3], 1u);
                return;
            }
        }
    }

    // 2. Normal-cone backface cull.
    let enable_backface = (dcu.screen_and_flags.w & 2u) != 0u;
    if (enable_backface
        && is_cone_backfacing(
            dcu.cam_eye_proj_scale.xyz,
            cl.sphere_center,
            cl.sphere_radius,
            dm.cone_axis,
            dm.cone_cos_half_angle,
        )
    ) {
        out_route[cid] = 0u;
        atomicAdd(&out_stats[4], 1u);
        return;
    }

    // 3. Projected screen size & subpixel cull.
    let dist_center = max(length(cl.sphere_center - dcu.cam_eye_proj_scale.xyz), 0.1);
    let proj_scale = dcu.cam_eye_proj_scale.w;
    let cluster_px = (2.0 * cl.sphere_radius * proj_scale) / dist_center;
    let tri_count = max(f32(cl.tri_count), 1.0);
    let avg_tri_px = (2.0 * cl.sphere_radius / sqrt(tri_count)) * proj_scale / dist_center;

    if (cluster_px < dcu.cut_params.w) {
        out_route[cid] = 0u;
        atomicAdd(&out_stats[5], 1u);
        return;
    }

    // 4. Optional Hi-Z conservative AABB occlusion check.
    let enable_hiz = (dcu.screen_and_flags.w & 4u) != 0u;
    if (enable_hiz && dcu.mip_info_hdr.x > 0u) {
        let width = dcu.screen_and_flags.x;
        let height = dcu.screen_and_flags.y;
        let wf = f32(width);
        let hf = f32(height);
        let near_z = dcu.depth_params.x;

        var min_sx = 1e30;
        var max_sx = -1e30;
        var min_sy = 1e30;
        var max_sy = -1e30;
        var min_zw = 1e30;
        var crosses_near = false;

        for (var ci = 0u; ci < 8u; ci = ci + 1u) {
            let fx = select(0.0, 1.0, (ci & 1u) != 0u);
            let fy = select(0.0, 1.0, (ci & 2u) != 0u);
            let fz = select(0.0, 1.0, (ci & 4u) != 0u);
            let wp = cl.origin + vec3<f32>(fx, fy, fz) * cl.extent;
            let clip = dcu.view_proj * vec4<f32>(wp, 1.0);
            if (clip.w <= max(near_z * 1.01, 0.05)) {
                crosses_near = true;
                break;
            }
            let inv_w = 1.0 / clip.w;
            let sx = (clip.x * inv_w * 0.5 + 0.5) * wf;
            let sy = (0.5 - clip.y * inv_w * 0.5) * hf;
            min_sx = min(min_sx, sx);
            max_sx = max(max_sx, sx);
            min_sy = min(min_sy, sy);
            max_sy = max(max_sy, sy);
            min_zw = min(min_zw, clip.w);
        }

        if (!crosses_near && !(max_sx < 0.0 || min_sx >= wf || max_sy < 0.0 || min_sy >= hf)) {
            let px0 = u32(clamp(floor(min_sx), 0.0, wf - 1.0));
            let px1 = u32(clamp(floor(max_sx), 0.0, wf - 1.0));
            let py0 = u32(clamp(floor(min_sy), 0.0, hf - 1.0));
            let py1 = u32(clamp(floor(max_sy), 0.0, hf - 1.0));

            let mip_count = min(dcu.mip_info_hdr.x, 16u);
            var chosen_mip = 0u;
            for (var m = 0u; m < mip_count; m = m + 1u) {
                let tx0 = px0 >> m;
                let tx1 = px1 >> m;
                let ty0 = py0 >> m;
                let ty1 = py1 >> m;
                chosen_mip = m;
                if ((tx1 - tx0) <= 1u && (ty1 - ty0) <= 1u) {
                    break;
                }
            }

            let mip_info = dcu.mip_table[chosen_mip];
            let mw = mip_info.x;
            let mh = mip_info.y;
            let moff = mip_info.z;

            let tx0 = min(px0 >> chosen_mip, mw - 1u);
            let tx1 = min(px1 >> chosen_mip, mw - 1u);
            let ty0 = min(py0 >> chosen_mip, mh - 1u);
            let ty1 = min(py1 >> chosen_mip, mh - 1u);

            let d00 = hiz_pyramid[moff + ty0 * mw + tx0];
            let d10 = hiz_pyramid[moff + ty0 * mw + tx1];
            let d01 = hiz_pyramid[moff + ty1 * mw + tx0];
            let d11 = hiz_pyramid[moff + ty1 * mw + tx1];
            let min_occ = min(min(d00, d10), min(d01, d11));

            let two_pass = (dcu.screen_and_flags.w & 8u) != 0u;
            let obj_depth = encode_obj_depth(min_zw * 0.998);
            let is_occluded = select(
                obj_depth + 1u < min_occ,
                obj_depth < min_occ,
                two_pass
            );
            if (min_occ > 0u && is_occluded) {
                out_route[cid] = 0u;
                atomicAdd(&out_stats[6], 1u);
                return;
            }
        }
    }

    // 5. Route surviving cut cluster to Voxel Brick vs SW vs HW.
    let vox_cross = dcu.cut_params.z;
    let use_voxel = has_voxel
        && (avg_tri_px <= vox_cross
            || (is_foliage && avg_tri_px <= vox_cross * 1.5)
            || cluster_px <= vox_cross * 4.0);

    if (use_voxel) {
        out_route[cid] = 3u;
        atomicAdd(&out_stats[2], 1u);
    } else if (avg_tri_px <= dcu.cut_params.y) {
        out_route[cid] = 2u;
        atomicAdd(&out_stats[1], 1u);
    } else {
        out_route[cid] = 1u;
        atomicAdd(&out_stats[0], 1u);
    }
}
