// Adaptive Geometry AG-7 / AG-8: Zero-Readback Instanced GPU DAG Cut + Atomic Compaction + Two-Pass HZB Disocclusion.
//
// `indirect_args` layout (32 u32s = 128 bytes):
//   [0..4]   (byte   0): large tris indirect dispatch   (wx, 1, 1, count)
//   [4..8]   (byte  16): large voxels indirect dispatch (wx, 1, 1, count)
//   [8..12]  (byte  32): pass 1 tris indirect dispatch  (wx, wy, 1, count)
//   [12..16] (byte  48): pass 1 voxels dispatch         (wx, wy, 1, count)
//   [16..20] (byte  64): pass 1 occluded clusters       (wx, wy, 1, count)
//   [20..24] (byte  80): pass 2 tris indirect dispatch  (wx, wy, 1, count)
//   [24..28] (byte  96): pass 2 voxels dispatch         (wx, wy, 1, count)
//   [28]: pass2_tri_base
//   [29]: pass2_voxel_base
//   [30]: gpu_tri_cap
//   [31]: gpu_voxel_cap

struct DagCutUniforms {
    view_proj: mat4x4<f32>,
    frustum_planes: array<vec4<f32>, 6>,
    cam_eye_proj_scale: vec4<f32>, // xyz = eye, w = proj_scale
    cut_params: vec4<f32>,         // x = target_err_px, y = sw_threshold_px, z = voxel_crossover_px, w = subpixel_cull_px
    depth_params: vec4<f32>,       // x = current_near_z, y = current_far_z, z = prev_near_z, w = occ_cap_bits
    screen_and_flags: vec4<u32>,   // x = width, y = height, z = cluster_count, w = flags (bit0=frustum, bit1=backface, bit2=prev_hiz, bit3=two_pass)
    mip_info_hdr: vec4<u32>,       // x = prev_mip_count, y = curr_mip_count, z = occluded_cap, w = instance_count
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

struct GpuInstance {
    model: mat4x4<f32>,
    inv_model: mat4x4<f32>,
    sphere_center_scale: vec4<f32>, // xyz = world sphere center, w = uniform_scale
    mesh_range: vec4<u32>,          // [cluster_offset, cluster_count, voxel_offset, instance_flags]
    tint_and_radius: vec4<f32>,     // xyz = color_tint, w = world_bounds_radius
};

// 8 storage buffers total (respects wgpu::Limits::default().max_storage_buffers_per_shader_stage == 8)
@group(0) @binding(0) var<uniform> dcu: DagCutUniforms;
@group(0) @binding(1) var<storage, read> clusters: array<GpuCluster>;
@group(0) @binding(2) var<storage, read> dag_meta: array<GpuDagClusterMeta>;
@group(0) @binding(3) var<storage, read> hiz_pyramid: array<u32>;
@group(0) @binding(4) var<storage, read_write> active_items: array<vec2<u32>>;
@group(0) @binding(5) var<storage, read_write> occluded_clusters: array<vec2<u32>>;
@group(0) @binding(6) var<storage, read_write> indirect_args: array<atomic<u32>>;
@group(0) @binding(7) var<storage, read_write> out_stats: array<atomic<u32>>;
@group(0) @binding(8) var<storage, read> instances: array<GpuInstance>;

fn project_error_px(err_world: f32, sphere_center_world: vec3<f32>, sphere_radius_world: f32) -> f32 {
    let dist_surf = max(length(sphere_center_world - dcu.cam_eye_proj_scale.xyz) - sphere_radius_world, 0.1);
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

fn test_cluster_hiz_occluded(
    inst: GpuInstance,
    cl: GpuCluster,
    near_z_encode: f32,
    mip_count: u32,
) -> bool {
    if (mip_count == 0u) {
        return false;
    }
    let width = dcu.screen_and_flags.x;
    let height = dcu.screen_and_flags.y;
    let wf = f32(width);
    let hf = f32(height);
    let near_proj = max(min(dcu.depth_params.x, near_z_encode), 0.05);

    var min_sx = 1e30;
    var max_sx = -1e30;
    var min_sy = 1e30;
    var max_sy = -1e30;
    var min_zw = 1e30;

    for (var ci = 0u; ci < 8u; ci = ci + 1u) {
        let fx = select(0.0, 1.0, (ci & 1u) != 0u);
        let fy = select(0.0, 1.0, (ci & 2u) != 0u);
        let fz = select(0.0, 1.0, (ci & 4u) != 0u);
        let local_p = cl.origin + vec3<f32>(fx, fy, fz) * cl.extent;
        let wp = (inst.model * vec4<f32>(local_p, 1.0)).xyz;
        let clip = dcu.view_proj * vec4<f32>(wp, 1.0);
        if (clip.w <= max(near_proj * 1.01, 0.05)) {
            return false;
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

    if (max_sx < 0.0 || min_sx >= wf || max_sy < 0.0 || min_sy >= hf) {
        return false;
    }

    let px0 = u32(clamp(floor(min_sx), 0.0, wf - 1.0));
    let px1 = u32(clamp(floor(max_sx), 0.0, wf - 1.0));
    let py0 = u32(clamp(floor(min_sy), 0.0, hf - 1.0));
    let py1 = u32(clamp(floor(max_sy), 0.0, hf - 1.0));

    let mips = min(mip_count, 16u);
    var chosen_mip = 0u;
    for (var m = 0u; m < mips; m = m + 1u) {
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

    let obj_depth = bitcast<u32>(near_z_encode / max(min_zw * 0.998, near_z_encode));
    return min_occ > 0u && obj_depth < min_occ;
}

fn emit_cluster_items(
    inst_id: u32,
    inst: GpuInstance,
    cid: u32,
    cl: GpuCluster,
    dm: GpuDagClusterMeta,
    is_pass2: bool,
) {
    let s = inst.sphere_center_scale.w;
    let sc_world = (inst.model * vec4<f32>(cl.sphere_center, 1.0)).xyz;
    let sr_world = cl.sphere_radius * s;
    let dist_center = max(length(sc_world - dcu.cam_eye_proj_scale.xyz), 0.1);
    let proj_scale = dcu.cam_eye_proj_scale.w;
    let cluster_px = (2.0 * sr_world * proj_scale) / dist_center;
    let tri_count = max(f32(cl.tri_count), 1.0);
    let avg_tri_px = (2.0 * sr_world / sqrt(tri_count)) * proj_scale / dist_center;

    let is_foliage = (dm.dag_flags & 4u) != 0u;
    let has_voxel = (dm.dag_flags & 8u) != 0u;
    let vox_cross = dcu.cut_params.z;
    let use_voxel = has_voxel
        && (avg_tri_px <= vox_cross
            || (is_foliage && avg_tri_px <= vox_cross * 1.5)
            || cluster_px <= vox_cross * 4.0);

    let tri_cap = atomicLoad(&indirect_args[30]);
    let vox_cap = atomicLoad(&indirect_args[31]);

    if (use_voxel) {
        if (is_pass2) {
            let base = atomicLoad(&indirect_args[29]);
            let rel = atomicAdd(&indirect_args[27], 1u);
            if (base + rel < vox_cap) {
                active_items[tri_cap + base + rel] = vec2<u32>(inst_id, dm.voxel_brick_idx);
            }
        } else {
            let slot = atomicAdd(&indirect_args[15], 1u);
            if (slot < vox_cap) {
                active_items[tri_cap + slot] = vec2<u32>(inst_id, dm.voxel_brick_idx);
            }
        }
        atomicAdd(&out_stats[2], 1u);
    } else {
        if (is_pass2) {
            let base = atomicLoad(&indirect_args[28]);
            let rel = atomicAdd(&indirect_args[23], cl.tri_count);
            let abs_base = base + rel;
            let write_cnt = select(0u, min(cl.tri_count, tri_cap - abs_base), abs_base < tri_cap);
            for (var ti = 0u; ti < write_cnt; ti = ti + 1u) {
                active_items[abs_base + ti] = vec2<u32>(inst_id, (cid << 8u) | ti);
            }
        } else {
            let tbase = atomicAdd(&indirect_args[11], cl.tri_count);
            let write_cnt = select(0u, min(cl.tri_count, tri_cap - tbase), tbase < tri_cap);
            for (var ti = 0u; ti < write_cnt; ti = ti + 1u) {
                active_items[tbase + ti] = vec2<u32>(inst_id, (cid << 8u) | ti);
            }
        }
        if (avg_tri_px <= dcu.cut_params.y) {
            atomicAdd(&out_stats[1], 1u);
        } else {
            atomicAdd(&out_stats[0], 1u);
        }
    }
}

fn store_dispatch_1d(base_u32: u32, raw_count: u32, max_cap: u32) -> u32 {
    let clamped = min(raw_count, max_cap);
    atomicStore(&indirect_args[base_u32 + 3u], clamped);
    let wgs = (clamped + 63u) / 64u;
    if (wgs == 0u) {
        atomicStore(&indirect_args[base_u32 + 0u], 0u);
        atomicStore(&indirect_args[base_u32 + 1u], 1u);
        atomicStore(&indirect_args[base_u32 + 2u], 1u);
    } else if (wgs <= 32768u) {
        atomicStore(&indirect_args[base_u32 + 0u], wgs);
        atomicStore(&indirect_args[base_u32 + 1u], 1u);
        atomicStore(&indirect_args[base_u32 + 2u], 1u);
    } else {
        atomicStore(&indirect_args[base_u32 + 0u], 32768u);
        atomicStore(&indirect_args[base_u32 + 1u], (wgs + 32767u) / 32768u);
        atomicStore(&indirect_args[base_u32 + 2u], 1u);
    }
    return clamped;
}

@compute @workgroup_size(64, 1, 1)
fn dag_cut_compact_pass1(
    @builtin(global_invocation_id) gid: vec3<u32>,
    @builtin(num_workgroups) nwg: vec3<u32>,
) {
    let inst_count = dcu.mip_info_hdr.w;
    if (inst_count == 0u) {
        return;
    }

    var inst_id: u32 = 0u;
    var cid: u32 = 0u;
    if (inst_count == 1u) {
        let local_cid = gid.y * (nwg.x * 64u) + gid.x;
        let inst0 = instances[0u];
        if (local_cid >= inst0.mesh_range.y) {
            return;
        }
        inst_id = 0u;
        cid = inst0.mesh_range.x + local_cid;
    } else {
        inst_id = gid.y;
        let local_cid = gid.x;
        if (inst_id >= inst_count) {
            return;
        }
        let range = instances[inst_id].mesh_range;
        if (local_cid >= range.y) {
            return;
        }
        cid = range.x + local_cid;
    }

    let inst = instances[inst_id];
    let s = inst.sphere_center_scale.w;
    let dm = dag_meta[cid];
    let target_err = dcu.cut_params.x;
    let has_child = (dm.dag_flags & 1u) != 0u;
    let has_parent = (dm.dag_flags & 2u) != 0u;

    let child_c = (inst.model * vec4<f32>(dm.child_sphere_center, 1.0)).xyz;
    let child_r = dm.child_sphere_radius * s;
    let child_err = dm.child_error * s;

    let parent_c = (inst.model * vec4<f32>(dm.parent_sphere_center, 1.0)).xyz;
    let parent_r = dm.parent_sphere_radius * s;
    let parent_err = dm.parent_error * s;

    let child_ok = !has_child
        || project_error_px(child_err, child_c, child_r) <= target_err;
    let parent_split = !has_parent
        || project_error_px(parent_err, parent_c, parent_r) > target_err;

    if (!(child_ok && parent_split)) {
        return;
    }

    atomicAdd(&out_stats[7], 1u);
    let cl = clusters[cid];
    let sc_world = (inst.model * vec4<f32>(cl.sphere_center, 1.0)).xyz;
    let sr_world = cl.sphere_radius * s;

    let enable_frustum = (dcu.screen_and_flags.w & 1u) != 0u;
    if (enable_frustum) {
        for (var p = 0u; p < 6u; p = p + 1u) {
            let pl = dcu.frustum_planes[p];
            if (dot(pl.xyz, sc_world) + pl.w < -sr_world) {
                atomicAdd(&out_stats[3], 1u);
                return;
            }
        }
    }

    let enable_backface = (dcu.screen_and_flags.w & 2u) != 0u;
    let cone_w = (inst.model * vec4<f32>(dm.cone_axis, 0.0)).xyz;
    let cone_len2 = dot(cone_w, cone_w);
    let cone_axis_world = select(
        vec3<f32>(0.0, 1.0, 0.0),
        cone_w * inverseSqrt(cone_len2),
        cone_len2 > 1e-24
    );
    if (enable_backface
        && is_cone_backfacing(
            dcu.cam_eye_proj_scale.xyz,
            sc_world,
            sr_world,
            cone_axis_world,
            dm.cone_cos_half_angle,
        )
    ) {
        atomicAdd(&out_stats[4], 1u);
        return;
    }

    let dist_center = max(length(sc_world - dcu.cam_eye_proj_scale.xyz), 0.1);
    let cluster_px = (2.0 * sr_world * dcu.cam_eye_proj_scale.w) / dist_center;
    if (cluster_px < dcu.cut_params.w) {
        atomicAdd(&out_stats[5], 1u);
        return;
    }

    let enable_prev_hiz = (dcu.screen_and_flags.w & 4u) != 0u;
    if (enable_prev_hiz && test_cluster_hiz_occluded(inst, cl, dcu.depth_params.z, dcu.mip_info_hdr.x)) {
        let occ_cap = dcu.mip_info_hdr.z;
        let slot = atomicAdd(&indirect_args[19], 1u);
        if (slot < occ_cap) {
            occluded_clusters[slot] = vec2<u32>(inst_id, cid);
        }
        atomicAdd(&out_stats[6], 1u);
        return;
    }

    emit_cluster_items(inst_id, inst, cid, cl, dm, false);
}

@compute @workgroup_size(1, 1, 1)
fn build_indirect_pass1() {
    let tri_cap = atomicLoad(&indirect_args[30]);
    let vox_cap = atomicLoad(&indirect_args[31]);
    let occ_cap = dcu.mip_info_hdr.z;

    let tri1 = store_dispatch_1d(8u, atomicLoad(&indirect_args[11]), tri_cap);
    let vox1 = store_dispatch_1d(12u, atomicLoad(&indirect_args[15]), vox_cap);
    let _occ = store_dispatch_1d(16u, atomicLoad(&indirect_args[19]), occ_cap);

    atomicStore(&indirect_args[28], tri1);
    atomicStore(&indirect_args[29], vox1);
    atomicStore(&indirect_args[23], 0u);
    atomicStore(&indirect_args[27], 0u);
}

@compute @workgroup_size(64, 1, 1)
fn dag_cut_compact_pass2(
    @builtin(global_invocation_id) gid: vec3<u32>,
    @builtin(num_workgroups) nwg: vec3<u32>,
) {
    let idx = gid.y * (nwg.x * 64u) + gid.x;
    let occ_count = min(atomicLoad(&indirect_args[19]), dcu.mip_info_hdr.z);
    if (idx >= occ_count) {
        return;
    }

    let occ = occluded_clusters[idx];
    let inst_id = occ.x;
    let cid = occ.y;
    let inst = instances[inst_id];
    let cl = clusters[cid];
    if (test_cluster_hiz_occluded(inst, cl, dcu.depth_params.x, dcu.mip_info_hdr.y)) {
        return;
    }

    let dm = dag_meta[cid];
    atomicAdd(&out_stats[8], 1u);
    emit_cluster_items(inst_id, inst, cid, cl, dm, true);
}

@compute @workgroup_size(1, 1, 1)
fn build_indirect_pass2() {
    let tri_cap = atomicLoad(&indirect_args[30]);
    let vox_cap = atomicLoad(&indirect_args[31]);
    let base_tri = atomicLoad(&indirect_args[28]);
    let base_vox = atomicLoad(&indirect_args[29]);

    let rem_tri = select(0u, tri_cap - base_tri, base_tri < tri_cap);
    let rem_vox = select(0u, vox_cap - base_vox, base_vox < vox_cap);

    let _t2 = store_dispatch_1d(20u, atomicLoad(&indirect_args[23]), rem_tri);
    let _v2 = store_dispatch_1d(24u, atomicLoad(&indirect_args[27]), rem_vox);

    // Reset large-primitive indirect queues before Pass 2 rasterization.
    atomicStore(&indirect_args[0], 0u);
    atomicStore(&indirect_args[1], 1u);
    atomicStore(&indirect_args[2], 1u);
    atomicStore(&indirect_args[4], 0u);
    atomicStore(&indirect_args[5], 1u);
    atomicStore(&indirect_args[6], 1u);
}
