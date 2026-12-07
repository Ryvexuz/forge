// Adaptive Geometry AG-5: GPU Compute Frustum + Hierarchical-Z (Hi-Z) Occlusion Culling.
//
// Depth conventions match `visbuffer.wgsl` exactly:
// - Single-pass (`two_pass == 0`): vis_buffer stores `(depth_q << 19) | payload` where
//   `depth_q in 1..=8191` (higher = closer to camera) and `0` = empty sky.
// - Two-pass (`two_pass != 0`): vis_buffer stores IEEE-754 reverse-Z `near_z / z_view` bits
//   (higher = closer to camera) and `0` = empty sky.
//
// Conservative Hi-Z pyramid reduction stores `min(2x2 depths)` at each mip level:
// any screen texel block containing even one sky pixel reduces to `0u` and never culls;
// otherwise a cluster AABB whose nearest projected corner is strictly farther (`obj_depth < min_occ`)
// than all covered Hi-Z texels is provably occluded.

struct CullUniforms {
    view_proj: mat4x4<f32>,
    frustum_planes: array<vec4<f32>, 6>,
    depth_params: vec4<f32>,      // x = near_z, y = far_z, z = 0, w = 0
    screen_and_counts: vec4<u32>, // x = width, y = height, z = cluster_count, w = flags (bit0=hiz, bit1=two_pass)
    mip_dims: vec4<u32>,          // x = src_w, y = src_h, z = dst_w, w = dst_h
    mip_offsets: vec4<u32>,       // x = src_off, y = dst_off, z = mip_count, w = 0
    mip_table: array<vec4<u32>, 16>, // x = w, y = h, z = offset, w = 0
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

@group(0) @binding(0) var<uniform> cu: CullUniforms;
@group(0) @binding(1) var<storage, read> vis_depth_src: array<u32>;
@group(0) @binding(2) var<storage, read_write> hiz_pyramid: array<u32>;
@group(0) @binding(3) var<storage, read> clusters: array<GpuCluster>;
@group(0) @binding(4) var<storage, read> in_cluster_ids: array<u32>;
@group(0) @binding(5) var<storage, read_write> out_visibility: array<u32>;
@group(0) @binding(6) var<storage, read_write> cull_stats: array<atomic<u32>>;

fn encode_obj_depth(z_view: f32) -> u32 {
    let near_z = cu.depth_params.x;
    let far_z = cu.depth_params.y;
    let two_pass = (cu.screen_and_counts.w & 2u) != 0u;
    if (two_pass) {
        return bitcast<u32>(near_z / max(z_view, near_z));
    }
    let log_ratio = log2(max(far_z / near_z, 2.0));
    let z_clamped = clamp(z_view, near_z, far_z);
    let t = 1.0 - log2(z_clamped / near_z) / log_ratio;
    return u32(clamp(t * 8190.0 + 1.0, 1.0, 8191.0));
}

@compute @workgroup_size(16, 16, 1)
fn hiz_build_mip0(@builtin(global_invocation_id) gid: vec3<u32>) {
    let w = cu.mip_dims.x;
    let h = cu.mip_dims.y;
    if (gid.x >= w || gid.y >= h) {
        return;
    }
    let idx = gid.y * w + gid.x;
    let word = vis_depth_src[idx];
    let two_pass = (cu.screen_and_counts.w & 2u) != 0u;
    let depth_u32 = select(word >> 19u, word, two_pass);
    let dst_off = cu.mip_offsets.y;
    hiz_pyramid[dst_off + idx] = depth_u32;
}

@compute @workgroup_size(16, 16, 1)
fn hiz_downsample(@builtin(global_invocation_id) gid: vec3<u32>) {
    let src_w = cu.mip_dims.x;
    let src_h = cu.mip_dims.y;
    let dst_w = cu.mip_dims.z;
    let dst_h = cu.mip_dims.w;
    if (gid.x >= dst_w || gid.y >= dst_h) {
        return;
    }
    let src_off = cu.mip_offsets.x;
    let dst_off = cu.mip_offsets.y;

    let sx0 = min(gid.x * 2u, src_w - 1u);
    let sx1 = min(gid.x * 2u + 1u, src_w - 1u);
    let sy0 = min(gid.y * 2u, src_h - 1u);
    let sy1 = min(gid.y * 2u + 1u, src_h - 1u);

    let d00 = hiz_pyramid[src_off + sy0 * src_w + sx0];
    let d10 = hiz_pyramid[src_off + sy0 * src_w + sx1];
    let d01 = hiz_pyramid[src_off + sy1 * src_w + sx0];
    let d11 = hiz_pyramid[src_off + sy1 * src_w + sx1];

    hiz_pyramid[dst_off + gid.y * dst_w + gid.x] = min(min(d00, d10), min(d01, d11));
}

@compute @workgroup_size(64, 1, 1)
fn cull_clusters(
    @builtin(global_invocation_id) gid: vec3<u32>,
    @builtin(num_workgroups) nwg: vec3<u32>,
) {
    let idx = gid.y * (nwg.x * 64u) + gid.x;
    let count = cu.screen_and_counts.z;
    if (idx >= count) {
        return;
    }

    let cid = in_cluster_ids[idx];
    let cl = clusters[cid];

    // 1. Sphere vs 6 frustum planes.
    let sc = cl.sphere_center;
    let sr = cl.sphere_radius;
    for (var p = 0u; p < 6u; p = p + 1u) {
        let pl = cu.frustum_planes[p];
        if (dot(pl.xyz, sc) + pl.w < -sr) {
            out_visibility[idx] = 0u;
            atomicAdd(&cull_stats[1], 1u);
            return;
        }
    }

    // 2. Hierarchical-Z (Hi-Z) AABB occlusion check when enabled.
    let hiz_enabled = (cu.screen_and_counts.w & 1u) != 0u;
    if (hiz_enabled && cu.mip_offsets.z > 0u) {
        let width = cu.screen_and_counts.x;
        let height = cu.screen_and_counts.y;
        let wf = f32(width);
        let hf = f32(height);
        let near_z = cu.depth_params.x;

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
            let clip = cu.view_proj * vec4<f32>(wp, 1.0);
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

        if (!crosses_near) {
            // If all 8 AABB corners (with positive w) project off-screen, box is outside frustum.
            if (max_sx < 0.0 || min_sx >= wf || max_sy < 0.0 || min_sy >= hf) {
                out_visibility[idx] = 0u;
                atomicAdd(&cull_stats[1], 1u);
                return;
            }

            let px0 = u32(clamp(floor(min_sx), 0.0, wf - 1.0));
            let px1 = u32(clamp(floor(max_sx), 0.0, wf - 1.0));
            let py0 = u32(clamp(floor(min_sy), 0.0, hf - 1.0));
            let py1 = u32(clamp(floor(max_sy), 0.0, hf - 1.0));

            let mip_count = min(cu.mip_offsets.z, 16u);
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

            let mip_info = cu.mip_table[chosen_mip];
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

            let two_pass = (cu.screen_and_counts.w & 2u) != 0u;
            let safe_z = min_zw * 0.998;
            let obj_depth = encode_obj_depth(safe_z);

            // In single-pass 13-bit quantized log2 depth, add 1u conservative guard against
            // quantization ties at flush/tangent edges.
            let is_occluded = select(
                obj_depth + 1u < min_occ,
                obj_depth < min_occ,
                two_pass
            );

            if (min_occ > 0u && is_occluded) {
                out_visibility[idx] = 0u;
                atomicAdd(&cull_stats[2], 1u);
                return;
            }
        }
    }

    out_visibility[idx] = 1u;
    atomicAdd(&cull_stats[0], 1u);
}
