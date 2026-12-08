// Adaptive Geometry Visibility Buffer Compute Pipeline (WGSL core, 32-bit atomicMax).
//
// VisBuffer u32 packing (single-pass when active primitives fit 18-bit index):
//   [31..19] 13-bit quantized log2 depth in 1..=8191 (0 = empty background sky)
//   [18]     0 = triangle, 1 = voxel brick
//   [17..0]  if triangle: (tri_slot + 1) in 1..=262143
//            if voxel:    voxel_slot in 0..=262143
//
// Two-pass mode (sun_dir.w > 0.5):
//   vis_buffer[0..pixel_count]:              IEEE-754 reverse-Z `near_z / max(z_view, near_z)` bits
//   vis_buffer[pixel_count..2*pixel_count]:  (tri_slot + 1) or (0x80000000 | voxel_slot)

const PAYLOAD_BITS: u32 = 19u;
const PAYLOAD_MASK: u32 = 0x7FFFFu;
const VOXEL_FLAG: u32 = 0x40000u;
const INDEX_MASK: u32 = 0x3FFFFu;

const MAX_LARGE_TRIS: u32 = 16384u;
const MAX_LARGE_VOXELS: u32 = 8192u;
const LARGE_VOXEL_BASE_U32: u32 = MAX_LARGE_TRIS * 16u;

const MODE_SHADED: u32 = 0u;
const MODE_CLUSTER_IDS: u32 = 1u;
const MODE_VOXEL_BRICKS: u32 = 2u;
const MODE_GI_RADIANCE: u32 = 3u;

struct Uniforms {
    view_proj: mat4x4<f32>,
    cam_eye: vec4<f32>,        // xyz = eye, w = near
    cam_right: vec4<f32>,      // xyz = right, w = far
    cam_up: vec4<f32>,         // xyz = up, w = tan_half_v
    cam_forward: vec4<f32>,    // xyz = forward, w = tan_half_h
    gi_origin_cell: vec4<f32>, // xyz = origin, w = inv_cell_size
    gi_dims: vec4<u32>,        // nx, ny, nz, has_gi
    screen_params: vec4<u32>,  // width, height, debug_mode, enable_backface
    counts: vec4<u32>,         // active_tri_count, active_voxel_count, max_large_tris, max_large_voxels
    sun_dir: vec4<f32>,        // xyz = normalized sun direction, w = mode_flag (0.0 = single-pass, 1.0 = two-pass)
    albedo_params: vec4<f32>,  // x = blend [0..1], y = tex_w, z = tex_h, w = uv_scale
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

struct GpuVoxelBrick {
    center: vec3<f32>,
    half_extent: f32,
    mean_albedo: vec3<f32>,
    roughness: f32,
    mean_normal: vec3<f32>,
    flags: u32,
    occ_lo: u32,
    occ_hi: u32,
    aniso_0_3: u32,
    aniso_4_5: u32,
};

struct GpuInstance {
    model: mat4x4<f32>,
    inv_model: mat4x4<f32>,
    sphere_center_scale: vec4<f32>, // xyz = world sphere center, w = uniform_scale
    mesh_range: vec4<u32>,          // [cluster_offset, cluster_count, voxel_offset, instance_flags]
    tint_and_radius: vec4<f32>,     // xyz = color_tint, w = world_bounds_radius
};

struct DecodedVert {
    pos: vec3<f32>,
    norm: vec3<f32>,
    col: vec3<f32>,
};

// Group 0: Frame buffers (1 storage buffer)
@group(0) @binding(0) var<uniform> uniforms: Uniforms;
@group(0) @binding(1) var<storage, read_write> vis_buffer: array<atomic<u32>>;

// Group 1: Scene & active cut buffers (5 storage buffers)
@group(1) @binding(0) var<storage, read> clusters: array<GpuCluster>;
@group(1) @binding(1) var<storage, read> geom_data: array<u32>;
@group(1) @binding(2) var<storage, read> active_items: array<vec2<u32>>;
@group(1) @binding(3) var<storage, read> voxel_bricks: array<GpuVoxelBrick>;
@group(1) @binding(4) var<storage, read> instances: array<GpuInstance>;

// Group 2: Large primitive queue & indirect dispatch args (2 storage buffers)
@group(2) @binding(0) var<storage, read_write> large_queue: array<u32>;
@group(2) @binding(1) var<storage, read_write> indirect_args: array<atomic<u32>>;

// Group 3: Output RGBA8 pixels, GI irradiance & live RGBA8 albedo texture
@group(3) @binding(0) var<storage, read_write> out_pixels: array<u32>;
@group(3) @binding(1) var<storage, read> gi_irradiance: array<vec4<f32>>;
@group(3) @binding(2) var albedo_tex: texture_2d<f32>;

fn sample_albedo_tex(uv: vec2<f32>) -> vec3<f32> {
    let tw = max(uniforms.albedo_params.y, 1.0);
    let th = max(uniforms.albedo_params.z, 1.0);
    let fx = clamp(uv.x, 0.0, 1.0) * (tw - 1.0);
    let fy = clamp(uv.y, 0.0, 1.0) * (th - 1.0);
    let x0 = i32(floor(fx));
    let y0 = i32(floor(fy));
    let x1 = min(x0 + 1, i32(tw) - 1);
    let y1 = min(y0 + 1, i32(th) - 1);
    let tx = fx - f32(x0);
    let ty = fy - f32(y0);
    let c00 = textureLoad(albedo_tex, vec2<i32>(x0, y0), 0).xyz;
    let c10 = textureLoad(albedo_tex, vec2<i32>(x1, y0), 0).xyz;
    let c01 = textureLoad(albedo_tex, vec2<i32>(x0, y1), 0).xyz;
    let c11 = textureLoad(albedo_tex, vec2<i32>(x1, y1), 0).xyz;
    return mix(mix(c00, c10, tx), mix(c01, c11, tx), ty);
}

fn sign_not_zero(v: f32) -> f32 {
    return select(-1.0, 1.0, v >= 0.0);
}

fn decode_oct_normal(packed: u32) -> vec3<f32> {
    let qx = f32(packed & 0xFFFFu);
    let qy = f32((packed >> 16u) & 0xFFFFu);
    var ox = (qx / 65535.0) * 2.0 - 1.0;
    var oy = (qy / 65535.0) * 2.0 - 1.0;
    let oz = 1.0 - abs(ox) - abs(oy);
    if (oz < 0.0) {
        let old_x = ox;
        ox = (1.0 - abs(oy)) * sign_not_zero(old_x);
        oy = (1.0 - abs(old_x)) * sign_not_zero(oy);
    }
    let n = vec3<f32>(ox, oy, oz);
    let l2 = dot(n, n);
    if (l2 > 1e-24) {
        return n * inverseSqrt(l2);
    }
    return vec3<f32>(0.0, 1.0, 0.0);
}

fn decode_cluster_vert(cluster: GpuCluster, local_vi: u32) -> DecodedVert {
    let base = cluster.vert_offset + local_vi * 4u;
    let pos_xy = geom_data[base + 0u];
    let pos_z_pad = geom_data[base + 1u];
    let norm_oct = geom_data[base + 2u];
    let col_rgba = geom_data[base + 3u];

    let qx = f32(pos_xy & 0xFFFFu);
    let qy = f32((pos_xy >> 16u) & 0xFFFFu);
    let qz = f32(pos_z_pad & 0xFFFFu);
    let inv_65535 = 1.0 / 65535.0;
    let pos = cluster.origin + vec3<f32>(qx, qy, qz) * inv_65535 * cluster.extent;
    let norm = decode_oct_normal(norm_oct);
    let r = f32(col_rgba & 0xFFu) / 255.0;
    let g = f32((col_rgba >> 8u) & 0xFFu) / 255.0;
    let b = f32((col_rgba >> 16u) & 0xFFu) / 255.0;
    return DecodedVert(pos, norm, vec3<f32>(r, g, b));
}

fn encode_depth(z_view: f32) -> u32 {
    let near_z = uniforms.cam_eye.w;
    let far_z = uniforms.cam_right.w;
    let log_ratio = log2(max(far_z / near_z, 2.0));
    let z_clamped = clamp(z_view, near_z, far_z);
    let t = 1.0 - log2(z_clamped / near_z) / log_ratio;
    return u32(clamp(t * 8190.0 + 1.0, 1.0, 8191.0));
}

fn edge_fn(ax: f32, ay: f32, bx: f32, by: f32, px: f32, py: f32) -> f32 {
    return (px - ax) * (by - ay) - (py - ay) * (bx - ax);
}

fn write_vis_hit(px_idx: u32, z_view: f32, payload_19: u32, is_voxel: bool, slot_id: u32, stage: u32) {
    if (stage == 0u) {
        let depth_q = encode_depth(z_view);
        let vis_word = (depth_q << PAYLOAD_BITS) | payload_19;
        atomicMax(&vis_buffer[px_idx], vis_word);
    } else if (stage == 1u) {
        let depth_bits = bitcast<u32>(uniforms.cam_eye.w / max(z_view, uniforms.cam_eye.w));
        atomicMax(&vis_buffer[px_idx], depth_bits);
    } else {
        let depth_bits = bitcast<u32>(uniforms.cam_eye.w / max(z_view, uniforms.cam_eye.w));
        if (depth_bits == atomicLoad(&vis_buffer[px_idx])) {
            let pixel_count = uniforms.screen_params.x * uniforms.screen_params.y;
            let full_id = select(slot_id + 1u, 0x80000000u | slot_id, is_voxel);
            atomicStore(&vis_buffer[pixel_count + px_idx], full_id);
        }
    }
}

fn rasterize_screen_tri_inline(
    sx0: f32, sy0: f32, inv_w0: f32,
    sx1: f32, sy1: f32, inv_w1: f32,
    sx2: f32, sy2: f32, inv_w2: f32,
    tri_slot: u32,
    is_foliage: bool,
    stage: u32,
) {
    let width = uniforms.screen_params.x;
    let height = uniforms.screen_params.y;
    let enable_backface = uniforms.screen_params.w != 0u;

    let area_px = (sx1 - sx0) * (sy2 - sy0) - (sy1 - sy0) * (sx2 - sx0);
    if (enable_backface && !is_foliage) {
        if (area_px >= -1e-5) {
            return;
        }
    } else {
        if (abs(area_px) < 1e-5) {
            return;
        }
    }

    let min_xf = floor(min(sx0, min(sx1, sx2)));
    let max_xf = floor(max(sx0, max(sx1, sx2)));
    let min_yf = floor(min(sy0, min(sy1, sy2)));
    let max_yf = floor(max(sy0, max(sy1, sy2)));

    if (max_xf < 0.0 || max_yf < 0.0 || min_xf >= f32(width) || min_yf >= f32(height)) {
        return;
    }

    let min_x = u32(max(min_xf, 0.0));
    let max_x = u32(min(max_xf, f32(width - 1u)));
    let min_y = u32(max(min_yf, 0.0));
    let max_y = u32(min(max_yf, f32(height - 1u)));
    if (min_x > max_x || min_y > max_y) {
        return;
    }

    let bw = max_x - min_x + 1u;
    let bh = max_y - min_y + 1u;
    let bbox_area = bw * bh;

    if (bbox_area > 256u) {
        if (stage != 2u) {
            let slot = atomicAdd(&indirect_args[0], 1u);
            if (slot < uniforms.counts.z) {
                let base = slot * 16u;
                large_queue[base + 0u] = bitcast<u32>(sx0);
                large_queue[base + 1u] = bitcast<u32>(sy0);
                large_queue[base + 2u] = bitcast<u32>(inv_w0);
                large_queue[base + 3u] = tri_slot;
                large_queue[base + 4u] = bitcast<u32>(sx1);
                large_queue[base + 5u] = bitcast<u32>(sy1);
                large_queue[base + 6u] = bitcast<u32>(inv_w1);
                large_queue[base + 7u] = min_x;
                large_queue[base + 8u] = bitcast<u32>(sx2);
                large_queue[base + 9u] = bitcast<u32>(sy2);
                large_queue[base + 10u] = bitcast<u32>(inv_w2);
                large_queue[base + 11u] = min_y;
                large_queue[base + 12u] = bitcast<u32>(area_px);
                large_queue[base + 13u] = max_x;
                large_queue[base + 14u] = max_y;
                large_queue[base + 15u] = select(0u, 1u, is_foliage);
            }
        }
        return;
    }

    let sign_flip = select(-1.0, 1.0, area_px < 0.0);
    let abs_area = abs(area_px);
    let inv_area = 1.0 / abs_area;
    let eps = -1e-5 * abs_area;
    let payload = (tri_slot + 1u) & INDEX_MASK;

    for (var py = min_y; py <= max_y; py = py + 1u) {
        let fy = f32(py) + 0.5;
        let row_offset = py * width;
        for (var px = min_x; px <= max_x; px = px + 1u) {
            let fx = f32(px) + 0.5;
            let e0 = edge_fn(sx1, sy1, sx2, sy2, fx, fy) * sign_flip;
            let e1 = edge_fn(sx2, sy2, sx0, sy0, fx, fy) * sign_flip;
            let e2 = edge_fn(sx0, sy0, sx1, sy1, fx, fy) * sign_flip;
            if (e0 >= eps && e1 >= eps && e2 >= eps) {
                let b0 = max(e0, 0.0) * inv_area;
                let b1 = max(e1, 0.0) * inv_area;
                let b2 = max(e2, 0.0) * inv_area;
                let inv_w = b0 * inv_w0 + b1 * inv_w1 + b2 * inv_w2;
                let z_view = 1.0 / max(inv_w, 1e-5);
                write_vis_hit(row_offset + px, z_view, payload, false, tri_slot, stage);
            }
        }
    }
}

fn project_clip_and_rasterize(
    c0: vec4<f32>, c1: vec4<f32>, c2: vec4<f32>,
    tri_slot: u32,
    is_foliage: bool,
    stage: u32,
) {
    let wf = f32(uniforms.screen_params.x);
    let hf = f32(uniforms.screen_params.y);
    let inv_w0 = 1.0 / c0.w;
    let inv_w1 = 1.0 / c1.w;
    let inv_w2 = 1.0 / c2.w;

    let sx0 = (c0.x * inv_w0 * 0.5 + 0.5) * wf;
    let sy0 = (0.5 - c0.y * inv_w0 * 0.5) * hf;
    let sx1 = (c1.x * inv_w1 * 0.5 + 0.5) * wf;
    let sy1 = (0.5 - c1.y * inv_w1 * 0.5) * hf;
    let sx2 = (c2.x * inv_w2 * 0.5 + 0.5) * wf;
    let sy2 = (0.5 - c2.y * inv_w2 * 0.5) * hf;

    rasterize_screen_tri_inline(
        sx0, sy0, inv_w0,
        sx1, sy1, inv_w1,
        sx2, sy2, inv_w2,
        tri_slot,
        is_foliage,
        stage,
    );
}

@compute @workgroup_size(16, 16, 1)
fn clear_visbuffer(@builtin(global_invocation_id) gid: vec3<u32>) {
    let width = uniforms.screen_params.x;
    let height = uniforms.screen_params.y;
    if (gid.x == 0u && gid.y == 0u) {
        atomicStore(&indirect_args[0], 0u);
        atomicStore(&indirect_args[1], 1u);
        atomicStore(&indirect_args[2], 1u);
        atomicStore(&indirect_args[4], 0u);
        atomicStore(&indirect_args[5], 1u);
        atomicStore(&indirect_args[6], 1u);
    }
    if (gid.x >= width || gid.y >= height) {
        return;
    }
    let px_idx = gid.y * width + gid.x;
    atomicStore(&vis_buffer[px_idx], 0u);
    if (uniforms.sun_dir.w > 0.5) {
        atomicStore(&vis_buffer[width * height + px_idx], 0u);
    }
}

@compute @workgroup_size(1, 1, 1)
fn finalize_indirect() {
    let lt_cnt = atomicLoad(&indirect_args[0]);
    atomicStore(&indirect_args[0], min(lt_cnt, uniforms.counts.z));
    atomicStore(&indirect_args[1], 1u);
    atomicStore(&indirect_args[2], 1u);

    let lv_cnt = atomicLoad(&indirect_args[4]);
    atomicStore(&indirect_args[4], min(lv_cnt, uniforms.counts.w));
    atomicStore(&indirect_args[5], 1u);
    atomicStore(&indirect_args[6], 1u);
}

fn raster_tri_slot(tri_slot: u32, stage: u32) {
    let item = active_items[tri_slot];
    let inst_id = item.x;
    let packed_ref = item.y;
    let inst = instances[inst_id];
    let cluster_id = packed_ref >> 8u;
    let local_tri = packed_ref & 0xFFu;
    let cluster = clusters[cluster_id];
    let tri_pack = geom_data[cluster.tri_offset + local_tri];
    let i0 = tri_pack & 0xFFu;
    let i1 = (tri_pack >> 8u) & 0xFFu;
    let i2 = (tri_pack >> 16u) & 0xFFu;

    let v0 = decode_cluster_vert(cluster, i0);
    let v1 = decode_cluster_vert(cluster, i1);
    let v2 = decode_cluster_vert(cluster, i2);

    let w0 = (inst.model * vec4<f32>(v0.pos, 1.0)).xyz;
    let w1 = (inst.model * vec4<f32>(v1.pos, 1.0)).xyz;
    let w2 = (inst.model * vec4<f32>(v2.pos, 1.0)).xyz;

    let c0 = uniforms.view_proj * vec4<f32>(w0, 1.0);
    let c1 = uniforms.view_proj * vec4<f32>(w1, 1.0);
    let c2 = uniforms.view_proj * vec4<f32>(w2, 1.0);

    let near_z = uniforms.cam_eye.w;
    let in0 = c0.w >= near_z;
    let in1 = c1.w >= near_z;
    let in2 = c2.w >= near_z;

    if (!in0 && !in1 && !in2) {
        return;
    }

    let is_foliage = (cluster.flags & 1u) != 0u;
    if (in0 && in1 && in2) {
        project_clip_and_rasterize(c0, c1, c2, tri_slot, is_foliage, stage);
        return;
    }

    var poly_in: array<vec4<f32>, 3> = array<vec4<f32>, 3>(c0, c1, c2);
    var poly_out: array<vec4<f32>, 4>;
    var out_cnt: u32 = 0u;
    for (var i = 0u; i < 3u; i = i + 1u) {
        let a = poly_in[i];
        let b = poly_in[(i + 1u) % 3u];
        let a_in = a.w >= near_z;
        let b_in = b.w >= near_z;
        if (a_in) {
            poly_out[out_cnt] = a;
            out_cnt = out_cnt + 1u;
            if (!b_in) {
                let t = (near_z - a.w) / (b.w - a.w);
                var mid = mix(a, b, t);
                mid.w = near_z;
                poly_out[out_cnt] = mid;
                out_cnt = out_cnt + 1u;
            }
        } else if (b_in) {
            let t = (near_z - a.w) / (b.w - a.w);
            var mid = mix(a, b, t);
            mid.w = near_z;
            poly_out[out_cnt] = mid;
            out_cnt = out_cnt + 1u;
        }
    }

    if (out_cnt >= 3u) {
        project_clip_and_rasterize(poly_out[0], poly_out[1], poly_out[2], tri_slot, is_foliage, stage);
    }
    if (out_cnt == 4u) {
        project_clip_and_rasterize(poly_out[0], poly_out[2], poly_out[3], tri_slot, is_foliage, stage);
    }
}

fn raster_tris_small_stage(gid: vec3<u32>, nwg: vec3<u32>, stage: u32) {
    let tri_slot = gid.y * (nwg.x * 64u) + gid.x;
    if (tri_slot >= uniforms.counts.x) {
        return;
    }
    raster_tri_slot(tri_slot, stage);
}

@compute @workgroup_size(64, 1, 1)
fn raster_tris_small_gpu_pass1_depth(
    @builtin(global_invocation_id) gid: vec3<u32>,
    @builtin(num_workgroups) nwg: vec3<u32>,
) {
    let slot = gid.y * (nwg.x * 64u) + gid.x;
    if (slot >= atomicLoad(&indirect_args[11])) {
        return;
    }
    raster_tri_slot(slot, 1u);
}

@compute @workgroup_size(64, 1, 1)
fn raster_tris_small_gpu_pass1_id(
    @builtin(global_invocation_id) gid: vec3<u32>,
    @builtin(num_workgroups) nwg: vec3<u32>,
) {
    let slot = gid.y * (nwg.x * 64u) + gid.x;
    if (slot >= atomicLoad(&indirect_args[11])) {
        return;
    }
    raster_tri_slot(slot, 2u);
}

@compute @workgroup_size(64, 1, 1)
fn raster_tris_small_gpu_pass2_depth(
    @builtin(global_invocation_id) gid: vec3<u32>,
    @builtin(num_workgroups) nwg: vec3<u32>,
) {
    let slot = gid.y * (nwg.x * 64u) + gid.x;
    if (slot >= atomicLoad(&indirect_args[23])) {
        return;
    }
    let base = atomicLoad(&indirect_args[28]);
    raster_tri_slot(base + slot, 1u);
}

@compute @workgroup_size(64, 1, 1)
fn raster_tris_small_gpu_pass2_id(
    @builtin(global_invocation_id) gid: vec3<u32>,
    @builtin(num_workgroups) nwg: vec3<u32>,
) {
    let slot = gid.y * (nwg.x * 64u) + gid.x;
    if (slot >= atomicLoad(&indirect_args[23])) {
        return;
    }
    let base = atomicLoad(&indirect_args[28]);
    raster_tri_slot(base + slot, 2u);
}

@compute @workgroup_size(64, 1, 1)
fn raster_tris_small(
    @builtin(global_invocation_id) gid: vec3<u32>,
    @builtin(num_workgroups) nwg: vec3<u32>,
) {
    raster_tris_small_stage(gid, nwg, 0u);
}

@compute @workgroup_size(64, 1, 1)
fn raster_tris_small_depth(
    @builtin(global_invocation_id) gid: vec3<u32>,
    @builtin(num_workgroups) nwg: vec3<u32>,
) {
    raster_tris_small_stage(gid, nwg, 1u);
}

@compute @workgroup_size(64, 1, 1)
fn raster_tris_small_id(
    @builtin(global_invocation_id) gid: vec3<u32>,
    @builtin(num_workgroups) nwg: vec3<u32>,
) {
    raster_tris_small_stage(gid, nwg, 2u);
}

fn raster_tris_large_stage(wg_id: vec3<u32>, lid: u32, stage: u32) {
    let slot = wg_id.x;
    if (slot >= uniforms.counts.z) {
        return;
    }
    let base = slot * 16u;
    let sx0 = bitcast<f32>(large_queue[base + 0u]);
    let sy0 = bitcast<f32>(large_queue[base + 1u]);
    let inv_w0 = bitcast<f32>(large_queue[base + 2u]);
    let tri_slot = large_queue[base + 3u];
    let sx1 = bitcast<f32>(large_queue[base + 4u]);
    let sy1 = bitcast<f32>(large_queue[base + 5u]);
    let inv_w1 = bitcast<f32>(large_queue[base + 6u]);
    let min_x = large_queue[base + 7u];
    let sx2 = bitcast<f32>(large_queue[base + 8u]);
    let sy2 = bitcast<f32>(large_queue[base + 9u]);
    let inv_w2 = bitcast<f32>(large_queue[base + 10u]);
    let min_y = large_queue[base + 11u];
    let area_px = bitcast<f32>(large_queue[base + 12u]);
    let max_x = large_queue[base + 13u];
    let max_y = large_queue[base + 14u];

    let width = uniforms.screen_params.x;
    let bw = max_x - min_x + 1u;
    let bh = max_y - min_y + 1u;
    let total = bw * bh;

    let sign_flip = select(-1.0, 1.0, area_px < 0.0);
    let abs_area = abs(area_px);
    let inv_area = 1.0 / abs_area;
    let eps = -1e-5 * abs_area;
    let payload = (tri_slot + 1u) & INDEX_MASK;

    for (var idx = lid; idx < total; idx = idx + 64u) {
        let px = min_x + (idx % bw);
        let py = min_y + (idx / bw);
        let fx = f32(px) + 0.5;
        let fy = f32(py) + 0.5;
        let e0 = edge_fn(sx1, sy1, sx2, sy2, fx, fy) * sign_flip;
        let e1 = edge_fn(sx2, sy2, sx0, sy0, fx, fy) * sign_flip;
        let e2 = edge_fn(sx0, sy0, sx1, sy1, fx, fy) * sign_flip;
        if (e0 >= eps && e1 >= eps && e2 >= eps) {
            let b0 = max(e0, 0.0) * inv_area;
            let b1 = max(e1, 0.0) * inv_area;
            let b2 = max(e2, 0.0) * inv_area;
            let inv_w = b0 * inv_w0 + b1 * inv_w1 + b2 * inv_w2;
            let z_view = 1.0 / max(inv_w, 1e-5);
            write_vis_hit(py * width + px, z_view, payload, false, tri_slot, stage);
        }
    }
}

@compute @workgroup_size(64, 1, 1)
fn raster_tris_large(
    @builtin(workgroup_id) wg_id: vec3<u32>,
    @builtin(local_invocation_index) lid: u32,
) {
    raster_tris_large_stage(wg_id, lid, 0u);
}

@compute @workgroup_size(64, 1, 1)
fn raster_tris_large_depth(
    @builtin(workgroup_id) wg_id: vec3<u32>,
    @builtin(local_invocation_index) lid: u32,
) {
    raster_tris_large_stage(wg_id, lid, 1u);
}

@compute @workgroup_size(64, 1, 1)
fn raster_tris_large_id(
    @builtin(workgroup_id) wg_id: vec3<u32>,
    @builtin(local_invocation_index) lid: u32,
) {
    raster_tris_large_stage(wg_id, lid, 2u);
}

fn brick_cell_occupied(brick: GpuVoxelBrick, ix: i32, iy: i32, iz: i32) -> bool {
    let bit = u32(ix) + u32(iy) * 4u + u32(iz) * 16u;
    if (bit < 32u) {
        return (brick.occ_lo & (1u << bit)) != 0u;
    }
    return (brick.occ_hi & (1u << (bit - 32u))) != 0u;
}

fn ray_brick_dda(
    brick: GpuVoxelBrick,
    ray_origin: vec3<f32>,
    ray_dir: vec3<f32>,
    near_t: f32,
) -> f32 {
    let he = max(brick.half_extent, 1e-4);
    let bmin = brick.center - vec3<f32>(he);
    let bmax = brick.center + vec3<f32>(he);

    let safe_dir = vec3<f32>(
        select(ray_dir.x, 1e-7, abs(ray_dir.x) < 1e-7),
        select(ray_dir.y, 1e-7, abs(ray_dir.y) < 1e-7),
        select(ray_dir.z, 1e-7, abs(ray_dir.z) < 1e-7),
    );
    let inv_dir = 1.0 / safe_dir;
    let t0 = (bmin - ray_origin) * inv_dir;
    let t1 = (bmax - ray_origin) * inv_dir;
    let tmin_v = min(t0, t1);
    let tmax_v = max(t0, t1);
    let t_enter = max(max(tmin_v.x, max(tmin_v.y, tmin_v.z)), near_t);
    let t_exit = min(tmax_v.x, min(tmax_v.y, tmax_v.z));
    if (t_exit < t_enter) {
        return -1.0;
    }

    let csize = (2.0 * he) * 0.25;
    let p_start = ray_origin + ray_dir * (t_enter + 1e-4 * he);
    let g = clamp((p_start - bmin) / csize, vec3<f32>(0.0), vec3<f32>(3.999));
    var ix = i32(g.x);
    var iy = i32(g.y);
    var iz = i32(g.z);

    let step_x = select(-1, 1, ray_dir.x >= 0.0);
    let step_y = select(-1, 1, ray_dir.y >= 0.0);
    let step_z = select(-1, 1, ray_dir.z >= 0.0);

    let t_delta = abs(vec3<f32>(csize) * inv_dir);
    let next_x = bmin.x + f32(ix + select(0, 1, ray_dir.x >= 0.0)) * csize;
    let next_y = bmin.y + f32(iy + select(0, 1, ray_dir.y >= 0.0)) * csize;
    let next_z = bmin.z + f32(iz + select(0, 1, ray_dir.z >= 0.0)) * csize;

    var t_max = vec3<f32>(
        select(1e30, (next_x - ray_origin.x) * inv_dir.x, abs(ray_dir.x) >= 1e-7),
        select(1e30, (next_y - ray_origin.y) * inv_dir.y, abs(ray_dir.y) >= 1e-7),
        select(1e30, (next_z - ray_origin.z) * inv_dir.z, abs(ray_dir.z) >= 1e-7),
    );

    var t_cur = t_enter;
    for (var s = 0u; s < 14u; s = s + 1u) {
        if (ix < 0 || ix > 3 || iy < 0 || iy > 3 || iz < 0 || iz > 3) {
            break;
        }
        if (brick_cell_occupied(brick, ix, iy, iz)) {
            return t_cur;
        }
        if (t_max.x <= t_max.y && t_max.x <= t_max.z) {
            t_cur = t_max.x;
            t_max.x = t_max.x + t_delta.x;
            ix = ix + step_x;
        } else if (t_max.y <= t_max.z) {
            t_cur = t_max.y;
            t_max.y = t_max.y + t_delta.y;
            iy = iy + step_y;
        } else {
            t_cur = t_max.z;
            t_max.z = t_max.z + t_delta.z;
            iz = iz + step_z;
        }
        if (t_cur > t_exit) {
            break;
        }
    }
    return -1.0;
}

fn pixel_ray_dir(px: u32, py: u32) -> vec3<f32> {
    let wf = f32(uniforms.screen_params.x);
    let hf = f32(uniforms.screen_params.y);
    let ndc_x = ((f32(px) + 0.5) / wf) * 2.0 - 1.0;
    let ndc_y = 1.0 - ((f32(py) + 0.5) / hf) * 2.0;
    return normalize(
        uniforms.cam_forward.xyz
        + uniforms.cam_right.xyz * (ndc_x * uniforms.cam_forward.w)
        + uniforms.cam_up.xyz * (ndc_y * uniforms.cam_up.w)
    );
}

fn rasterize_voxel_pixel(
    inst: GpuInstance,
    brick: GpuVoxelBrick,
    voxel_slot: u32,
    px: u32,
    py: u32,
    is_tiny: bool,
    stage: u32,
) {
    let width = uniforms.screen_params.x;
    let ray_origin = uniforms.cam_eye.xyz;
    let ray_dir = pixel_ray_dir(px, py);

    let local_origin = (inst.inv_model * vec4<f32>(ray_origin, 1.0)).xyz;
    let local_dir_raw = (inst.inv_model * vec4<f32>(ray_dir, 0.0)).xyz;
    let dir_len = length(local_dir_raw);
    let local_dir = local_dir_raw / max(dir_len, 1e-7);

    let t_local = ray_brick_dda(brick, local_origin, local_dir, uniforms.cam_eye.w * dir_len);
    var has_hit = t_local > 0.0;
    var hit_pos = vec3<f32>(0.0);
    if (has_hit) {
        let local_hit = local_origin + local_dir * t_local;
        hit_pos = (inst.model * vec4<f32>(local_hit, 1.0)).xyz;
    } else if (is_tiny) {
        let world_center = (inst.model * vec4<f32>(brick.center, 1.0)).xyz;
        let c_clip = uniforms.view_proj * vec4<f32>(world_center, 1.0);
        if (c_clip.w >= uniforms.cam_eye.w) {
            let wf = f32(width);
            let hf = f32(uniforms.screen_params.y);
            let cx = u32(clamp(((c_clip.x / c_clip.w) * 0.5 + 0.5) * wf, 0.0, wf - 1.0));
            let cy = u32(clamp((0.5 - (c_clip.y / c_clip.w) * 0.5) * hf, 0.0, hf - 1.0));
            if (cx == px && cy == py) {
                hit_pos = world_center;
                has_hit = true;
            }
        }
    }
    if (has_hit) {
        let z_view = max(dot(hit_pos - ray_origin, uniforms.cam_forward.xyz), uniforms.cam_eye.w);
        let payload = VOXEL_FLAG | (voxel_slot & INDEX_MASK);
        write_vis_hit(py * width + px, z_view, payload, true, voxel_slot, stage);
    }
}

fn raster_voxel_slot(voxel_slot: u32, stage: u32) {
    let item = active_items[uniforms.counts.x + voxel_slot];
    let inst_id = item.x;
    let brick_idx = item.y;
    let inst = instances[inst_id];
    let brick = voxel_bricks[brick_idx];
    if (brick.occ_lo == 0u && brick.occ_hi == 0u) {
        return;
    }

    let he = max(brick.half_extent, 1e-4);
    let near_z = uniforms.cam_eye.w;
    var corners: array<vec4<f32>, 8>;
    var any_in = false;
    for (var k = 0u; k < 8u; k = k + 1u) {
        let sx = select(-he, he, (k & 1u) != 0u);
        let sy = select(-he, he, (k & 2u) != 0u);
        let sz = select(-he, he, (k & 4u) != 0u);
        let local_c = brick.center + vec3<f32>(sx, sy, sz);
        let wp = (inst.model * vec4<f32>(local_c, 1.0)).xyz;
        let cp = uniforms.view_proj * vec4<f32>(wp, 1.0);
        corners[k] = cp;
        if (cp.w >= near_z) {
            any_in = true;
        }
    }
    if (!any_in) {
        return;
    }

    let wf = f32(uniforms.screen_params.x);
    let hf = f32(uniforms.screen_params.y);
    var min_xf = 1e30;
    var max_xf = -1e30;
    var min_yf = 1e30;
    var max_yf = -1e30;

    for (var k = 0u; k < 8u; k = k + 1u) {
        let cp = corners[k];
        if (cp.w >= near_z) {
            let iw = 1.0 / cp.w;
            let px = (cp.x * iw * 0.5 + 0.5) * wf;
            let py = (0.5 - cp.y * iw * 0.5) * hf;
            min_xf = min(min_xf, px);
            max_xf = max(max_xf, px);
            min_yf = min(min_yf, py);
            max_yf = max(max_yf, py);
        }
    }

    let edge_a = array<u32, 12>(0u, 2u, 4u, 6u, 0u, 1u, 4u, 5u, 0u, 1u, 2u, 3u);
    let edge_b = array<u32, 12>(1u, 3u, 5u, 7u, 2u, 3u, 6u, 7u, 4u, 5u, 6u, 7u);
    for (var e = 0u; e < 12u; e = e + 1u) {
        let ca = corners[edge_a[e]];
        let cb = corners[edge_b[e]];
        let a_in = ca.w >= near_z;
        let b_in = cb.w >= near_z;
        if (a_in != b_in) {
            let t = (near_z - ca.w) / (cb.w - ca.w);
            let mid = mix(ca, cb, t);
            let iw = 1.0 / near_z;
            let px = (mid.x * iw * 0.5 + 0.5) * wf;
            let py = (0.5 - mid.y * iw * 0.5) * hf;
            min_xf = min(min_xf, px);
            max_xf = max(max_xf, px);
            min_yf = min(min_yf, py);
            max_yf = max(max_yf, py);
        }
    }

    let min_xf_i = floor(min_xf);
    let max_xf_i = floor(max_xf);
    let min_yf_i = floor(min_yf);
    let max_yf_i = floor(max_yf);
    if (max_xf_i < 0.0 || max_yf_i < 0.0 || min_xf_i >= wf || min_yf_i >= hf) {
        return;
    }

    let min_x = u32(max(min_xf_i, 0.0));
    let max_x = u32(min(max_xf_i, wf - 1.0));
    let min_y = u32(max(min_yf_i, 0.0));
    let max_y = u32(min(max_yf_i, hf - 1.0));
    if (min_x > max_x || min_y > max_y) {
        return;
    }

    let bw = max_x - min_x + 1u;
    let bh = max_y - min_y + 1u;
    let bbox_area = bw * bh;

    if (bbox_area > 256u) {
        if (stage != 2u) {
            let slot = atomicAdd(&indirect_args[4], 1u);
            if (slot < uniforms.counts.w) {
                let base = LARGE_VOXEL_BASE_U32 + slot * 5u;
                large_queue[base + 0u] = voxel_slot;
                large_queue[base + 1u] = min_x;
                large_queue[base + 2u] = min_y;
                large_queue[base + 3u] = max_x;
                large_queue[base + 4u] = max_y;
            }
        }
        return;
    }

    let is_tiny = (bw <= 2u && bh <= 2u);
    for (var py = min_y; py <= max_y; py = py + 1u) {
        for (var px = min_x; px <= max_x; px = px + 1u) {
            rasterize_voxel_pixel(inst, brick, voxel_slot, px, py, is_tiny, stage);
        }
    }
}

fn raster_voxels_stage(gid: vec3<u32>, nwg: vec3<u32>, stage: u32) {
    let voxel_slot = gid.y * (nwg.x * 64u) + gid.x;
    if (voxel_slot >= uniforms.counts.y) {
        return;
    }
    raster_voxel_slot(voxel_slot, stage);
}

@compute @workgroup_size(64, 1, 1)
fn raster_voxels_gpu_pass1_depth(
    @builtin(global_invocation_id) gid: vec3<u32>,
    @builtin(num_workgroups) nwg: vec3<u32>,
) {
    let slot = gid.y * (nwg.x * 64u) + gid.x;
    if (slot >= atomicLoad(&indirect_args[15])) {
        return;
    }
    raster_voxel_slot(slot, 1u);
}

@compute @workgroup_size(64, 1, 1)
fn raster_voxels_gpu_pass1_id(
    @builtin(global_invocation_id) gid: vec3<u32>,
    @builtin(num_workgroups) nwg: vec3<u32>,
) {
    let slot = gid.y * (nwg.x * 64u) + gid.x;
    if (slot >= atomicLoad(&indirect_args[15])) {
        return;
    }
    raster_voxel_slot(slot, 2u);
}

@compute @workgroup_size(64, 1, 1)
fn raster_voxels_gpu_pass2_depth(
    @builtin(global_invocation_id) gid: vec3<u32>,
    @builtin(num_workgroups) nwg: vec3<u32>,
) {
    let slot = gid.y * (nwg.x * 64u) + gid.x;
    if (slot >= atomicLoad(&indirect_args[27])) {
        return;
    }
    let base = atomicLoad(&indirect_args[29]);
    raster_voxel_slot(base + slot, 1u);
}

@compute @workgroup_size(64, 1, 1)
fn raster_voxels_gpu_pass2_id(
    @builtin(global_invocation_id) gid: vec3<u32>,
    @builtin(num_workgroups) nwg: vec3<u32>,
) {
    let slot = gid.y * (nwg.x * 64u) + gid.x;
    if (slot >= atomicLoad(&indirect_args[27])) {
        return;
    }
    let base = atomicLoad(&indirect_args[29]);
    raster_voxel_slot(base + slot, 2u);
}

@compute @workgroup_size(64, 1, 1)
fn raster_voxels(
    @builtin(global_invocation_id) gid: vec3<u32>,
    @builtin(num_workgroups) nwg: vec3<u32>,
) {
    raster_voxels_stage(gid, nwg, 0u);
}

@compute @workgroup_size(64, 1, 1)
fn raster_voxels_depth(
    @builtin(global_invocation_id) gid: vec3<u32>,
    @builtin(num_workgroups) nwg: vec3<u32>,
) {
    raster_voxels_stage(gid, nwg, 1u);
}

@compute @workgroup_size(64, 1, 1)
fn raster_voxels_id(
    @builtin(global_invocation_id) gid: vec3<u32>,
    @builtin(num_workgroups) nwg: vec3<u32>,
) {
    raster_voxels_stage(gid, nwg, 2u);
}

fn raster_voxels_large_stage(wg_id: vec3<u32>, lid: u32, stage: u32) {
    let slot = wg_id.x;
    if (slot >= uniforms.counts.w) {
        return;
    }
    let base = LARGE_VOXEL_BASE_U32 + slot * 5u;
    let voxel_slot = large_queue[base + 0u];
    let min_x = large_queue[base + 1u];
    let min_y = large_queue[base + 2u];
    let max_x = large_queue[base + 3u];
    let max_y = large_queue[base + 4u];

    let item = active_items[uniforms.counts.x + voxel_slot];
    let inst_id = item.x;
    let brick_idx = item.y;
    let inst = instances[inst_id];
    let brick = voxel_bricks[brick_idx];

    let bw = max_x - min_x + 1u;
    let bh = max_y - min_y + 1u;
    let total = bw * bh;

    for (var idx = lid; idx < total; idx = idx + 64u) {
        let px = min_x + (idx % bw);
        let py = min_y + (idx / bw);
        rasterize_voxel_pixel(inst, brick, voxel_slot, px, py, false, stage);
    }
}

@compute @workgroup_size(64, 1, 1)
fn raster_voxels_large(
    @builtin(workgroup_id) wg_id: vec3<u32>,
    @builtin(local_invocation_index) lid: u32,
) {
    raster_voxels_large_stage(wg_id, lid, 0u);
}

@compute @workgroup_size(64, 1, 1)
fn raster_voxels_large_depth(
    @builtin(workgroup_id) wg_id: vec3<u32>,
    @builtin(local_invocation_index) lid: u32,
) {
    raster_voxels_large_stage(wg_id, lid, 1u);
}

@compute @workgroup_size(64, 1, 1)
fn raster_voxels_large_id(
    @builtin(workgroup_id) wg_id: vec3<u32>,
    @builtin(local_invocation_index) lid: u32,
) {
    raster_voxels_large_stage(wg_id, lid, 2u);
}

fn sample_gi_irradiance(world_pos: vec3<f32>, normal: vec3<f32>) -> vec3<f32> {
    if (uniforms.gi_dims.w == 0u) {
        let sky_t = clamp(normal.y * 0.5 + 0.5, 0.0, 1.0);
        return mix(vec3<f32>(0.12, 0.14, 0.11), vec3<f32>(0.35, 0.48, 0.72), sky_t);
    }
    let nx = uniforms.gi_dims.x;
    let ny = uniforms.gi_dims.y;
    let nz = uniforms.gi_dims.z;
    let inv_cell = uniforms.gi_origin_cell.w;
    let cell_size = 1.0 / inv_cell;
    let p = world_pos + normal * (0.25 * cell_size);

    let gx = clamp((p.x - uniforms.gi_origin_cell.x) * inv_cell - 0.5, 0.0, f32(nx - 1u));
    let gy = clamp((p.y - uniforms.gi_origin_cell.y) * inv_cell - 0.5, 0.0, f32(ny - 1u));
    let gz = clamp((p.z - uniforms.gi_origin_cell.z) * inv_cell - 0.5, 0.0, f32(nz - 1u));

    let x0 = u32(floor(gx));
    let y0 = u32(floor(gy));
    let z0 = u32(floor(gz));
    let x1 = min(x0 + 1u, nx - 1u);
    let y1 = min(y0 + 1u, ny - 1u);
    let z1 = min(z0 + 1u, nz - 1u);

    let tx = gx - f32(x0);
    let ty = gy - f32(y0);
    let tz = gz - f32(z0);

    var out_irr = vec3<f32>(0.0);
    for (var dz = 0u; dz < 2u; dz = dz + 1u) {
        let wz = select(1.0 - tz, tz, dz == 1u);
        let z = select(z0, z1, dz == 1u);
        for (var dy = 0u; dy < 2u; dy = dy + 1u) {
            let wy = select(1.0 - ty, ty, dy == 1u);
            let y = select(y0, y1, dy == 1u);
            for (var dx = 0u; dx < 2u; dx = dx + 1u) {
                let wx = select(1.0 - tx, tx, dx == 1u);
                let x = select(x0, x1, dx == 1u);
                let w = wx * wy * wz;
                let idx = x + y * nx + z * nx * ny;
                out_irr = out_irr + gi_irradiance[idx].xyz * w;
            }
        }
    }
    return out_irr;
}

fn hash_color_u32(v: u32) -> vec3<f32> {
    var x = v ^ 0x9E3779B9u;
    x = (x ^ (x >> 16u)) * 0x85EBCA6Bu;
    x = (x ^ (x >> 13u)) * 0xC2B2AE35u;
    x = x ^ (x >> 16u);
    let r = f32((x & 0xFFu)) / 255.0;
    let g = f32(((x >> 8u) & 0xFFu)) / 255.0;
    let b = f32(((x >> 16u) & 0xFFu)) / 255.0;
    return vec3<f32>(0.25, 0.25, 0.25) + vec3<f32>(r, g, b) * 0.75;
}

fn pack_rgba8(rgb_in: vec3<f32>) -> u32 {
    let rgb = clamp(rgb_in, vec3<f32>(0.0), vec3<f32>(1.0));
    let r = u32(round(rgb.x * 255.0));
    let g = u32(round(rgb.y * 255.0));
    let b = u32(round(rgb.z * 255.0));
    return r | (g << 8u) | (b << 16u) | (255u << 24u);
}

fn tonemap_srgb(hdr: vec3<f32>) -> vec3<f32> {
    let mapped = hdr / (vec3<f32>(1.0) + hdr);
    return pow(clamp(mapped, vec3<f32>(0.0), vec3<f32>(1.0)), vec3<f32>(1.0 / 2.2));
}

@compute @workgroup_size(16, 16, 1)
fn shade_visbuffer(@builtin(global_invocation_id) gid: vec3<u32>) {
    let width = uniforms.screen_params.x;
    let height = uniforms.screen_params.y;
    if (gid.x >= width || gid.y >= height) {
        return;
    }

    let pix_idx = gid.y * width + gid.x;
    let two_pass = uniforms.sun_dir.w > 0.5;
    let vis_word = select(
        atomicLoad(&vis_buffer[pix_idx]),
        atomicLoad(&vis_buffer[width * height + pix_idx]),
        two_pass,
    );
    let mode = uniforms.screen_params.z;

    if (vis_word == 0u) {
        let v = 1.0 - (f32(gid.y) / f32(max(height, 1u)));
        var bg = vec3<f32>(0.05, 0.06, 0.08);
        if (mode == MODE_SHADED) {
            bg = mix(vec3<f32>(0.55, 0.68, 0.82), vec3<f32>(0.18, 0.34, 0.62), pow(v, 0.7));
        } else if (mode == MODE_CLUSTER_IDS) {
            bg = vec3<f32>(0.04, 0.05, 0.07);
        } else if (mode == MODE_VOXEL_BRICKS) {
            bg = vec3<f32>(0.03, 0.05, 0.06);
        } else {
            bg = vec3<f32>(0.02, 0.03, 0.05);
        }
        out_pixels[pix_idx] = pack_rgba8(bg);
        return;
    }

    var is_voxel = false;
    var item_slot = 0u;
    if (two_pass) {
        is_voxel = (vis_word & 0x80000000u) != 0u;
        item_slot = select(vis_word - 1u, vis_word & 0x7FFFFFFFu, is_voxel);
    } else {
        let payload = vis_word & PAYLOAD_MASK;
        is_voxel = (payload & VOXEL_FLAG) != 0u;
        let idx_part = payload & INDEX_MASK;
        item_slot = select(idx_part - 1u, idx_part, is_voxel);
    }
    let sun_dir = normalize(uniforms.sun_dir.xyz);
    let sun_col = vec3<f32>(2.6, 2.4, 2.0);
    let ray_dir = pixel_ray_dir(gid.x, gid.y);

    var world_pos = vec3<f32>(0.0);
    var normal = vec3<f32>(0.0, 1.0, 0.0);
    var albedo = vec3<f32>(0.5);
    var prim_id = 0u;
    var brick_occ_frac = 0.0;

    if (is_voxel) {
        let voxel_slot = item_slot;
        let item = active_items[uniforms.counts.x + voxel_slot];
        let inst_id = item.x;
        let brick_idx = item.y;
        let inst = instances[inst_id];
        let brick = voxel_bricks[brick_idx];
        prim_id = (brick_idx ^ (inst_id * 0x9E3779B9u)) | 0x80000000u;

        let local_n_len2 = dot(brick.mean_normal, brick.mean_normal);
        let local_n = select(vec3<f32>(0.0, 1.0, 0.0), brick.mean_normal * inverseSqrt(local_n_len2), local_n_len2 > 1e-24);
        let wn_raw = (inst.model * vec4<f32>(local_n, 0.0)).xyz;
        let wn_len2 = dot(wn_raw, wn_raw);
        normal = select(vec3<f32>(0.0, 1.0, 0.0), wn_raw * inverseSqrt(wn_len2), wn_len2 > 1e-24);

        albedo = brick.mean_albedo * inst.tint_and_radius.xyz;

        let local_origin = (inst.inv_model * vec4<f32>(uniforms.cam_eye.xyz, 1.0)).xyz;
        let local_dir_raw = (inst.inv_model * vec4<f32>(ray_dir, 0.0)).xyz;
        let dir_len = length(local_dir_raw);
        let local_dir = local_dir_raw / max(dir_len, 1e-7);
        let t_local = ray_brick_dda(brick, local_origin, local_dir, uniforms.cam_eye.w * dir_len);
        if (t_local > 0.0) {
            let local_hit = local_origin + local_dir * t_local;
            world_pos = (inst.model * vec4<f32>(local_hit, 1.0)).xyz;
        } else {
            world_pos = (inst.model * vec4<f32>(brick.center, 1.0)).xyz;
        }
        let occ_cnt = (brick.flags >> 8u) & 0xFFu;
        brick_occ_frac = clamp(f32(occ_cnt) / 64.0, 0.1, 1.0);
    } else {
        let tri_slot = item_slot;
        let item = active_items[tri_slot];
        let inst_id = item.x;
        let packed_ref = item.y;
        let inst = instances[inst_id];
        let cluster_id = packed_ref >> 8u;
        let local_tri = packed_ref & 0xFFu;
        prim_id = cluster_id ^ (inst_id * 0x9E3779B9u);

        let cluster = clusters[cluster_id];
        let tri_pack = geom_data[cluster.tri_offset + local_tri];
        let v0 = decode_cluster_vert(cluster, tri_pack & 0xFFu);
        let v1 = decode_cluster_vert(cluster, (tri_pack >> 8u) & 0xFFu);
        let v2 = decode_cluster_vert(cluster, (tri_pack >> 16u) & 0xFFu);

        let wp0 = (inst.model * vec4<f32>(v0.pos, 1.0)).xyz;
        let wp1 = (inst.model * vec4<f32>(v1.pos, 1.0)).xyz;
        let wp2 = (inst.model * vec4<f32>(v2.pos, 1.0)).xyz;

        let e1 = wp1 - wp0;
        let e2 = wp2 - wp0;
        let pvec = cross(ray_dir, e2);
        let det = dot(e1, pvec);
        var b0 = 1.0 / 3.0;
        var b1 = 1.0 / 3.0;
        var b2 = 1.0 / 3.0;
        if (abs(det) > 1e-10) {
            let inv_det = 1.0 / det;
            let tvec = uniforms.cam_eye.xyz - wp0;
            let u = dot(tvec, pvec) * inv_det;
            let qvec = cross(tvec, e1);
            let v = dot(ray_dir, qvec) * inv_det;
            let w = 1.0 - u - v;
            let cw = max(w, 0.0);
            let cu = max(u, 0.0);
            let cv = max(v, 0.0);
            let sum = cw + cu + cv;
            if (sum > 1e-6) {
                b0 = cw / sum;
                b1 = cu / sum;
                b2 = cv / sum;
            }
        }

        world_pos = b0 * wp0 + b1 * wp1 + b2 * wp2;
        let local_norm = b0 * v0.norm + b1 * v1.norm + b2 * v2.norm;
        let wn_raw = (inst.model * vec4<f32>(local_norm, 0.0)).xyz;
        let wn_len2 = dot(wn_raw, wn_raw);
        normal = select(vec3<f32>(0.0, 1.0, 0.0), wn_raw * inverseSqrt(wn_len2), wn_len2 > 1e-24);
        if (dot(normal, ray_dir) > 0.0 && (cluster.flags & 1u) != 0u) {
            normal = -normal;
        }
        albedo = (b0 * v0.col + b1 * v1.col + b2 * v2.col) * inst.tint_and_radius.xyz;
        if (uniforms.albedo_params.x > 0.001) {
            let uv_base = select(
                vec2<f32>(world_pos.x, -world_pos.y),
                world_pos.xz,
                abs(normal.y) > 0.65,
            );
            let tex_uv = fract(uv_base * uniforms.albedo_params.w + vec2<f32>(0.5, 0.5));
            let tex_col = sample_albedo_tex(tex_uv);
            albedo = mix(albedo, tex_col, clamp(uniforms.albedo_params.x, 0.0, 1.0));
        }
    }

    let gi_rad = sample_gi_irradiance(world_pos, normal);
    let ndotl = max(dot(normal, sun_dir), 0.0);

    var out_rgb = vec3<f32>(0.0);
    if (mode == MODE_SHADED) {
        let direct = sun_col * ndotl;
        let indirect = gi_rad * 0.45 + vec3<f32>(0.04, 0.05, 0.07);
        let hdr = albedo * (direct + indirect);
        out_rgb = tonemap_srgb(hdr);
    } else if (mode == MODE_CLUSTER_IDS) {
        let base_c = hash_color_u32(prim_id);
        out_rgb = base_c * (0.65 + 0.35 * ndotl);
    } else if (mode == MODE_VOXEL_BRICKS) {
        if (is_voxel) {
            let brick_c = mix(vec3<f32>(0.95, 0.45, 0.12), vec3<f32>(0.15, 0.92, 0.85), brick_occ_frac);
            out_rgb = brick_c * (0.70 + 0.30 * ndotl);
        } else {
            let lum = dot(albedo, vec3<f32>(0.299, 0.587, 0.114));
            let g = clamp(lum * (0.30 + 0.40 * ndotl), 0.08, 0.55);
            out_rgb = vec3<f32>(g * 0.85, g * 0.90, g);
        }
    } else {
        let gi_vis = gi_rad * (0.75 + 0.25 * max(normal.y, 0.0));
        out_rgb = tonemap_srgb(gi_vis);
    }

    out_pixels[pix_idx] = pack_rgba8(out_rgb);
}
