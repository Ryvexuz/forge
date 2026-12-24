// Shared GPU Compute BVH2 Path-Tracer, Texture Atlas, Skin/Eye/Hair/Cloth, HDRI MIS & AOV Pipeline.
//
// Features:
// - Flat BVH2 acceleration structure + compact triangles (Moller-Trumbore)
// - Multi-texture 2D mipmapped atlas (RGBA8/sRGB & RGBA32F, Nearest/Bilinear/Trilinear, Repeat/Clamp/Mirror)
// - Orthogonalized tangent-space (T, B, N) normal mapping, height/bump mapping, ORM/scalar PBR, alpha-cutout continuation
// - Materials: Diffuse, Metallic-Roughness (GGX), Dielectric, Emissive,
//              Skin (Christensen-Burley SSS + dual-lobe specular),
//              Eye (wet corneal clearcoat/refraction + iris/pupil + scleral SSS),
//              Hair (Marschner/Chiang R/TT/TRT lobes + alpha cards),
//              Cloth (Charlie grazing sheen + woven anisotropy + thin-sheet transmission)
// - NEE + MIS (Power Heuristic) for area lights, analytic sun cone, and 2D-CDF equirectangular HDRI
// - Exposure EV, White Balance (Kelvin + tint), Thin-Lens DoF, Progressive Accumulation
// - Optional 3D LUT / ACES / sRGB display transform + Albedo / Normal / Depth AOV outputs

const PI: f32 = 3.14159265358979323846;
const INV_PI: f32 = 0.31830988618379067154;
const INVALID_ID: u32 = 0xFFFFFFFFu;
const EPS_HIT: f32 = 1e-4;
const T_MAX_INF: f32 = 1e20;

const MAT_DIFFUSE: u32 = 0u;
const MAT_METALLIC_ROUGHNESS: u32 = 1u;
const MAT_DIELECTRIC: u32 = 2u;
const MAT_EMISSIVE: u32 = 3u;
const MAT_SKIN: u32 = 4u;
const MAT_EYE: u32 = 5u;
const MAT_HAIR: u32 = 6u;
const MAT_CLOTH: u32 = 7u;

const MAT_FLAG_ALPHA_STOCHASTIC: u32 = 1u;
const MAT_FLAG_ORM_PACKED: u32 = 2u;
const MAT_FLAG_DOUBLE_SIDED: u32 = 4u;
const MAT_FLAG_THIN_WALLED: u32 = 8u;
const MAT_FLAG_OPACITY_FROM_ALPHA: u32 = 16u;
const MAT_FLAG_EXPLICIT_ABSORPTION: u32 = 32u;
const MAT_FLAG_DIELECTRIC_PRIO_SHIFT: u32 = 8u;

const FILTER_NEAREST: u32 = 0u;
const FILTER_BILINEAR: u32 = 1u;

const LUT_MODE_OFF: u32 = 0u;
const LUT_MODE_LINEAR: u32 = 1u;

const TONE_RAW_SRGB: u32 = 0u;
const TONE_ACES_FILMIC: u32 = 1u;
const TONE_LUT3D: u32 = 2u;

struct RtUniforms {
    cam_origin: vec4<f32>,       // xyz = origin, w = fov_y_rad
    cam_forward: vec4<f32>,      // xyz = forward, w = aperture_radius
    cam_right: vec4<f32>,        // xyz = right, w = focus_distance
    cam_up: vec4<f32>,           // xyz = up, w = aspect
    env_zenith: vec4<f32>,       // xyz = zenith radiance, w = env_enabled (0/1)
    env_horizon: vec4<f32>,      // xyz = horizon radiance, w = sun_cos_half_angle
    env_sun_dir: vec4<f32>,      // xyz = normalized sun dir, w = sun_enabled (0/1)
    env_sun_radiance: vec4<f32>, // xyz = sun radiance, w = effective_exposure
    wb_params: vec4<f32>,        // xyz = white_balance_rgb, w = hdri_rotation_rad
    hdri_fparams: vec4<f32>,     // x = hdri_intensity, y = hdri_total_weight, zw = unused
    img_params: vec4<u32>,       // x = width, y = height, z = samples_per_dispatch, w = max_bounces
    rng_params: vec4<u32>,       // x = base_seed, y = sample_offset, z = reset_accum, w = tone_map_mode
    scene_counts: vec4<u32>,     // x = node_count, y = tri_count, z = mat_count, w = light_count
    lut_params: vec4<u32>,       // x = lut_size, y = lut_mode, z = lut_is_display_srgb, w = aov_enabled
    lut_shaper: vec4<f32>,       // x = epsilon, y = max_linear
    lut_domain_min: vec4<f32>,
    lut_domain_max: vec4<f32>,
    atlas_offsets: vec4<u32>,    // x = tex_count, y = tex_meta_vec4_off, z = texel_vec4_off, w = lut_vec4_off
    hdri_params: vec4<u32>,      // x = hdri_tex_id, y = hdri_w, z = hdri_h, w = hdri_marginal_vec4_off
    hdri_params2: vec4<u32>,     // x = hdri_cond_vec4_off, yzw = unused
};

struct GpuBvhNode {
    aabb_min: vec3<f32>,
    right_or_first: u32,
    aabb_max: vec3<f32>,
    tri_count: u32,
};

struct GpuRtTriangle {
    p0: vec3<f32>,
    material_id: u32,
    e1: vec3<f32>,
    light_id: u32,
    e2: vec3<f32>,
    flags: u32,
    n0: vec3<f32>,
    tangent_sign: f32,
    n1: vec3<f32>,
    _pad1: u32,
    n2: vec3<f32>,
    _pad2: u32,
    t0: vec3<f32>,
    _pad3: u32,
    t1: vec3<f32>,
    _pad4: u32,
    t2: vec3<f32>,
    _pad5: u32,
    uv0: vec2<f32>,
    uv1: vec2<f32>,
    uv2: vec2<f32>,
    _pad6: vec2<u32>,
};

struct GpuRtMaterial {
    base_color: vec3<f32>,
    material_type: u32,
    emission: vec3<f32>,
    roughness: f32,
    metallic: f32,
    ior: f32,
    opacity: f32,
    alpha_cutoff: f32,
    subsurface_color: vec3<f32>,
    subsurface_weight: f32,
    subsurface_radius: vec3<f32>,
    anisotropy: f32,
    sheen_color: vec3<f32>,
    sheen_roughness: f32,
    coat_weight: f32,
    coat_roughness: f32,
    normal_strength: f32,
    bump_scale: f32,
    ao_strength: f32,
    specular_lobe_mix: f32,
    transmission: f32,
    flags: u32,
    hair_shift: f32,
    hair_azimuthal_roughness: f32,
    eye_iris_radius: f32,
    eye_pupil_radius: f32,
    albedo_tex: u32,
    normal_tex: u32,
    roughness_tex: u32,
    metallic_tex: u32,
    ao_tex: u32,
    emissive_tex: u32,
    opacity_tex: u32,
    height_tex: u32,
    uv_scale: vec2<f32>,
    uv_offset: vec2<f32>,
};

struct GpuRtAreaLight {
    p0: vec3<f32>,
    area: f32,
    e1: vec3<f32>,
    tri_index: u32,
    e2: vec3<f32>,
    _pad0: u32,
    emission: vec3<f32>,
    _pad1: u32,
};

struct HitInfo {
    hit: bool,
    t: f32,
    u: f32,
    v: f32,
    tri_idx: u32,
};

struct BrdfMat {
    base_color: vec3<f32>,
    roughness: f32,
    metallic: f32,
    ao: f32,
    ior: f32,
    packed_meta: u32, // bits 0..15: mat_id, 16..19: mat_type, 20..21: eye_mask, 22: t_sign < 0
    tangent: vec3<f32>,
};

struct SurfaceMat {
    brdf: BrdfMat,
    emission: vec3<f32>,
    normal: vec3<f32>,
};

@group(0) @binding(0) var<uniform> params: RtUniforms;
@group(0) @binding(1) var<storage, read> bvh_nodes: array<GpuBvhNode>;
@group(0) @binding(2) var<storage, read> triangles: array<GpuRtTriangle>;
@group(0) @binding(3) var<storage, read> materials: array<GpuRtMaterial>;
@group(0) @binding(4) var<storage, read> lights: array<GpuRtAreaLight>;
@group(0) @binding(5) var<storage, read> atlas_tables: array<vec4<f32>>;
@group(0) @binding(6) var<storage, read_write> accum_buffers: array<vec4<f32>>;
@group(0) @binding(7) var<storage, read_write> out_rgba8: array<u32>;
@group(0) @binding(8) var<storage, read_write> ray_stats: array<u32>;

fn pcg_next(state: ptr<function, u32>) -> u32 {
    let old = *state;
    *state = old * 747796405u + 2891336453u;
    let word = ((old >> ((old >> 28u) + 4u)) ^ old) * 277803737u;
    return (word >> 22u) ^ word;
}

fn pcg_hash(v: u32) -> u32 {
    var s = v;
    return pcg_next(&s);
}

fn rand_f32(state: ptr<function, u32>) -> f32 {
    return f32(pcg_next(state)) * (1.0 / 4294967296.0);
}

fn init_rng(px: u32, py: u32, sample_idx: u32, base_seed: u32) -> u32 {
    let sequence = pcg_hash(sample_idx ^ pcg_hash(base_seed));
    var s = pcg_hash(px ^ pcg_hash(py ^ sequence));
    if (s == 0u) {
        s = 1u;
    }
    return s;
}

fn vec4_comp(v: vec4<f32>, c: u32) -> f32 {
    if (c == 0u) { return v.x; }
    if (c == 1u) { return v.y; }
    if (c == 2u) { return v.z; }
    return v.w;
}

fn read_table_f32(base_vec4_off: u32, idx: u32) -> f32 {
    let v = atlas_tables[base_vec4_off + (idx >> 2u)];
    return vec4_comp(v, idx & 3u);
}

fn read_meta_u32(tex_id: u32, word_idx: u32) -> u32 {
    let v4_idx = params.atlas_offsets.y + tex_id * 6u + (word_idx >> 2u);
    return bitcast<u32>(vec4_comp(atlas_tables[v4_idx], word_idx & 3u));
}

fn wrap_coord_norm(coord: f32, mode: u32) -> f32 {
    if (mode == 1u) {
        return clamp(coord, 0.0, 1.0);
    }
    if (mode == 2u) {
        let m = coord - 2.0 * floor(coord * 0.5);
        return select(m, 2.0 - m, m > 1.0);
    }
    return coord - floor(coord);
}

fn wrap_texel_idx(x: i32, size: i32, mode: u32) -> u32 {
    if (size <= 1) {
        return 0u;
    }
    var ix = x;
    if (mode == 2u) {
        if (ix < 0) { ix = -1 - ix; }
        if (ix >= size) { ix = 2 * size - 1 - ix; }
    } else if (mode == 0u) {
        if (ix < 0) { ix = ix + size; }
        if (ix >= size) { ix = ix - size; }
    }
    return u32(clamp(ix, 0, size - 1));
}

fn fetch_mip_texel(tex_id: u32, mip: u32, w0: u32, h0: u32, addr_u: u32, addr_v: u32, x: i32, y: i32) -> vec4<f32> {
    let mw = max(w0 >> mip, 1u);
    let mh = max(h0 >> mip, 1u);
    let ix = wrap_texel_idx(x, i32(mw), addr_u);
    let iy = wrap_texel_idx(y, i32(mh), addr_v);
    let mip_off = read_meta_u32(tex_id, 8u + mip);
    let idx = params.atlas_offsets.z + mip_off + iy * mw + ix;
    return atlas_tables[idx];
}

fn sample_mip_bilinear(tex_id: u32, uv: vec2<f32>, mip: u32, w0: u32, h0: u32, addr_u: u32, addr_v: u32) -> vec4<f32> {
    let mw = f32(max(w0 >> mip, 1u));
    let mh = f32(max(h0 >> mip, 1u));
    let u = wrap_coord_norm(uv.x, addr_u);
    let v = wrap_coord_norm(uv.y, addr_v);
    let fx = u * mw - 0.5;
    let fy = v * mh - 0.5;
    let x0 = i32(floor(fx));
    let y0 = i32(floor(fy));
    let tx = fx - f32(x0);
    let ty = fy - f32(y0);
    var acc = vec4<f32>(0.0);
    for (var k: u32 = 0u; k < 4u; k = k + 1u) {
        let dx = i32(k & 1u);
        let dy = i32(k >> 1u);
        let wx = select(1.0 - tx, tx, dx == 1);
        let wy = select(1.0 - ty, ty, dy == 1);
        acc = acc + fetch_mip_texel(tex_id, mip, w0, h0, addr_u, addr_v, x0 + dx, y0 + dy) * (wx * wy);
    }
    return acc;
}

fn sample_tex_2d(tex_id: u32, uv: vec2<f32>, lod: f32) -> vec4<f32> {
    if (tex_id == INVALID_ID || tex_id >= params.atlas_offsets.x) {
        return vec4<f32>(1.0);
    }
    let w0 = read_meta_u32(tex_id, 0u);
    let h0 = read_meta_u32(tex_id, 1u);
    let mip_count = read_meta_u32(tex_id, 2u);
    let filt = read_meta_u32(tex_id, 3u);
    let addr_u = read_meta_u32(tex_id, 4u);
    let addr_v = read_meta_u32(tex_id, 5u);
    let max_mip = select(mip_count - 1u, 0u, mip_count == 0u);

    if (filt == FILTER_NEAREST) {
        let mip = u32(clamp(round(lod), 0.0, f32(max_mip)));
        let mw = f32(max(w0 >> mip, 1u));
        let mh = f32(max(h0 >> mip, 1u));
        let u = wrap_coord_norm(uv.x, addr_u);
        let v = wrap_coord_norm(uv.y, addr_v);
        let x = clamp(i32(floor(u * mw)), 0, i32(mw) - 1);
        let y = clamp(i32(floor(v * mh)), 0, i32(mh) - 1);
        return fetch_mip_texel(tex_id, mip, w0, h0, addr_u, addr_v, x, y);
    }
    let is_trilinear = filt != FILTER_BILINEAR && max_mip > 0u;
    let clamped_lod = select(0.0, clamp(lod, 0.0, f32(max_mip)), is_trilinear);
    let m0 = min(u32(floor(clamped_lod)), max_mip);
    let m1 = min(m0 + 1u, max_mip);
    let frac = clamped_lod - f32(m0);
    var out_c = vec4<f32>(0.0);
    let passes = select(1u, 2u, is_trilinear && m0 != m1 && frac > 1e-5);
    for (var p: u32 = 0u; p < passes; p = p + 1u) {
        let mip = select(m0, m1, p == 1u);
        let w_mip = select(1.0 - frac, frac, p == 1u);
        let s = sample_mip_bilinear(tex_id, uv, mip, w0, h0, addr_u, addr_v);
        out_c = out_c + s * select(1.0, w_mip, passes == 2u);
    }
    return out_c;
}

fn tex_lod_for_cone(tex_id: u32, cone_radius: f32, n_dot_v: f32) -> f32 {
    if (tex_id == INVALID_ID || tex_id >= params.atlas_offsets.x) {
        return 0.0;
    }
    let w0 = f32(read_meta_u32(tex_id, 0u));
    let h0 = f32(read_meta_u32(tex_id, 1u));
    let dim = max(w0, h0);
    return max(log2(max(cone_radius * dim / max(abs(n_dot_v), 0.15), 1.0)), 0.0);
}

fn safe_inv_dir(dir: vec3<f32>) -> vec3<f32> {
    let sx = select(dir.x, 1e-9, abs(dir.x) < 1e-9);
    let sy = select(dir.y, 1e-9, abs(dir.y) < 1e-9);
    let sz = select(dir.z, 1e-9, abs(dir.z) < 1e-9);
    return vec3<f32>(1.0 / sx, 1.0 / sy, 1.0 / sz);
}

fn intersect_aabb(orig: vec3<f32>, inv_dir: vec3<f32>, bmin: vec3<f32>, bmax: vec3<f32>, t_max: f32) -> f32 {
    let t0 = (bmin - orig) * inv_dir;
    let t1 = (bmax - orig) * inv_dir;
    let tsmaller = min(t0, t1);
    let tbigger = max(t0, t1);
    let t_enter = max(max(tsmaller.x, tsmaller.y), max(tsmaller.z, 0.0));
    let t_exit = min(min(tbigger.x, tbigger.y), min(tbigger.z, t_max));
    return select(-1.0, t_enter, t_enter <= t_exit);
}

fn bvh_intersect(
    orig: vec3<f32>,
    dir: vec3<f32>,
    max_t: f32,
    is_shadow: bool,
) -> HitInfo {
    var best = HitInfo(false, max_t, 0.0, 0.0, 0u);
    let node_count = params.scene_counts.x;
    if (node_count == 0u) {
        return best;
    }

    let inv_dir = safe_inv_dir(dir);
    if (intersect_aabb(orig, inv_dir, bvh_nodes[0].aabb_min, bvh_nodes[0].aabb_max, best.t) < 0.0) {
        return best;
    }

    var stack: array<u32, 32>;
    var sp: i32 = 1;
    stack[0] = 0u;

    while (sp > 0) {
        sp = sp - 1;
        let node_idx = stack[sp];
        let node = bvh_nodes[node_idx];
        if (node.tri_count > 0u) {
            let first = node.right_or_first;
            let count = node.tri_count;
            for (var i: u32 = 0u; i < count; i = i + 1u) {
                let tri_idx = first + i;
                let p0 = triangles[tri_idx].p0;
                let e1 = triangles[tri_idx].e1;
                let e2 = triangles[tri_idx].e2;
                let pvec = cross(dir, e2);
                let det = dot(e1, pvec);
                if (abs(det) < 1e-8) { continue; }
                let inv_det = 1.0 / det;
                let tvec = orig - p0;
                let u = dot(tvec, pvec) * inv_det;
                if (u < 0.0 || u > 1.0) { continue; }
                let qvec = cross(tvec, e1);
                let v = dot(dir, qvec) * inv_det;
                if (v < 0.0 || u + v > 1.0) { continue; }
                let t = dot(e2, qvec) * inv_det;
                if (t > 1e-5 && t < best.t) {
                    best.hit = true;
                    best.t = t;
                    best.u = u;
                    best.v = v;
                    best.tri_idx = tri_idx;
                    if (is_shadow) {
                        let mid = triangles[tri_idx].material_id;
                        if (materials[mid].material_type != MAT_DIELECTRIC
                            && materials[mid].opacity_tex == INVALID_ID
                            && materials[mid].opacity >= 0.999) {
                            return best;
                        }
                    }
                }
            }
        } else {
            let left_idx = node_idx + 1u;
            let right_idx = node.right_or_first;
            let t_left = intersect_aabb(orig, inv_dir, bvh_nodes[left_idx].aabb_min, bvh_nodes[left_idx].aabb_max, best.t);
            let t_right = intersect_aabb(orig, inv_dir, bvh_nodes[right_idx].aabb_min, bvh_nodes[right_idx].aabb_max, best.t);
            if (t_left >= 0.0 && t_right >= 0.0) {
                if (t_left <= t_right) {
                    if (sp < 32) { stack[sp] = right_idx; sp = sp + 1; }
                    if (sp < 32) { stack[sp] = left_idx; sp = sp + 1; }
                } else {
                    if (sp < 32) { stack[sp] = left_idx; sp = sp + 1; }
                    if (sp < 32) { stack[sp] = right_idx; sp = sp + 1; }
                }
            } else if (t_left >= 0.0) {
                if (sp < 32) { stack[sp] = left_idx; sp = sp + 1; }
            } else if (t_right >= 0.0) {
                if (sp < 32) { stack[sp] = right_idx; sp = sp + 1; }
            }
        }
    }

    return best;
}

fn build_onb(n: vec3<f32>) -> mat3x3<f32> {
    let up = select(vec3<f32>(1.0, 0.0, 0.0), vec3<f32>(0.0, 0.0, 1.0), abs(n.z) < 0.999);
    let tangent = normalize(cross(up, n));
    let bitangent = cross(n, tangent);
    return mat3x3<f32>(tangent, bitangent, n);
}

fn sample_concentric_disk(u1: f32, u2: f32) -> vec2<f32> {
    let sx = 2.0 * u1 - 1.0;
    let sy = 2.0 * u2 - 1.0;
    if (sx == 0.0 && sy == 0.0) {
        return vec2<f32>(0.0, 0.0);
    }
    var r: f32;
    var theta: f32;
    if (abs(sx) > abs(sy)) {
        r = sx;
        theta = (PI * 0.25) * (sy / sx);
    } else {
        r = sy;
        theta = (PI * 0.5) - (PI * 0.25) * (sx / sy);
    }
    return vec2<f32>(r * cos(theta), r * sin(theta));
}

fn sample_cosine_hemisphere(n: vec3<f32>, u1: f32, u2: f32) -> vec3<f32> {
    let d = sample_concentric_disk(u1, u2);
    let z = sqrt(max(0.0, 1.0 - d.x * d.x - d.y * d.y));
    let onb = build_onb(n);
    return normalize(onb * vec3<f32>(d.x, d.y, z));
}

fn power_heuristic(pdf_a: f32, pdf_b: f32) -> f32 {
    let a2 = pdf_a * pdf_a;
    let b2 = pdf_b * pdf_b;
    let denom = a2 + b2;
    return select(0.0, a2 / denom, denom > 1e-12);
}

fn fresnel_schlick(cos_theta: f32, f0: vec3<f32>) -> vec3<f32> {
    let m = clamp(1.0 - cos_theta, 0.0, 1.0);
    let m2 = m * m;
    return f0 + (vec3<f32>(1.0) - f0) * (m2 * m2 * m);
}

fn ggx_d(n_dot_h: f32, alpha: f32) -> f32 {
    let a2 = alpha * alpha;
    let d = (n_dot_h * n_dot_h) * (a2 - 1.0) + 1.0;
    return a2 / max(PI * d * d, 1e-8);
}

fn ggx_g1(n_dot_x: f32, alpha: f32) -> f32 {
    let a2 = alpha * alpha;
    let denom = n_dot_x + sqrt(max(1e-8, a2 + (1.0 - a2) * n_dot_x * n_dot_x));
    return (2.0 * n_dot_x) / max(denom, 1e-8);
}

fn sample_ggx_half_vector(n: vec3<f32>, alpha: f32, u1: f32, u2: f32) -> vec3<f32> {
    let phi = 2.0 * PI * u1;
    let a2 = alpha * alpha;
    let cos_theta = sqrt(max(0.0, (1.0 - u2) / max(1.0 + (a2 - 1.0) * u2, 1e-8)));
    let sin_theta = sqrt(max(0.0, 1.0 - cos_theta * cos_theta));
    let local_h = vec3<f32>(cos(phi) * sin_theta, sin(phi) * sin_theta, cos_theta);
    let onb = build_onb(n);
    return normalize(onb * local_h);
}

fn hair_gaussian(x: f32, beta: f32) -> f32 {
    let b = max(beta, 0.03);
    return exp(-(x * x) / (2.0 * b * b)) / (sqrt(2.0 * PI) * b);
}

fn hit_is_opaque(
    tri_idx: u32,
    u: f32,
    v: f32,
    cone_radius: f32,
    rng: ptr<function, u32>,
) -> bool {
    let mid = triangles[tri_idx].material_id;
    let op_tex = materials[mid].opacity_tex;
    var alpha = materials[mid].opacity;
    if (op_tex == INVALID_ID && alpha >= 0.999) {
        return true;
    }
    let w = 1.0 - u - v;
    let uv = (triangles[tri_idx].uv0 * w + triangles[tri_idx].uv1 * u + triangles[tri_idx].uv2 * v) * materials[mid].uv_scale + materials[mid].uv_offset;
    let flags = materials[mid].flags;
    if (op_tex != INVALID_ID) {
        let lod = tex_lod_for_cone(op_tex, cone_radius, 1.0);
        let s = sample_tex_2d(op_tex, uv, lod);
        let use_w = (flags & MAT_FLAG_OPACITY_FROM_ALPHA) != 0u || op_tex == materials[mid].albedo_tex;
        alpha = alpha * select(s.x, s.w, use_w);
    }
    if ((flags & MAT_FLAG_ALPHA_STOCHASTIC) != 0u) {
        return rand_f32(rng) <= alpha;
    }
    let cutoff = materials[mid].alpha_cutoff;
    if (cutoff > 0.0) {
        return alpha >= cutoff;
    }
    return alpha >= 0.999 || rand_f32(rng) <= alpha;
}

fn eval_dielectric_fresnel(cos_i_in: f32, eta: f32) -> f32 {
    let cos_i = clamp(cos_i_in, 0.0, 1.0);
    let sin2_t = eta * eta * max(0.0, 1.0 - cos_i * cos_i);
    if (sin2_t >= 1.0) {
        return 1.0;
    }
    let cos_t = sqrt(max(0.0, 1.0 - sin2_t));
    let rs = (eta * cos_i - cos_t) / max(eta * cos_i + cos_t, 1e-6);
    let rp = (cos_i - eta * cos_t) / max(cos_i + eta * cos_t, 1e-6);
    return clamp(0.5 * (rs * rs + rp * rp), 0.0, 1.0);
}

fn dielectric_sigma_a(mid: u32) -> vec3<f32> {
    let m_flags = materials[mid].flags;
    if ((m_flags & MAT_FLAG_EXPLICIT_ABSORPTION) != 0u) {
        return max(materials[mid].subsurface_radius, vec3<f32>(0.0));
    }
    if ((m_flags & MAT_FLAG_THIN_WALLED) != 0u) {
        return vec3<f32>(0.0);
    }
    let t = clamp(materials[mid].base_color, vec3<f32>(1e-3), vec3<f32>(1.0));
    return max(-log(t), vec3<f32>(0.0));
}

fn sample_ggx_vndf(n: vec3<f32>, wo: vec3<f32>, alpha: f32, u1: f32, u2: f32) -> vec3<f32> {
    let onb = build_onb(n);
    let t1 = onb[0];
    let t2 = onb[1];
    let ve = vec3<f32>(dot(wo, t1), dot(wo, t2), max(dot(wo, n), 1e-4));
    let vh = normalize(vec3<f32>(alpha * ve.x, alpha * ve.y, ve.z));
    let lensq = vh.x * vh.x + vh.y * vh.y;
    let vt1 = select(vec3<f32>(1.0, 0.0, 0.0), vec3<f32>(-vh.y, vh.x, 0.0) / sqrt(max(lensq, 1e-12)), lensq > 1e-10);
    let vt2 = cross(vh, vt1);
    let r = sqrt(clamp(u1, 0.0, 0.999999));
    let phi = 2.0 * PI * u2;
    let p1 = r * cos(phi);
    var p2 = r * sin(phi);
    let s = 0.5 * (1.0 + vh.z);
    p2 = (1.0 - s) * sqrt(max(0.0, 1.0 - p1 * p1)) + s * p2;
    let nh = p1 * vt1 + p2 * vt2 + sqrt(max(0.0, 1.0 - p1 * p1 - p2 * p2)) * vh;
    let ne = normalize(vec3<f32>(alpha * nh.x, alpha * nh.y, max(0.0, nh.z)));
    return normalize(t1 * ne.x + t2 * ne.y + n * ne.z);
}

fn eval_brdf_and_pdf(
    sm: BrdfMat,
    n: vec3<f32>,
    wo: vec3<f32>,
    wi: vec3<f32>,
) -> vec4<f32> {
    let n_dot_l = dot(n, wi);
    let n_dot_v = dot(n, wo);
    let mid = sm.packed_meta & 0xFFFFu;
    let mtype = (sm.packed_meta >> 16u) & 0xFu;

    // Hair allows full-sphere longitudinal/azimuthal transmission (TT) and reflection (R/TRT).
    if (mtype == MAT_HAIR) {
        let t_strand = sm.tangent;
        let sin_ti = clamp(dot(wi, t_strand), -0.999, 0.999);
        let sin_to = clamp(dot(wo, t_strand), -0.999, 0.999);
        let theta_i = asin(sin_ti);
        let theta_o = asin(sin_to);
        let theta_h = 0.5 * (theta_i + theta_o);
        let theta_d = 0.5 * (theta_o - theta_i);
        let cos_td = max(cos(theta_d), 0.08);

        let wi_p = wi - t_strand * sin_ti;
        let wo_p = wo - t_strand * sin_to;
        let len_wi_p = length(wi_p);
        let len_wo_p = length(wo_p);
        var cos_phi = 0.0;
        if (len_wi_p > 1e-5 && len_wo_p > 1e-5) {
            cos_phi = clamp(dot(wi_p / len_wi_p, wo_p / len_wo_p), -1.0, 1.0);
        }

        let beta_r = clamp(sm.roughness, 0.04, 0.65);
        let h_shift = materials[mid].hair_shift;
        let m_r = hair_gaussian(theta_h - h_shift, beta_r);
        let m_trt = hair_gaussian(theta_h + 1.5 * h_shift, beta_r * 2.0);
        let m_tt = hair_gaussian(theta_h + 0.5 * h_shift, beta_r * 0.55);

        let f_r = fresnel_schlick(cos_td, vec3<f32>(0.046)).x;
        let n_r = 0.25 * sqrt(max(0.5 + 0.5 * cos_phi, 0.0));
        let h_az = materials[mid].hair_azimuthal_roughness;
        let az_var = max(2.0 * h_az * h_az, 0.03);
        let n_trt = exp(-((cos_phi - 1.0) * (cos_phi - 1.0)) / az_var) * 0.45 + 0.12;
        let n_tt = exp(-((cos_phi + 1.0) * (cos_phi + 1.0)) / az_var) * 0.55;

        let r_lobe = vec3<f32>(m_r * f_r * n_r);
        let trt_lobe = (sm.base_color * sm.base_color) * (m_trt * n_trt * (1.0 - f_r));
        let tt_lobe = sm.base_color * (m_tt * n_tt * (1.0 - f_r));
        let multi = sm.base_color * (0.14 * INV_PI);
        let f_total = (r_lobe + trt_lobe + tt_lobe) / max(cos_td * cos_td, 0.12) + multi;
        let pdf = max(abs(n_dot_l), 0.15) * (0.5 * INV_PI);
        return vec4<f32>(f_total * sm.ao, pdf);
    }

    if (mtype == MAT_DIELECTRIC) {
        let rough = clamp(sm.roughness, 0.04, 1.0);
        if (rough <= 0.08) {
            return vec4<f32>(0.0);
        }
        let alpha = rough * rough;
        let ior = max(sm.ior, 1.01);
        let eta_r = 1.0 / ior;
        if (n_dot_l > 0.0 && n_dot_v > 0.0) {
            let h = normalize(wo + wi);
            let n_dot_h = max(dot(n, h), 0.0);
            let v_dot_h = max(dot(wo, h), 0.0);
            let f_term = eval_dielectric_fresnel(v_dot_h, eta_r);
            let d_term = ggx_d(n_dot_h, alpha);
            let g_term = ggx_g1(n_dot_v, alpha) * ggx_g1(n_dot_l, alpha);
            let spec = (f_term * d_term * g_term) / max(4.0 * n_dot_v * n_dot_l, 1e-6);
            let pdf_spec = (f_term * d_term * ggx_g1(n_dot_v, alpha)) / max(4.0 * n_dot_v, 1e-6);
            return vec4<f32>(vec3<f32>(spec), pdf_spec);
        } else if (n_dot_l < 0.0 && n_dot_v > 0.0) {
            let eta_t = ior;
            var h = -(wo + eta_t * wi);
            let h_len2 = dot(h, h);
            if (h_len2 <= 1e-10) { return vec4<f32>(0.0); }
            h = h / sqrt(h_len2);
            if (dot(n, h) < 0.0) { h = -h; }
            let wo_dot_h = dot(wo, h);
            let wi_dot_h = dot(wi, h);
            if (wo_dot_h <= 0.0 || wi_dot_h >= 0.0) { return vec4<f32>(0.0); }
            let n_dot_h = max(dot(n, h), 0.0);
            let f_term = eval_dielectric_fresnel(wo_dot_h, eta_r);
            let d_term = ggx_d(n_dot_h, alpha);
            let g_term = ggx_g1(n_dot_v, alpha) * ggx_g1(-n_dot_l, alpha);
            let denom = wo_dot_h + eta_t * wi_dot_h;
            let denom2 = max(denom * denom, 1e-8);
            let jac = (eta_t * eta_t * abs(wi_dot_h)) / denom2;
            let btdf = ((1.0 - f_term) * d_term * g_term * wo_dot_h * jac) / max(n_dot_v * (-n_dot_l), 1e-6);
            let pdf_t = ((1.0 - f_term) * d_term * ggx_g1(n_dot_v, alpha) * wo_dot_h * jac) / max(n_dot_v, 1e-6);
            return vec4<f32>(vec3<f32>(btdf), pdf_t);
        }
        return vec4<f32>(0.0);
    }

    // Thin-sheet cloth transmission when wi is on the back side
    if (mtype == MAT_CLOTH && n_dot_l < 0.0 && n_dot_v > 0.0) {
        let trans = materials[mid].transmission;
        if (trans > 0.0) {
            let back_n_dot_l = -n_dot_l;
            let f = sm.base_color * (trans * sm.ao * INV_PI);
            let pdf = trans * back_n_dot_l * INV_PI;
            return vec4<f32>(f, pdf);
        }
    }

    if (n_dot_l <= 0.0 || n_dot_v <= 0.0) {
        return vec4<f32>(0.0);
    }

    if (mtype == MAT_DIFFUSE) {
        let f = sm.base_color * sm.ao * INV_PI;
        let pdf = n_dot_l * INV_PI;
        return vec4<f32>(f, pdf);
    }

    let h = normalize(wo + wi);
    let n_dot_h = max(dot(n, h), 0.0);
    let v_dot_h = max(dot(wo, h), 0.0);

    if (mtype == MAT_METALLIC_ROUGHNESS) {
        let rough = clamp(sm.roughness, 0.02, 1.0);
        let alpha = rough * rough;
        let metallic = clamp(sm.metallic, 0.0, 1.0);
        let f0 = mix(vec3<f32>(0.04), sm.base_color, metallic);
        let f_term = fresnel_schlick(v_dot_h, f0);
        let d_term = ggx_d(n_dot_h, alpha);
        let g_term = ggx_g1(n_dot_v, alpha) * ggx_g1(n_dot_l, alpha);
        let spec = (f_term * d_term * g_term) / max(4.0 * n_dot_v * n_dot_l, 1e-6);
        let kd = (vec3<f32>(1.0) - f_term) * (1.0 - metallic);
        let diff = kd * sm.base_color * sm.ao * INV_PI;
        let p_spec = clamp(mix(0.25, 1.0, metallic), 0.25, 1.0);
        let pdf_spec = (d_term * n_dot_h) / max(4.0 * v_dot_h, 1e-6);
        let pdf_diff = n_dot_l * INV_PI;
        let pdf = p_spec * pdf_spec + (1.0 - p_spec) * pdf_diff;
        return vec4<f32>(diff + spec, pdf);
    }

    if (mtype == MAT_SKIN) {
        let a1 = clamp(sm.roughness, 0.04, 1.0);
        let alpha1 = a1 * a1;
        let a2 = clamp(materials[mid].coat_roughness, 0.15, 0.95);
        let alpha2 = a2 * a2;
        let d1 = ggx_d(n_dot_h, alpha1);
        let g1 = ggx_g1(n_dot_v, alpha1) * ggx_g1(n_dot_l, alpha1);
        let d2 = ggx_d(n_dot_h, alpha2);
        let g2 = ggx_g1(n_dot_v, alpha2) * ggx_g1(n_dot_l, alpha2);

        let f_spec = fresnel_schlick(v_dot_h, vec3<f32>(0.028));
        let lmix = materials[mid].specular_lobe_mix;
        let spec = f_spec * mix(d1 * g1, d2 * g2, lmix) * (0.65 + materials[mid].coat_weight) / max(4.0 * n_dot_v * n_dot_l, 1e-6);

        let burley_d = max(materials[mid].subsurface_radius, vec3<f32>(0.05));
        let sss_w = materials[mid].subsurface_weight;
        let wrap = clamp((n_dot_l + 0.35 * sss_w) / (1.0 + 0.35 * sss_w), 0.0, 1.0);
        let sss_prof = (exp(-3.0 * (1.0 - n_dot_l) / burley_d) + exp(-(1.0 - n_dot_l) / burley_d)) * 0.5;
        let sss_col = mix(
            sm.base_color,
            sm.base_color * (0.5 + 0.5 * sss_prof) + materials[mid].subsurface_color * (0.14 * wrap),
            sss_w,
        );
        let diff = (vec3<f32>(1.0) - f_spec) * sss_col * sm.ao * INV_PI;
        let p_spec = 0.28;
        let d_mix = mix(d1, d2, lmix);
        let pdf_spec = (d_mix * n_dot_h) / max(4.0 * v_dot_h, 1e-6);
        let pdf_diff = n_dot_l * INV_PI;
        return vec4<f32>(diff + spec, p_spec * pdf_spec + (1.0 - p_spec) * pdf_diff);
    }

    if (mtype == MAT_EYE) {
        let eta = (sm.ior - 1.0) / (sm.ior + 1.0);
        let f0_val = eta * eta;
        let f_coat = fresnel_schlick(v_dot_h, vec3<f32>(f0_val)) * materials[mid].coat_weight;
        let a_coat = clamp(materials[mid].coat_roughness, 0.01, 0.25);
        let alpha_c = a_coat * a_coat;
        let d_c = ggx_d(n_dot_h, alpha_c);
        let g_c = ggx_g1(n_dot_v, alpha_c) * ggx_g1(n_dot_l, alpha_c);
        let spec_coat = f_coat * (d_c * g_c) / max(4.0 * n_dot_v * n_dot_l, 1e-6);

        var body_col = sm.base_color;
        if (((sm.packed_meta >> 20u) & 1u) == 0u) {
            let sss_w = materials[mid].subsurface_weight;
            let wrap = clamp((n_dot_l + 0.25 * sss_w) / (1.0 + 0.25 * sss_w), 0.0, 1.0);
            body_col = mix(body_col, body_col + materials[mid].subsurface_color * (0.08 * wrap), sss_w);
        }
        let diff = (vec3<f32>(1.0) - f_coat) * body_col * sm.ao * INV_PI;
        let p_spec = 0.45;
        let pdf_spec = (d_c * n_dot_h) / max(4.0 * v_dot_h, 1e-6);
        let pdf_diff = n_dot_l * INV_PI;
        return vec4<f32>(diff + spec_coat, p_spec * pdf_spec + (1.0 - p_spec) * pdf_diff);
    }

    if (mtype == MAT_CLOTH) {
        let rough = clamp(sm.roughness, 0.04, 1.0);
        let alpha = rough * rough;
        let aniso = clamp(materials[mid].anisotropy, -0.9, 0.9);
        let ax = max(alpha * (1.0 + aniso), 0.01);
        let ay = max(alpha * (1.0 - aniso), 0.01);
        let t_sign_b = select(1.0, -1.0, ((sm.packed_meta >> 22u) & 1u) != 0u);
        let bitan = normalize(cross(n, sm.tangent)) * t_sign_b;
        let ht = dot(h, sm.tangent) / ax;
        let hb = dot(h, bitan) / ay;
        let denom_a = ht * ht + hb * hb + n_dot_h * n_dot_h;
        let d_aniso = 1.0 / max(PI * ax * ay * denom_a * denom_a, 1e-6);
        let g_aniso = ggx_g1(n_dot_v, alpha) * ggx_g1(n_dot_l, alpha);
        let f_spec = fresnel_schlick(v_dot_h, vec3<f32>(0.04));
        let spec = f_spec * (d_aniso * g_aniso) / max(4.0 * n_dot_v * n_dot_l, 1e-6);

        let inv_r = 1.0 / clamp(materials[mid].sheen_roughness, 0.05, 1.0);
        let sin_th = sqrt(max(1.0 - n_dot_h * n_dot_h, 0.0));
        let charlie_d = (2.0 + inv_r) * pow(max(sin_th, 1e-4), inv_r) / (2.0 * PI);
        let charlie_v = 1.0 / max(4.0 * (n_dot_l + n_dot_v - n_dot_l * n_dot_v), 1e-4);
        let sheen = materials[mid].sheen_color * (charlie_d * charlie_v);

        let trans = materials[mid].transmission;
        let diff = (vec3<f32>(1.0) - f_spec) * (1.0 - clamp(trans, 0.0, 0.95)) * sm.base_color * sm.ao * INV_PI;
        let p_spec = 0.25;
        let pdf_spec = (ggx_d(n_dot_h, alpha) * n_dot_h) / max(4.0 * v_dot_h, 1e-6);
        let pdf_diff = (1.0 - trans) * n_dot_l * INV_PI;
        return vec4<f32>(diff + spec + sheen, p_spec * pdf_spec + (1.0 - p_spec) * pdf_diff);
    }

    return vec4<f32>(0.0);
}

fn dir_to_hdri_uv(dir: vec3<f32>) -> vec2<f32> {
    let d = normalize(dir);
    let theta = acos(clamp(d.y, -1.0, 1.0));
    let safe_x = select(d.x, 1e-8, abs(d.x) < 1e-8 && abs(d.z) < 1e-8);
    let phi = atan2(d.z, safe_x) + params.wb_params.w;
    let u = phi / (2.0 * PI) - floor(phi / (2.0 * PI));
    let v = clamp(theta / PI, 0.0, 1.0);
    return vec2<f32>(u, v);
}

fn eval_env(dir: vec3<f32>, include_sun: bool) -> vec3<f32> {
    var rad = vec3<f32>(0.0);
    if (params.hdri_params.x != INVALID_ID && params.hdri_fparams.x > 0.0) {
        let uv = dir_to_hdri_uv(dir);
        rad = sample_tex_2d(params.hdri_params.x, uv, 0.0).xyz * params.hdri_fparams.x;
    } else if (params.env_zenith.w > 0.5) {
        if (dir.y >= 0.0) {
            let t = pow(max(clamp(dir.y, 0.0, 1.0), 1e-6), 0.6);
            rad = mix(params.env_horizon.xyz, params.env_zenith.xyz, t);
        } else {
            rad = params.env_horizon.xyz * 0.25;
        }
    }
    if (include_sun && params.env_sun_dir.w > 0.5) {
        if (dot(dir, params.env_sun_dir.xyz) >= params.env_horizon.w) {
            rad = rad + params.env_sun_radiance.xyz;
        }
    }
    return rad;
}

fn pdf_hdri(dir: vec3<f32>) -> f32 {
    if (params.hdri_params.x == INVALID_ID || params.hdri_fparams.x <= 0.0) {
        return 0.0;
    }
    let hw = params.hdri_params.y;
    let hh = params.hdri_params.z;
    let d = normalize(dir);
    let theta = acos(clamp(d.y, -1.0, 1.0));
    let sin_t = max(sin(theta), 1e-5);
    let uv = dir_to_hdri_uv(d);
    let row = min(u32(floor(uv.y * f32(hh))), hh - 1u);
    let col = min(u32(floor(uv.x * f32(hw))), hw - 1u);
    let marg_base = params.hdri_params.w;
    let p_row = max(read_table_f32(marg_base, row + 1u) - read_table_f32(marg_base, row), 0.0);
    let cond_base = params.hdri_params2.x;
    let row_off = row * (hw + 1u);
    let p_col = max(read_table_f32(cond_base, row_off + col + 1u) - read_table_f32(cond_base, row_off + col), 0.0);
    let p_uv = (p_row * f32(hh)) * (p_col * f32(hw));
    return p_uv / (2.0 * PI * PI * sin_t);
}

fn binary_search_cdf_table(base_off: u32, start_idx: u32, count: u32, u: f32) -> u32 {
    var lo: u32 = 0u;
    var hi: u32 = count;
    while (lo + 1u < hi) {
        let mid = (lo + hi) >> 1u;
        if (read_table_f32(base_off, start_idx + mid) <= u) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    return min(lo, count - 1u);
}

fn sample_hdri(u1: f32, u2: f32) -> vec4<f32> {
    let hw = params.hdri_params.y;
    let hh = params.hdri_params.z;
    let marg_base = params.hdri_params.w;
    let cond_base = params.hdri_params2.x;

    let row = binary_search_cdf_table(marg_base, 0u, hh, u1);
    let c0 = read_table_f32(marg_base, row);
    let c1 = read_table_f32(marg_base, row + 1u);
    let p_row = max(c1 - c0, 1e-8);
    let dv = clamp((u1 - c0) / p_row, 0.0, 0.999999);
    let v = (f32(row) + dv) / f32(hh);

    let row_off = row * (hw + 1u);
    let col = binary_search_cdf_table(cond_base, row_off, hw, u2);
    let k0 = read_table_f32(cond_base, row_off + col);
    let k1 = read_table_f32(cond_base, row_off + col + 1u);
    let p_col = max(k1 - k0, 1e-8);
    let du = clamp((u2 - k0) / p_col, 0.0, 0.999999);
    let u = (f32(col) + du) / f32(hw);

    let theta = v * PI;
    let sin_t = sin(theta);
    let phi = u * 2.0 * PI - params.wb_params.w;
    let dir = normalize(vec3<f32>(sin_t * cos(phi), cos(theta), sin_t * sin(phi)));
    let p_uv = (p_row * f32(hh)) * (p_col * f32(hw));
    let pdf = p_uv / (2.0 * PI * PI * max(sin_t, 1e-5));
    return vec4<f32>(dir, pdf);
}

fn sample_cone(axis: vec3<f32>, cos_max: f32, u1: f32, u2: f32) -> vec3<f32> {
    let cos_theta = mix(cos_max, 1.0, u1);
    let sin_theta = sqrt(max(0.0, 1.0 - cos_theta * cos_theta));
    let phi = 2.0 * PI * u2;
    let local_d = vec3<f32>(cos(phi) * sin_theta, sin(phi) * sin_theta, cos_theta);
    return normalize(build_onb(axis) * local_d);
}

fn build_surface_mat(
    tri_idx: u32,
    mat_id: u32,
    u: f32,
    v: f32,
    cone_radius: f32,
    ray_dir: vec3<f32>,
) -> SurfaceMat {
    let w = 1.0 - u - v;
    let interp_n = normalize(triangles[tri_idx].n0 * w + triangles[tri_idx].n1 * u + triangles[tri_idx].n2 * v);
    let n_base = select(-interp_n, interp_n, dot(interp_n, ray_dir) < 0.0);
    let interp_t = triangles[tri_idx].t0 * w + triangles[tri_idx].t1 * u + triangles[tri_idx].t2 * v;
    var T = interp_t - n_base * dot(n_base, interp_t);
    if (dot(T, T) < 1e-8) {
        let up = select(vec3<f32>(1.0, 0.0, 0.0), vec3<f32>(0.0, 0.0, 1.0), abs(n_base.z) < 0.999);
        T = normalize(cross(up, n_base));
    } else {
        T = normalize(T);
    }
    let t_sign = triangles[tri_idx].tangent_sign;
    let B = normalize(cross(n_base, T)) * t_sign;
    let uv = (triangles[tri_idx].uv0 * w + triangles[tri_idx].uv1 * u + triangles[tri_idx].uv2 * v) * materials[mat_id].uv_scale + materials[mat_id].uv_offset;
    let n_dot_v = abs(dot(n_base, ray_dir));

    var n = n_base;
    var hs = vec3<f32>(0.0);
    let h_tex = materials[mat_id].height_tex;
    let b_scale = materials[mat_id].bump_scale;
    let do_height = h_tex != INVALID_ID && abs(b_scale) > 1e-6;
    let hw = select(1.0, f32(max(read_meta_u32(h_tex, 0u), 1u)), do_height);
    let hh = select(1.0, f32(max(read_meta_u32(h_tex, 1u), 1u)), do_height);
    let m_type = materials[mat_id].material_type;
    let m_ior = materials[mat_id].ior;
    var T_o = T;
    var B_o = B;
    var base_color = materials[mat_id].base_color;
    var uv_alb = uv;
    var sample_alb = materials[mat_id].albedo_tex != INVALID_ID;
    var eye_mask = 0u;
    var eye_limbus_scale = 1.0;
    var rough = materials[mat_id].roughness;
    var metallic = materials[mat_id].metallic;
    var ao = 1.0;
    var emission = materials[mat_id].emission;
    let orm = (materials[mat_id].flags & MAT_FLAG_ORM_PACKED) != 0u;

    for (var tap: u32 = 0u; tap < 9u; tap = tap + 1u) {
        if (tap == 4u) {
            if (do_height) {
                let du = (hs.y - hs.x) * b_scale * 8.0;
                let dv = (hs.z - hs.x) * b_scale * 8.0;
                n = normalize(n - T * du - B * dv);
            }
            T_o = T - n * dot(n, T);
            if (dot(T_o, T_o) < 1e-8) {
                let up = select(vec3<f32>(1.0, 0.0, 0.0), vec3<f32>(0.0, 0.0, 1.0), abs(n.z) < 0.999);
                T_o = normalize(cross(up, n));
            } else {
                T_o = normalize(T_o);
            }
            B_o = normalize(cross(n, T_o)) * t_sign;
            if (m_type == MAT_EYE) {
                let iris_r = materials[mat_id].eye_iris_radius;
                let r_outer = length(uv - vec2<f32>(0.5, 0.5));
                if (r_outer < iris_r) {
                    eye_mask = eye_mask | 1u;
                    let eta = 1.0 / max(m_ior, 1.01);
                    let refr = refract(ray_dir, n, eta);
                    uv_alb = uv + vec2<f32>(dot(refr, T_o), dot(refr, B_o)) * materials[mat_id].transmission;
                    if (length(uv_alb - vec2<f32>(0.5, 0.5)) < materials[mat_id].eye_pupil_radius) {
                        eye_mask = eye_mask | 2u;
                        sample_alb = false;
                        base_color = vec3<f32>(0.015, 0.015, 0.018);
                    }
                    eye_limbus_scale = mix(1.0, 0.45, smoothstep(iris_r * 0.85, iris_r, r_outer));
                }
            }
        }

        var tid = INVALID_ID;
        var suv = uv;
        if (tap == 0u) {
            tid = materials[mat_id].normal_tex;
        } else if (tap < 4u) {
            if (do_height) {
                tid = h_tex;
                if (tap == 2u) { suv = uv + vec2<f32>(1.0 / hw, 0.0); }
                else if (tap == 3u) { suv = uv + vec2<f32>(0.0, 1.0 / hh); }
            }
        } else if (tap == 4u && sample_alb) {
            tid = materials[mat_id].albedo_tex;
            suv = uv_alb;
        } else if (tap == 5u) {
            tid = materials[mat_id].roughness_tex;
        } else if (tap == 6u) {
            tid = materials[mat_id].metallic_tex;
        } else if (tap == 7u) {
            tid = materials[mat_id].ao_tex;
        } else if (tap == 8u) {
            tid = materials[mat_id].emissive_tex;
        }

        if (tid == INVALID_ID) {
            continue;
        }
        let tl = tex_lod_for_cone(tid, cone_radius, n_dot_v);
        let sv = sample_tex_2d(tid, suv, tl);
        if (tap == 0u) {
            let nm = sv.xyz * 2.0 - vec3<f32>(1.0);
            let n_str = materials[mat_id].normal_strength;
            let ts = normalize(vec3<f32>(nm.x * n_str, nm.y * n_str, max(nm.z, 0.02)));
            n = normalize(T * ts.x + B * ts.y + n_base * ts.z);
        } else if (tap == 1u) {
            hs.x = sv.x;
        } else if (tap == 2u) {
            hs.y = sv.x;
        } else if (tap == 3u) {
            hs.z = sv.x;
        } else if (tap == 4u) {
            base_color = base_color * sv.xyz;
        } else if (tap == 5u) {
            rough = rough * select(sv.x, sv.y, orm);
        } else if (tap == 6u) {
            metallic = metallic * select(sv.x, sv.z, orm);
        } else if (tap == 7u) {
            ao = mix(1.0, sv.x, clamp(materials[mat_id].ao_strength, 0.0, 1.0));
        } else {
            emission = emission * sv.xyz;
        }
    }
    base_color = base_color * eye_limbus_scale;

    var sm: SurfaceMat;
    sm.brdf.base_color = base_color;
    sm.brdf.roughness = rough;
    sm.brdf.metallic = metallic;
    sm.brdf.ao = ao;
    sm.brdf.tangent = T_o;
    sm.brdf.ior = m_ior;
    sm.brdf.packed_meta = (mat_id & 0xFFFFu)
        | ((m_type & 0xFu) << 16u)
        | ((eye_mask & 0x3u) << 20u)
        | (select(0u, 1u, t_sign < 0.0) << 22u);
    sm.emission = emission;
    sm.normal = n;
    return sm;
}

struct PathSampleOut {
    radiance: vec3<f32>,
    rays: u32,
};

fn trace_path(
    px: u32,
    py: u32,
    sample_idx: u32,
) -> PathSampleOut {
    var rng = init_rng(px, py, sample_idx, params.rng_params.x);

    let width = f32(params.img_params.x);
    let height = f32(params.img_params.y);
    let jx = rand_f32(&rng);
    let jy = rand_f32(&rng);
    let ndc_x = ((f32(px) + jx) / width) * 2.0 - 1.0;
    let ndc_y = 1.0 - ((f32(py) + jy) / height) * 2.0;

    let half_h = tan(params.cam_origin.w * 0.5);
    let half_w = half_h * params.cam_up.w;
    let pinhole_dir = normalize(
        params.cam_forward.xyz
            + params.cam_right.xyz * (ndc_x * half_w)
            + params.cam_up.xyz * (ndc_y * half_h)
    );

    var cur_orig = params.cam_origin.xyz;
    var cur_dir = pinhole_dir;
    let aperture = params.cam_forward.w;
    if (aperture > 0.0) {
        let disk = sample_concentric_disk(rand_f32(&rng), rand_f32(&rng)) * aperture;
        let focus_pt = cur_orig + pinhole_dir * params.cam_right.w;
        cur_orig = cur_orig + params.cam_right.xyz * disk.x + params.cam_up.xyz * disk.y;
        cur_dir = normalize(focus_pt - cur_orig);
    }
    var cur_max_t = T_MAX_INF;

    var out: PathSampleOut;
    out.radiance = vec3<f32>(0.0);
    out.rays = 0u;

    var radiance = vec3<f32>(0.0);
    var throughput = vec3<f32>(1.0);
    var prev_was_delta = true;
    var prev_bsdf_pdf = 1.0;
    var cone_angle = (2.0 * half_h) / max(height, 1.0);
    var cone_dist = 0.0;

    let max_bounces = min(params.img_params.w, 250u);
    let max_diel_bounces = 8u;
    let num_lights = params.scene_counts.w;
    let max_steps = (max_bounces + max_diel_bounces) * 4u + 1u;

    // Bits 0..7: bounce, 8..15: diel_bounces, 16..19: shadow_lpass, 20: shadow_mode
    var step_ctr: u32 = 0u;
    var med_pair: u32 = 0xFFFFFFFFu;
    var med_enter_dist: f32 = 0.0;
    var shadow_contrib = vec3<f32>(0.0);
    var hit_pos_s = vec3<f32>(0.0);
    var hit_n_s = vec3<f32>(0.0);
    var hit_wo_s = vec3<f32>(0.0);
    var hit_sm_s: BrdfMat;
    var saved_dir = vec3<f32>(0.0);
    var saved_g1: f32 = 0.0;
    var saved_rng: u32 = 0u;

    for (var step: u32 = 0u; step < max_steps; step = step + 1u) {
        if ((step_ctr & 0xFFu) >= max_bounces) {
            break;
        }

        // Unified single BVH traversal + alpha/dielectric-shadow continuation loop
        var hit = HitInfo(false, cur_max_t, 0.0, 0.0, 0u);
        var hit_opaque = false;
        var seg_orig = cur_orig;
        var rem_t = cur_max_t;
        var shadow_tr = vec3<f32>(1.0);
        // Low 16 bits: active interior shadow dielectric mat_id, high 16 bits: exited mat_id for Beer-Lambert
        var s_mats: u32 = INVALID_ID;
        var s_abs_d: f32 = 0.0;
        let shadow_in = (step_ctr & 0x00100000u) != 0u;
        let max_alpha = select(9u, 8u, shadow_in);
        for (var a_step: u32 = 0u; a_step < max_alpha; a_step = a_step + 1u) {
            if (rem_t <= EPS_HIT) { break; }
            let est_cone_r = select(max((cone_dist + 1.0) * cone_angle, 1e-4), 0.02, shadow_in);
            out.rays = out.rays + 1u;
            let cand = bvh_intersect(seg_orig, cur_dir, rem_t, shadow_in);
            hit = cand;
            if (!cand.hit) { break; }
            let smid = triangles[cand.tri_idx].material_id;
            let s_in_cur = s_mats & 0xFFFFu;
            if (s_in_cur != 0xFFFFu) {
                s_abs_d = s_abs_d + cand.t;
            }
            if (shadow_in && materials[smid].material_type == MAT_DIELECTRIC) {
                // Smooth solid refraction is already sampled by BSDF continuation.
                if ((materials[smid].flags & MAT_FLAG_THIN_WALLED) == 0u && abs(materials[smid].ior - 1.0) > 1e-6
                    && materials[smid].roughness_tex == INVALID_ID && materials[smid].roughness <= 0.025) {
                    hit_opaque = true;
                    break;
                }
                let ior_s = max(materials[smid].ior, 1.01);
                let gn = normalize(cross(triangles[cand.tri_idx].e1, triangles[cand.tri_idx].e2));
                let cos_s = clamp(abs(dot(cur_dir, gn)), 0.0, 1.0);
                let r0_s = (ior_s - 1.0) / (ior_s + 1.0);
                let r0 = r0_s * r0_s;
                let fs = r0 + (1.0 - r0) * pow(1.0 - cos_s, 5.0);
                if ((materials[smid].flags & MAT_FLAG_THIN_WALLED) != 0u) {
                    shadow_tr = shadow_tr * (1.0 - fs) * materials[smid].base_color;
                } else if (dot(cur_dir, gn) < 0.0) {
                    shadow_tr = shadow_tr * (1.0 - fs);
                    s_mats = (s_mats & 0xFFFF0000u) | (smid & 0xFFFFu);
                } else {
                    if (s_in_cur == (smid & 0xFFFFu)) {
                        s_mats = ((smid & 0xFFFFu) << 16u) | 0xFFFFu;
                    }
                    shadow_tr = shadow_tr * (1.0 - fs);
                }
                if (max(shadow_tr.x, max(shadow_tr.y, shadow_tr.z)) < 1e-3) {
                    hit_opaque = true;
                    break;
                }
            } else {
                if (!shadow_in) {
                    cone_dist = cone_dist + cand.t;
                }
                if (hit_is_opaque(cand.tri_idx, cand.u, cand.v, est_cone_r, &rng) || (!shadow_in && a_step == 8u)) {
                    hit_opaque = true;
                    break;
                }
            }
            let adv = cand.t + EPS_HIT;
            seg_orig = seg_orig + cur_dir * adv;
            if (shadow_in) {
                rem_t = rem_t - adv;
            }
        }

        if (shadow_in) {
            if (!hit_opaque) {
                let s_abs_mat = (s_mats >> 16u) & 0xFFFFu;
                if (s_abs_mat != 0xFFFFu) {
                    shadow_tr = shadow_tr * exp(-dielectric_sigma_a(s_abs_mat) * s_abs_d);
                }
                radiance = radiance + shadow_contrib * shadow_tr;
            }
        } else {
            if (!hit_opaque) {
                let has_hdri = params.hdri_params.x != INVALID_ID && params.hdri_fparams.x > 0.0;
                let env_base = eval_env(cur_dir, false);
                let sun_hit = params.env_sun_dir.w > 0.5 && dot(cur_dir, params.env_sun_dir.xyz) >= params.env_horizon.w;
                if (prev_was_delta || (params.env_sun_dir.w < 0.5 && !has_hdri)) {
                    let env_full = env_base + select(vec3<f32>(0.0), params.env_sun_radiance.xyz, sun_hit);
                    radiance = radiance + throughput * env_full;
                    if (params.lut_params.w != 0u && (step_ctr & 0xFFFFu) == 0u) {
                        let aov_idx = params.img_params.x * params.img_params.y + py * params.img_params.x + px;
                        accum_buffers[aov_idx] = accum_buffers[aov_idx] + vec4<f32>(clamp(env_full, vec3<f32>(0.0), vec3<f32>(1.0)), 0.0);
                    }
                } else {
                    var sky_contrib = env_base;
                    if (has_hdri) {
                        let p_hdri = pdf_hdri(cur_dir);
                        let w_bsdf = power_heuristic(prev_bsdf_pdf, p_hdri);
                        sky_contrib = env_base * w_bsdf;
                    }
                    var sun_contrib = vec3<f32>(0.0);
                    if (sun_hit) {
                        let omega = max(2.0 * PI * (1.0 - params.env_horizon.w), 1e-7);
                        let pdf_sun = 1.0 / omega;
                        let w_bsdf = power_heuristic(prev_bsdf_pdf, pdf_sun);
                        sun_contrib = params.env_sun_radiance.xyz * w_bsdf;
                    }
                    radiance = radiance + throughput * (sky_contrib + sun_contrib);
                    if (params.lut_params.w != 0u && (step_ctr & 0xFFFFu) == 0u) {
                        let env_full = env_base + select(vec3<f32>(0.0), params.env_sun_radiance.xyz, sun_hit);
                        let aov_idx = params.img_params.x * params.img_params.y + py * params.img_params.x + px;
                        accum_buffers[aov_idx] = accum_buffers[aov_idx] + vec4<f32>(clamp(env_full, vec3<f32>(0.0), vec3<f32>(1.0)), 0.0);
                    }
                }
                break;
            }

            let hit_pos = seg_orig + cur_dir * hit.t;
            let mat_id = triangles[hit.tri_idx].material_id;
            let w = 1.0 - hit.u - hit.v;
            let interp_n = normalize(triangles[hit.tri_idx].n0 * w + triangles[hit.tri_idx].n1 * hit.u + triangles[hit.tri_idx].n2 * hit.v);
            let geom_n = normalize(cross(triangles[hit.tri_idx].e1, triangles[hit.tri_idx].e2));
            let front_face = dot(cur_dir, geom_n) < 0.0;

            let sm = build_surface_mat(hit.tri_idx, mat_id, hit.u, hit.v, cone_dist * cone_angle, cur_dir);
            let n = sm.normal;
            let bm = sm.brdf;
            let mat_type = (bm.packed_meta >> 16u) & 0xFu;
            cone_angle = max(cone_angle, bm.roughness * 0.25);

            if (params.lut_params.w != 0u && (step_ctr & 0xFFFFu) == 0u) {
                let px_cnt = params.img_params.x * params.img_params.y;
                let pidx = py * params.img_params.x + px;
                let alb = select(bm.base_color, clamp(sm.emission, vec3<f32>(0.0), vec3<f32>(1.0)), mat_type == MAT_EMISSIVE);
                accum_buffers[px_cnt + pidx] = accum_buffers[px_cnt + pidx] + vec4<f32>(alb, 1.0);
                accum_buffers[2u * px_cnt + pidx] = accum_buffers[2u * px_cnt + pidx] + vec4<f32>(n, cone_dist);
            }

            if (mat_type == MAT_EMISSIVE) {
                let light_id = triangles[hit.tri_idx].light_id;
                if (prev_was_delta || light_id == INVALID_ID || num_lights == 0u) {
                    radiance = radiance + throughput * sm.emission;
                } else {
                    let l_area = lights[light_id].area;
                    let cos_light = abs(dot(geom_n, -cur_dir));
                    if (cos_light > 1e-6 && l_area > 1e-8) {
                        let pdf_light = (hit.t * hit.t) / (cos_light * l_area * f32(num_lights));
                        let w_bsdf = power_heuristic(prev_bsdf_pdf, pdf_light);
                        radiance = radiance + throughput * sm.emission * w_bsdf;
                    }
                }
                break;
            }

            if (materials[mat_id].emissive_tex != INVALID_ID || dot(sm.emission, sm.emission) > 1e-8) {
                radiance = radiance + throughput * sm.emission;
            }

            let wo = -cur_dir;

            if (mat_type == MAT_DIELECTRIC) {
                var n_eff = select(-interp_n, interp_n, front_face);
                if (dot(wo, n_eff) <= 1e-4) {
                    n_eff = select(-geom_n, geom_n, front_face);
                }
                if (dot(wo, n_eff) <= 1e-4) {
                    n_eff = normalize(n_eff + wo * (1e-3 - dot(wo, n_eff)));
                }
                let mat_ior = max(bm.ior, 1.01);
                let mat_flags = materials[mat_id].flags;
                let is_thin = (mat_flags & MAT_FLAG_THIN_WALLED) != 0u;
                let mat_prio = (mat_flags >> MAT_FLAG_DIELECTRIC_PRIO_SHIFT) & 0xFFu;
                var m0 = med_pair & 0xFFFFu;
                var m1 = (med_pair >> 16u) & 0xFFFFu;
                let top_mid = select(m0, m1, m1 != 0xFFFFu);

                var skip_interface = false;
                var eta = 1.0;
                if (is_thin) {
                    eta = 1.0 / mat_ior;
                } else if (front_face) {
                    if (top_mid != 0xFFFFu) {
                        let cur_prio = (materials[top_mid].flags >> MAT_FLAG_DIELECTRIC_PRIO_SHIFT) & 0xFFu;
                        if (mat_prio < cur_prio) {
                            skip_interface = true;
                            if (m1 == 0xFFFFu && mat_id < 0xFFFFu) {
                                med_pair = (mat_id & 0xFFFFu) | (m0 << 16u);
                            }
                        } else {
                            eta = max(materials[top_mid].ior, 1.01) / mat_ior;
                        }
                    } else {
                        eta = 1.0 / mat_ior;
                    }
                } else {
                    if (m1 == mat_id) {
                        var next_ior = 1.0;
                        if (m0 != 0xFFFFu) {
                            next_ior = max(materials[m0].ior, 1.01);
                        }
                        eta = max(materials[m1].ior, 1.01) / next_ior;
                    } else if (m0 == mat_id) {
                        if (m1 != 0xFFFFu) {
                            let top_prio = (materials[m1].flags >> MAT_FLAG_DIELECTRIC_PRIO_SHIFT) & 0xFFu;
                            if (mat_prio < top_prio) {
                                skip_interface = true;
                                med_pair = (m1 & 0xFFFFu) | 0xFFFF0000u;
                            } else {
                                eta = max(materials[m0].ior, 1.01) / max(materials[m1].ior, 1.01);
                            }
                        } else {
                            eta = max(materials[m0].ior, 1.01);
                        }
                    } else if (m0 == 0xFFFFu) {
                        eta = mat_ior;
                    } else {
                        skip_interface = true;
                    }
                }

                if (!is_thin && top_mid != 0xFFFFu) {
                    let travel_t = max(cone_dist - med_enter_dist, 0.0);
                    throughput = throughput * exp(-dielectric_sigma_a(top_mid) * min(travel_t, 1e4));
                }

                var need_nee_diel = false;
                var nee_rng = rng;
                if (skip_interface) {
                    cur_orig = hit_pos + cur_dir * EPS_HIT;
                    med_enter_dist = cone_dist;
                    prev_was_delta = true;
                } else if (is_thin) {
                    let cos_i = clamp(dot(wo, n_eff), 0.0, 1.0);
                    let f_val = eval_dielectric_fresnel(cos_i, eta);
                    if (rand_f32(&rng) < f_val) {
                        cur_dir = normalize(reflect(-wo, n_eff));
                        cur_orig = hit_pos + n_eff * EPS_HIT;
                    } else {
                        cur_orig = hit_pos - n_eff * EPS_HIT;
                        throughput = throughput * bm.base_color;
                    }
                    prev_was_delta = true;
                } else {
                    need_nee_diel = bm.roughness > 0.08;
                    if (need_nee_diel) {
                        nee_rng = rng;
                        if (num_lights > 0u) {
                            let _d0 = rand_f32(&rng);
                            let _d1 = rand_f32(&rng);
                            let _d2 = rand_f32(&rng);
                        }
                        if (params.env_sun_dir.w > 0.5) {
                            let _d3 = rand_f32(&rng);
                            let _d4 = rand_f32(&rng);
                        }
                        if (params.hdri_params.x != INVALID_ID && params.hdri_fparams.x > 0.0) {
                            let _d5 = rand_f32(&rng);
                            let _d6 = rand_f32(&rng);
                        }
                    }
                    let is_rough = bm.roughness > 0.025;
                    let rough = clamp(bm.roughness, 0.025, 1.0);
                    let alpha = rough * rough;
                    var m = n_eff;
                    if (is_rough) {
                        m = sample_ggx_vndf(n_eff, wo, alpha, rand_f32(&rng), rand_f32(&rng));
                    }
                    let wo_dot_m = clamp(dot(wo, m), 0.0, 1.0);
                    let sin2_t = eta * eta * max(0.0, 1.0 - wo_dot_m * wo_dot_m);
                    let f_val = eval_dielectric_fresnel(wo_dot_m, eta);
                    // Drawn before the test, because `||` skips its right side and the CPU and ray-query
                    // tracers always use up this number.
                    let r_f = rand_f32(&rng);
                    var g1_signed = 1.0;
                    if (sin2_t >= 1.0 || r_f < f_val) {
                        let wi = normalize(reflect(-wo, m));
                        let n_dot_l = dot(n_eff, wi);
                        if (is_rough) {
                            g1_signed = select(min(ggx_g1(n_dot_l, alpha), 1.0), 0.0, n_dot_l <= 0.0);
                        }
                        cur_dir = wi;
                        cur_orig = hit_pos + n_eff * EPS_HIT;
                        if (top_mid != 0xFFFFu) {
                            med_enter_dist = cone_dist;
                        }
                    } else {
                        let cos_t = sqrt(max(0.0, 1.0 - sin2_t));
                        let wi = normalize(-wo * eta + m * (eta * wo_dot_m - cos_t));
                        let n_dot_l = -dot(n_eff, wi);
                        g1_signed = -1.0;
                        if (is_rough) {
                            g1_signed = select(-min(ggx_g1(n_dot_l, alpha), 1.0), 0.0, n_dot_l <= 0.0);
                        }
                        cur_dir = wi;
                        cur_orig = hit_pos - n_eff * EPS_HIT;
                        med_enter_dist = cone_dist;
                        if (front_face) {
                            if (m0 == 0xFFFFu) {
                                m0 = mat_id & 0xFFFFu;
                            } else if (mat_id != m0) {
                                m1 = mat_id & 0xFFFFu;
                            }
                        } else {
                            if (m1 == mat_id) {
                                m1 = 0xFFFFu;
                            } else if (m0 == mat_id) {
                                m0 = m1;
                                m1 = 0xFFFFu;
                            }
                        }
                        med_pair = (m0 & 0xFFFFu) | ((m1 & 0xFFFFu) << 16u);
                    }
                    prev_was_delta = !need_nee_diel;
                    if (need_nee_diel) {
                        saved_dir = cur_dir;
                        saved_g1 = g1_signed;
                        saved_rng = rng;
                        rng = nee_rng;
                        hit_pos_s = hit_pos;
                        hit_n_s = n_eff;
                        hit_wo_s = wo;
                        hit_sm_s = bm;
                        step_ctr = (step_ctr & 0xFFFFu) | 0x00100000u;
                    } else {
                        let gw = abs(g1_signed);
                        if (gw <= 0.0) { break; }
                        throughput = throughput * gw;
                    }
                }
                if (!need_nee_diel) {
                    cur_max_t = T_MAX_INF;
                    prev_bsdf_pdf = 1.0;
                    if (((step_ctr >> 8u) & 0xFFu) < max_diel_bounces) {
                        step_ctr = step_ctr + 0x100u;
                    } else {
                        step_ctr = step_ctr + 1u;
                    }
                    step_ctr = step_ctr & 0xFFEFFFFFu;
                }
            } else {
                hit_pos_s = hit_pos;
                hit_n_s = n;
                hit_wo_s = wo;
                hit_sm_s = bm;
                step_ctr = (step_ctr & 0xFFFFu) | 0x00100000u;
            }
        }

        // Single eval_brdf_and_pdf site serving NEE passes (0..2) and indirect bounce (3).
        if ((step_ctr & 0x00100000u) != 0u) {
            var path_done = false;
            let hit_mt = (hit_sm_s.packed_meta >> 16u) & 0xFu;
            let hit_mid = hit_sm_s.packed_meta & 0xFFFFu;
            let allow_back = hit_mt == MAT_HAIR
                || (hit_mt == MAT_CLOTH && materials[hit_mid].transmission > 0.0)
                || (hit_mt == MAT_DIELECTRIC && hit_sm_s.roughness > 0.08);

            while (((step_ctr >> 16u) & 0xFu) < 4u) {
                let lpass = (step_ctr >> 16u) & 0xFu;
                step_ctr = step_ctr + 0x10000u;
                var valid = false;
                var wi = vec3<f32>(0.0);
                var shadow_dist = T_MAX_INF;
                var pdf_light = 0.0;
                var light_rad = vec3<f32>(0.0);
                var ray_sign = 1.0;

                if (lpass == 0u && num_lights > 0u) {
                    let light_pick = min(u32(rand_f32(&rng) * f32(num_lights)), num_lights - 1u);
                    let light = lights[light_pick];
                    let r1 = rand_f32(&rng);
                    let r2 = rand_f32(&rng);
                    let sr1 = sqrt(r1);
                    let light_pt = light.p0 + light.e1 * (sr1 * (1.0 - r2)) + light.e2 * (sr1 * r2);
                    let to_light = light_pt - hit_pos_s;
                    let dist2 = dot(to_light, to_light);
                    let dist = sqrt(max(dist2, 1e-12));
                    if (dist > 1e-4) {
                        wi = to_light / dist;
                        let light_n = normalize(cross(light.e1, light.e2));
                        let cos_light = abs(dot(light_n, -wi));
                        if (cos_light > 1e-6 && light.area > 1e-8) {
                            pdf_light = dist2 / (cos_light * light.area * f32(num_lights));
                            shadow_dist = dist - 2.0 * EPS_HIT;
                            light_rad = light.emission;
                            valid = pdf_light > 1e-8;
                        }
                    }
                } else if (lpass == 1u && params.env_sun_dir.w > 0.5) {
                    let cos_max = params.env_horizon.w;
                    wi = sample_cone(params.env_sun_dir.xyz, cos_max, rand_f32(&rng), rand_f32(&rng));
                    pdf_light = 1.0 / max(2.0 * PI * (1.0 - cos_max), 1e-7);
                    light_rad = params.env_sun_radiance.xyz;
                    valid = true;
                } else if (lpass == 2u && params.hdri_params.x != INVALID_ID && params.hdri_fparams.x > 0.0) {
                    let s = sample_hdri(rand_f32(&rng), rand_f32(&rng));
                    wi = s.xyz;
                    pdf_light = s.w;
                    light_rad = eval_env(wi, false);
                    valid = pdf_light > 1e-8;
                } else if (lpass == 3u) {
                    if (hit_mt == MAT_DIELECTRIC) {
                        step_ctr = step_ctr & 0xFFEFFFFFu;
                        rng = saved_rng;
                        let gw = abs(saved_g1);
                        if (gw <= 0.0) {
                            path_done = true;
                            break;
                        }
                        let s_sign = select(-1.0, 1.0, saved_g1 > 0.0);
                        throughput = throughput * gw;
                        cur_orig = hit_pos_s + hit_n_s * (EPS_HIT * s_sign);
                        cur_dir = saved_dir;
                        cur_max_t = T_MAX_INF;
                        prev_bsdf_pdf = 1.0;
                        if (((step_ctr >> 8u) & 0xFFu) < max_diel_bounces) {
                            step_ctr = step_ctr + 0x100u;
                        } else {
                            step_ctr = step_ctr + 1u;
                        }
                        break;
                    }
                    valid = true;
                    var samp_ggx = false;
                    var samp_alpha = 0.0;
                    var samp_n = hit_n_s;
                    if (hit_mt == MAT_METALLIC_ROUGHNESS) {
                        let rough = clamp(hit_sm_s.roughness, 0.02, 1.0);
                        let metallic = clamp(hit_sm_s.metallic, 0.0, 1.0);
                        let p_spec = clamp(mix(0.25, 1.0, metallic), 0.25, 1.0);
                        if (rand_f32(&rng) < p_spec) {
                            samp_ggx = true;
                            samp_alpha = rough * rough;
                        }
                    } else if (hit_mt == MAT_SKIN) {
                        let a1 = clamp(hit_sm_s.roughness, 0.04, 1.0);
                        let a2 = clamp(materials[hit_mid].coat_roughness, 0.15, 0.95);
                        if (rand_f32(&rng) < 0.28) {
                            samp_ggx = true;
                            samp_alpha = select(a1 * a1, a2 * a2, rand_f32(&rng) < materials[hit_mid].specular_lobe_mix);
                        }
                    } else if (hit_mt == MAT_EYE) {
                        let alpha_c = clamp(materials[hit_mid].coat_roughness, 0.01, 0.25);
                        if (rand_f32(&rng) < 0.45) {
                            samp_ggx = true;
                            samp_alpha = alpha_c * alpha_c;
                        }
                    } else if (hit_mt == MAT_HAIR) {
                        samp_n = select(-hit_n_s, hit_n_s, rand_f32(&rng) < 0.65);
                    } else if (hit_mt == MAT_CLOTH) {
                        let rough = clamp(hit_sm_s.roughness, 0.04, 1.0);
                        let trans = materials[hit_mid].transmission;
                        // Drawn before the test, as above.
                        let r_trans = rand_f32(&rng);
                        if (trans > 0.0 && r_trans < trans) {
                            samp_n = -hit_n_s;
                            ray_sign = -1.0;
                        } else if (rand_f32(&rng) < 0.25) {
                            samp_ggx = true;
                            samp_alpha = rough * rough;
                        }
                    }
                    if (samp_ggx) {
                        let h = sample_ggx_half_vector(samp_n, samp_alpha, rand_f32(&rng), rand_f32(&rng));
                        wi = reflect(-hit_wo_s, h);
                    } else {
                        wi = sample_cosine_hemisphere(samp_n, rand_f32(&rng), rand_f32(&rng));
                        if (hit_mt == MAT_HAIR) {
                            ray_sign = select(-1.0, 1.0, dot(hit_n_s, wi) >= 0.0);
                        }
                    }
                }

                if (valid) {
                    let cos_raw = dot(hit_n_s, wi);
                    let eval_res = eval_brdf_and_pdf(hit_sm_s, hit_n_s, hit_wo_s, wi);
                    let pdf_bsdf = eval_res.w;
                    if (lpass < 3u) {
                        let cos_surf = select(cos_raw, max(abs(cos_raw), 0.15), allow_back);
                        if (cos_surf > 0.0 && pdf_bsdf > 1e-8) {
                            let s_sign = select(-1.0, 1.0, cos_raw >= 0.0);
                            let w_mis = power_heuristic(pdf_light, pdf_bsdf);
                            let c = throughput * eval_res.xyz * light_rad * (cos_surf * w_mis / pdf_light);
                            if (shadow_dist <= EPS_HIT) {
                                radiance = radiance + c;
                            } else {
                                shadow_contrib = c;
                                cur_orig = hit_pos_s + hit_n_s * (EPS_HIT * s_sign);
                                cur_dir = wi;
                                cur_max_t = shadow_dist;
                                break;
                            }
                        }
                    } else {
                        step_ctr = step_ctr & 0xFFEFFFFFu;
                        var cos_w = cos_raw;
                        if (hit_mt == MAT_HAIR) {
                            cos_w = max(abs(cos_w), 0.15);
                        } else if (ray_sign < 0.0) {
                            cos_w = -cos_w;
                        }
                        if (cos_w <= 0.0 || pdf_bsdf <= 1e-7) {
                            path_done = true;
                            break;
                        }
                        throughput = throughput * (eval_res.xyz * cos_w / pdf_bsdf);
                        cur_orig = hit_pos_s + hit_n_s * (EPS_HIT * ray_sign);
                        cur_dir = wi;
                        cur_max_t = T_MAX_INF;
                        prev_was_delta = false;
                        prev_bsdf_pdf = pdf_bsdf;
                        step_ctr = step_ctr + 1u;
                        if ((step_ctr & 0xFFu) >= 2u) {
                            let p_survive = clamp(max(throughput.x, max(throughput.y, throughput.z)), 0.05, 0.95);
                            if (rand_f32(&rng) > p_survive) {
                                path_done = true;
                                break;
                            }
                            throughput = throughput / p_survive;
                        }
                        break;
                    }
                }
            }
            if (path_done) {
                break;
            }
        }
    }

    out.radiance = max(radiance, vec3<f32>(0.0));
    return out;
}

@compute @workgroup_size(8, 8, 1)
fn main(
    @builtin(global_invocation_id) gid: vec3<u32>,
    @builtin(local_invocation_index) local_idx: u32,
    @builtin(workgroup_id) group: vec3<u32>,
    @builtin(num_workgroups) groups: vec3<u32>,
) {
    let width = params.img_params.x;
    let height = params.img_params.y;
    var local_rays: u32 = 0u;

    if (gid.x < width && gid.y < height) {
        let px_count = width * height;
        let px_idx = gid.y * width + gid.x;
        let samples_per_dispatch = params.img_params.z;
        let sample_offset = params.rng_params.y;
        let reset_accum = params.rng_params.z;
        let aov_enabled = params.lut_params.w != 0u;

        if (aov_enabled && reset_accum != 0u) {
            accum_buffers[px_count + px_idx] = vec4<f32>(0.0);
            accum_buffers[2u * px_count + px_idx] = vec4<f32>(0.0);
        }

        var sum_rgb = vec3<f32>(0.0);
        for (var s: u32 = 0u; s < samples_per_dispatch; s = s + 1u) {
            let p_out = trace_path(gid.x, gid.y, sample_offset + s);
            sum_rgb = sum_rgb + p_out.radiance;
            local_rays = local_rays + p_out.rays;
        }
        var prev_w = 0.0;
        if (reset_accum == 0u) {
            let prev = accum_buffers[px_idx];
            sum_rgb = sum_rgb + prev.xyz;
            prev_w = prev.w;
        }
        let total_samples = prev_w + f32(samples_per_dispatch);
        accum_buffers[px_idx] = vec4<f32>(sum_rgb, total_samples);
        if (width == 0xFFFFFFFFu) {
            out_rgba8[0] = 0u;
        }
    }

    // See the rt-ray-stats allocation in compute_rt.rs for the
    // validation errors this avoids. Use one storage slice per group, including zeroes
    // for edge lanes, and read back only the compact prefix of group totals.
    let index = group.y * groups.x + group.x;
    let base = groups.x * groups.y + index * 63u;
    if (local_idx != 0u) {
        ray_stats[base + local_idx - 1u] = local_rays;
    }
    storageBarrier();
    if (local_idx == 0u) {
        for (var i = 0u; i < 63u; i++) {
            local_rays += ray_stats[base + i];
        }
        ray_stats[index] = local_rays;
    }
}
