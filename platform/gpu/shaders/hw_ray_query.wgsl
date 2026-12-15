// Hardware Ray Query Path-Tracer (VK_KHR_acceleration_structure + VK_KHR_ray_query via wgpu 24).
//
// Notes on wgpu 24.0.5 / naga 24.0.0 limits:
// - `naga` requires `var rq: ray_query;` to be a direct local variable in each function that invokes
//   `rayQueryInitialize` / `rayQueryProceed` / `rayQueryGetCommittedIntersection` (passing `&rq` to
//   helper functions triggers `InvalidRayQueryExpression` during validation).
// - `naga 24.0.0` does not expose `rayQueryConfirmIntersection` or `rayQueryGenerateIntersection`,
//   so BLAS triangle geometries use `AccelerationStructureGeometryFlags::OPAQUE` and alpha-cutout /
//   stochastic opacity is evaluated via bounded ray-continuation loops in this shader.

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
    cam_origin: vec4<f32>,
    cam_forward: vec4<f32>,
    cam_right: vec4<f32>,
    cam_up: vec4<f32>,
    env_zenith: vec4<f32>,
    env_horizon: vec4<f32>,
    env_sun_dir: vec4<f32>,
    env_sun_radiance: vec4<f32>,
    wb_params: vec4<f32>,
    hdri_fparams: vec4<f32>,
    img_params: vec4<u32>,
    rng_params: vec4<u32>,
    scene_counts: vec4<u32>,
    lut_params: vec4<u32>,
    lut_shaper: vec4<f32>,
    lut_domain_min: vec4<f32>,
    lut_domain_max: vec4<f32>,
    atlas_offsets: vec4<u32>,
    hdri_params: vec4<u32>,
    hdri_params2: vec4<u32>,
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

struct GpuRtInstance {
    row0: vec4<f32>,
    row1: vec4<f32>,
    row2: vec4<f32>,
    inv_t_row0: vec4<f32>,
    inv_t_row1: vec4<f32>,
    inv_t_row2: vec4<f32>,
};

struct HitInfo {
    hit: bool,
    t: f32,
    u: f32,
    v: f32,
    tri_idx: u32,
    inst_idx: u32,
};

struct SurfaceMat {
    base_color: vec3<f32>,
    emission: vec3<f32>,
    roughness: f32,
    metallic: f32,
    ior: f32,
    ao: f32,
    material_type: u32,
    subsurface_color: vec3<f32>,
    subsurface_weight: f32,
    subsurface_radius: vec3<f32>,
    anisotropy: f32,
    sheen_color: vec3<f32>,
    sheen_roughness: f32,
    coat_weight: f32,
    coat_roughness: f32,
    specular_lobe_mix: f32,
    transmission: f32,
    flags: u32,
    hair_shift: f32,
    hair_azimuthal_roughness: f32,
    eye_iris_radius: f32,
    eye_pupil_radius: f32,
    tangent: vec3<f32>,
    bitangent: vec3<f32>,
    uv: vec2<f32>,
    is_iris: bool,
    is_pupil: bool,
};

@group(0) @binding(0) var<uniform> params: RtUniforms;
@group(0) @binding(1) var tlas: acceleration_structure;
@group(0) @binding(2) var<storage, read> triangles: array<GpuRtTriangle>;
@group(0) @binding(3) var<storage, read> materials: array<GpuRtMaterial>;
@group(0) @binding(4) var<storage, read> lights: array<GpuRtAreaLight>;
@group(0) @binding(5) var<storage, read> atlas_tables: array<vec4<f32>>;
@group(0) @binding(6) var<storage, read_write> accum_buffers: array<vec4<f32>>;
@group(0) @binding(7) var<storage, read_write> out_rgba8: array<u32>;
@group(0) @binding(8) var<storage, read_write> ray_stats: array<u32>;
@group(0) @binding(9) var<storage, read> instances: array<GpuRtInstance>;

fn xform_inst_vec(inst: GpuRtInstance, v: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(
        dot(inst.row0.xyz, v),
        dot(inst.row1.xyz, v),
        dot(inst.row2.xyz, v),
    );
}

fn xform_inst_normal(inst: GpuRtInstance, v: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(
        dot(inst.inv_t_row0.xyz, v),
        dot(inst.inv_t_row1.xyz, v),
        dot(inst.inv_t_row2.xyz, v),
    );
}

fn resolve_tri_and_mat(prim_idx: u32, inst_custom_idx: u32) -> vec2<u32> {
    if (params.scene_counts.x == 0u) {
        let tid = prim_idx;
        return vec2<u32>(tid, triangles[tid].material_id);
    }
    let inst = instances[inst_custom_idx];
    let tid = bitcast<u32>(inst.inv_t_row1.w) + prim_idx;
    let mat_ov = bitcast<u32>(inst.inv_t_row2.w);
    let mid = select(triangles[tid].material_id, mat_ov, mat_ov != INVALID_ID);
    return vec2<u32>(tid, mid);
}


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
    if (mode == 1u) {
        return u32(clamp(x, 0, size - 1));
    }
    if (mode == 2u) {
        let p2 = size * 2;
        var m = x % p2;
        if (m < 0) { m = m + p2; }
        return u32(select(m, p2 - 1 - m, m >= size));
    }
    var m = x % size;
    if (m < 0) { m = m + size; }
    return u32(m);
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
    let c00 = fetch_mip_texel(tex_id, mip, w0, h0, addr_u, addr_v, x0, y0);
    let c10 = fetch_mip_texel(tex_id, mip, w0, h0, addr_u, addr_v, x0 + 1, y0);
    let c01 = fetch_mip_texel(tex_id, mip, w0, h0, addr_u, addr_v, x0, y0 + 1);
    let c11 = fetch_mip_texel(tex_id, mip, w0, h0, addr_u, addr_v, x0 + 1, y0 + 1);
    return mix(mix(c00, c10, tx), mix(c01, c11, tx), ty);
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
    if (filt == FILTER_BILINEAR || max_mip == 0u) {
        return sample_mip_bilinear(tex_id, uv, 0u, w0, h0, addr_u, addr_v);
    }
    let clamped_lod = clamp(lod, 0.0, f32(max_mip));
    let m0 = min(u32(floor(clamped_lod)), max_mip);
    let m1 = min(m0 + 1u, max_mip);
    let frac = clamped_lod - f32(m0);
    let a = sample_mip_bilinear(tex_id, uv, m0, w0, h0, addr_u, addr_v);
    if (m0 == m1 || frac <= 1e-5) {
        return a;
    }
    let b = sample_mip_bilinear(tex_id, uv, m1, w0, h0, addr_u, addr_v);
    return mix(a, b, frac);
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

fn hit_is_opaque(
    prim_idx: u32,
    inst_custom_idx: u32,
    u: f32,
    v: f32,
    cone_radius: f32,
    rng: ptr<function, u32>,
) -> bool {
    let tm = resolve_tri_and_mat(prim_idx, inst_custom_idx);
    let tri = triangles[tm.x];
    let mat = materials[tm.y];
    if (mat.opacity_tex == INVALID_ID && mat.opacity >= 0.999) {
        return true;
    }
    let w = 1.0 - u - v;
    let uv = (tri.uv0 * w + tri.uv1 * u + tri.uv2 * v) * mat.uv_scale + mat.uv_offset;
    var alpha = mat.opacity;
    if (mat.opacity_tex != INVALID_ID) {
        let lod = tex_lod_for_cone(mat.opacity_tex, cone_radius, 1.0);
        let s = sample_tex_2d(mat.opacity_tex, uv, lod);
        let use_w = (mat.flags & MAT_FLAG_OPACITY_FROM_ALPHA) != 0u || mat.opacity_tex == mat.albedo_tex;
        alpha = alpha * select(s.x, s.w, use_w);
    }
    if ((mat.flags & MAT_FLAG_ALPHA_STOCHASTIC) != 0u) {
        return rand_f32(rng) <= alpha;
    }
    if (mat.alpha_cutoff > 0.0) {
        return alpha >= mat.alpha_cutoff;
    }
    return alpha >= 0.999 || rand_f32(rng) <= alpha;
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

// Smooth solid refraction is already sampled by BSDF continuation.
fn bends_light_link(mat: GpuRtMaterial) -> bool {
    return (mat.flags & MAT_FLAG_THIN_WALLED) == 0u && abs(mat.ior - 1.0) > 1e-6
        && mat.roughness_tex == INVALID_ID && mat.roughness <= 0.025;
}

fn dielectric_sigma_a(mat: GpuRtMaterial) -> vec3<f32> {
    if ((mat.flags & MAT_FLAG_EXPLICIT_ABSORPTION) != 0u) {
        return max(mat.subsurface_radius, vec3<f32>(0.0));
    }
    if ((mat.flags & MAT_FLAG_THIN_WALLED) != 0u) {
        return vec3<f32>(0.0);
    }
    let t = clamp(mat.base_color, vec3<f32>(1e-3), vec3<f32>(1.0));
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

struct MedStack {
    count: u32,
    mat0: u32, mat1: u32, mat2: u32, mat3: u32,
    ior0: f32, ior1: f32, ior2: f32, ior3: f32,
    prio0: u32, prio1: u32, prio2: u32, prio3: u32,
    sig0: vec3<f32>, sig1: vec3<f32>, sig2: vec3<f32>, sig3: vec3<f32>,
};

fn med_empty() -> MedStack {
    var st: MedStack;
    st.count = 0u;
    st.mat0 = INVALID_ID; st.mat1 = INVALID_ID; st.mat2 = INVALID_ID; st.mat3 = INVALID_ID;
    st.ior0 = 1.0; st.ior1 = 1.0; st.ior2 = 1.0; st.ior3 = 1.0;
    st.prio0 = 0u; st.prio1 = 0u; st.prio2 = 0u; st.prio3 = 0u;
    st.sig0 = vec3<f32>(0.0); st.sig1 = vec3<f32>(0.0); st.sig2 = vec3<f32>(0.0); st.sig3 = vec3<f32>(0.0);
    return st;
}

fn med_slot_mat(st: MedStack, i: u32) -> u32 {
    if (i == 0u) { return st.mat0; }
    if (i == 1u) { return st.mat1; }
    if (i == 2u) { return st.mat2; }
    return st.mat3;
}

fn med_slot_ior(st: MedStack, i: u32) -> f32 {
    if (i == 0u) { return st.ior0; }
    if (i == 1u) { return st.ior1; }
    if (i == 2u) { return st.ior2; }
    return st.ior3;
}

fn med_slot_prio(st: MedStack, i: u32) -> u32 {
    if (i == 0u) { return st.prio0; }
    if (i == 1u) { return st.prio1; }
    if (i == 2u) { return st.prio2; }
    return st.prio3;
}

fn med_slot_sig(st: MedStack, i: u32) -> vec3<f32> {
    if (i == 0u) { return st.sig0; }
    if (i == 1u) { return st.sig1; }
    if (i == 2u) { return st.sig2; }
    return st.sig3;
}

fn med_set_slot(st: ptr<function, MedStack>, i: u32, mat_id: u32, ior: f32, prio: u32, sig: vec3<f32>) {
    if (i == 0u) { (*st).mat0 = mat_id; (*st).ior0 = ior; (*st).prio0 = prio; (*st).sig0 = sig; }
    else if (i == 1u) { (*st).mat1 = mat_id; (*st).ior1 = ior; (*st).prio1 = prio; (*st).sig1 = sig; }
    else if (i == 2u) { (*st).mat2 = mat_id; (*st).ior2 = ior; (*st).prio2 = prio; (*st).sig2 = sig; }
    else { (*st).mat3 = mat_id; (*st).ior3 = ior; (*st).prio3 = prio; (*st).sig3 = sig; }
}

fn med_active(st: MedStack, skip_mat: u32) -> vec4<f32> {
    var best_ior = 1.0;
    var best_prio = 0u;
    var best_sig = vec3<f32>(0.0);
    var found = false;
    for (var i: u32 = 0u; i < st.count; i = i + 1u) {
        let mid = med_slot_mat(st, i);
        if (mid == skip_mat) { continue; }
        let p = med_slot_prio(st, i);
        if (!found || p >= best_prio) {
            found = true;
            best_prio = p;
            best_ior = med_slot_ior(st, i);
            best_sig = med_slot_sig(st, i);
        }
    }
    return vec4<f32>(best_sig, best_ior);
}

fn med_active_prio(st: MedStack) -> u32 {
    var best_prio = 0u;
    for (var i: u32 = 0u; i < st.count; i = i + 1u) {
        let p = med_slot_prio(st, i);
        if (i == 0u || p >= best_prio) {
            best_prio = p;
        }
    }
    return best_prio;
}

fn med_find(st: MedStack, mat_id: u32) -> i32 {
    for (var i: u32 = 0u; i < st.count; i = i + 1u) {
        if (med_slot_mat(st, i) == mat_id) {
            return i32(i);
        }
    }
    return -1;
}

fn med_push(st: ptr<function, MedStack>, mat_id: u32, ior: f32, prio: u32, sig: vec3<f32>) {
    let idx = med_find(*st, mat_id);
    if (idx >= 0) {
        med_set_slot(st, u32(idx), mat_id, ior, prio, sig);
        return;
    }
    if ((*st).count < 4u) {
        let c = (*st).count;
        med_set_slot(st, c, mat_id, ior, prio, sig);
        (*st).count = c + 1u;
    }
}

fn med_remove(st: ptr<function, MedStack>, mat_id: u32) {
    let idx = med_find(*st, mat_id);
    if (idx < 0) { return; }
    let u = u32(idx);
    let c = (*st).count;
    for (var i: u32 = u; i + 1u < c; i = i + 1u) {
        med_set_slot(st, i, med_slot_mat(*st, i + 1u), med_slot_ior(*st, i + 1u), med_slot_prio(*st, i + 1u), med_slot_sig(*st, i + 1u));
    }
    (*st).count = c - 1u;
}

fn eval_brdf_and_pdf(
    sm: SurfaceMat,
    n: vec3<f32>,
    wo: vec3<f32>,
    wi: vec3<f32>,
) -> vec4<f32> {
    let n_dot_l = dot(n, wi);
    let n_dot_v = dot(n, wo);

    if (sm.material_type == MAT_HAIR) {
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
        let m_r = hair_gaussian(theta_h - sm.hair_shift, beta_r);
        let m_trt = hair_gaussian(theta_h + 1.5 * sm.hair_shift, beta_r * 2.0);
        let m_tt = hair_gaussian(theta_h + 0.5 * sm.hair_shift, beta_r * 0.55);

        let f_r = fresnel_schlick(cos_td, vec3<f32>(0.046)).x;
        let n_r = 0.25 * sqrt(max(0.5 + 0.5 * cos_phi, 0.0));
        let az_var = max(2.0 * sm.hair_azimuthal_roughness * sm.hair_azimuthal_roughness, 0.03);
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

    if (sm.material_type == MAT_DIELECTRIC) {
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

    if (sm.material_type == MAT_CLOTH && n_dot_l < 0.0 && sm.transmission > 0.0 && n_dot_v > 0.0) {
        let back_n_dot_l = -n_dot_l;
        let f = sm.base_color * (sm.transmission * sm.ao * INV_PI);
        let pdf = sm.transmission * back_n_dot_l * INV_PI;
        return vec4<f32>(f, pdf);
    }

    if (n_dot_l <= 0.0 || n_dot_v <= 0.0) {
        return vec4<f32>(0.0);
    }

    if (sm.material_type == MAT_DIFFUSE) {
        let f = sm.base_color * sm.ao * INV_PI;
        let pdf = n_dot_l * INV_PI;
        return vec4<f32>(f, pdf);
    }

    let h = normalize(wo + wi);
    let n_dot_h = max(dot(n, h), 0.0);
    let v_dot_h = max(dot(wo, h), 0.0);

    if (sm.material_type == MAT_METALLIC_ROUGHNESS) {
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

    if (sm.material_type == MAT_SKIN) {
        let a1 = clamp(sm.roughness, 0.04, 1.0);
        let alpha1 = a1 * a1;
        let a2 = clamp(sm.coat_roughness, 0.15, 0.95);
        let alpha2 = a2 * a2;
        let d1 = ggx_d(n_dot_h, alpha1);
        let g1 = ggx_g1(n_dot_v, alpha1) * ggx_g1(n_dot_l, alpha1);
        let d2 = ggx_d(n_dot_h, alpha2);
        let g2 = ggx_g1(n_dot_v, alpha2) * ggx_g1(n_dot_l, alpha2);

        let f_spec = fresnel_schlick(v_dot_h, vec3<f32>(0.028));
        let spec = f_spec * mix(d1 * g1, d2 * g2, sm.specular_lobe_mix) * (0.65 + sm.coat_weight) / max(4.0 * n_dot_v * n_dot_l, 1e-6);

        let burley_d = max(sm.subsurface_radius, vec3<f32>(0.05));
        let wrap = clamp((n_dot_l + 0.35 * sm.subsurface_weight) / (1.0 + 0.35 * sm.subsurface_weight), 0.0, 1.0);
        let sss_prof = (exp(-3.0 * (1.0 - n_dot_l) / burley_d) + exp(-(1.0 - n_dot_l) / burley_d)) * 0.5;
        let sss_col = mix(
            sm.base_color,
            sm.base_color * (0.5 + 0.5 * sss_prof) + sm.subsurface_color * (0.14 * wrap),
            sm.subsurface_weight,
        );
        let diff = (vec3<f32>(1.0) - f_spec) * sss_col * sm.ao * INV_PI;
        let p_spec = 0.28;
        let d_mix = mix(d1, d2, sm.specular_lobe_mix);
        let pdf_spec = (d_mix * n_dot_h) / max(4.0 * v_dot_h, 1e-6);
        let pdf_diff = n_dot_l * INV_PI;
        return vec4<f32>(diff + spec, p_spec * pdf_spec + (1.0 - p_spec) * pdf_diff);
    }

    if (sm.material_type == MAT_EYE) {
        let eta = (sm.ior - 1.0) / (sm.ior + 1.0);
        let f0_val = eta * eta;
        let f_coat = fresnel_schlick(v_dot_h, vec3<f32>(f0_val)) * sm.coat_weight;
        let a_coat = clamp(sm.coat_roughness, 0.01, 0.25);
        let alpha_c = a_coat * a_coat;
        let d_c = ggx_d(n_dot_h, alpha_c);
        let g_c = ggx_g1(n_dot_v, alpha_c) * ggx_g1(n_dot_l, alpha_c);
        let spec_coat = f_coat * (d_c * g_c) / max(4.0 * n_dot_v * n_dot_l, 1e-6);

        var body_col = sm.base_color;
        if (!sm.is_iris) {
            let wrap = clamp((n_dot_l + 0.25 * sm.subsurface_weight) / (1.0 + 0.25 * sm.subsurface_weight), 0.0, 1.0);
            body_col = mix(body_col, body_col + sm.subsurface_color * (0.08 * wrap), sm.subsurface_weight);
        }
        let diff = (vec3<f32>(1.0) - f_coat) * body_col * sm.ao * INV_PI;
        let p_spec = 0.45;
        let pdf_spec = (d_c * n_dot_h) / max(4.0 * v_dot_h, 1e-6);
        let pdf_diff = n_dot_l * INV_PI;
        return vec4<f32>(diff + spec_coat, p_spec * pdf_spec + (1.0 - p_spec) * pdf_diff);
    }

    if (sm.material_type == MAT_CLOTH) {
        let rough = clamp(sm.roughness, 0.04, 1.0);
        let alpha = rough * rough;
        let aniso = clamp(sm.anisotropy, -0.9, 0.9);
        let ax = max(alpha * (1.0 + aniso), 0.01);
        let ay = max(alpha * (1.0 - aniso), 0.01);
        let ht = dot(h, sm.tangent) / ax;
        let hb = dot(h, sm.bitangent) / ay;
        let denom_a = ht * ht + hb * hb + n_dot_h * n_dot_h;
        let d_aniso = 1.0 / max(PI * ax * ay * denom_a * denom_a, 1e-6);
        let g_aniso = ggx_g1(n_dot_v, alpha) * ggx_g1(n_dot_l, alpha);
        let f_spec = fresnel_schlick(v_dot_h, vec3<f32>(0.04));
        let spec = f_spec * (d_aniso * g_aniso) / max(4.0 * n_dot_v * n_dot_l, 1e-6);

        let inv_r = 1.0 / clamp(sm.sheen_roughness, 0.05, 1.0);
        let sin_th = sqrt(max(1.0 - n_dot_h * n_dot_h, 0.0));
        let charlie_d = (2.0 + inv_r) * pow(max(sin_th, 1e-4), inv_r) / (2.0 * PI);
        let charlie_v = 1.0 / max(4.0 * (n_dot_l + n_dot_v - n_dot_l * n_dot_v), 1e-4);
        let sheen = sm.sheen_color * (charlie_d * charlie_v);

        let diff = (vec3<f32>(1.0) - f_spec) * (1.0 - clamp(sm.transmission, 0.0, 0.95)) * sm.base_color * sm.ao * INV_PI;
        let p_spec = 0.25;
        let pdf_spec = (ggx_d(n_dot_h, alpha) * n_dot_h) / max(4.0 * v_dot_h, 1e-6);
        let pdf_diff = (1.0 - sm.transmission) * n_dot_l * INV_PI;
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
    tri: GpuRtTriangle,
    mat: GpuRtMaterial,
    u: f32,
    v: f32,
    cone_radius: f32,
    ray_dir: vec3<f32>,
    n_out: ptr<function, vec3<f32>>,
) -> SurfaceMat {
    let w = 1.0 - u - v;
    let interp_n = normalize(tri.n0 * w + tri.n1 * u + tri.n2 * v);
    let n_base = select(-interp_n, interp_n, dot(interp_n, ray_dir) < 0.0);
    let interp_t = tri.t0 * w + tri.t1 * u + tri.t2 * v;
    var T = interp_t - n_base * dot(n_base, interp_t);
    if (dot(T, T) < 1e-8) {
        let up = select(vec3<f32>(1.0, 0.0, 0.0), vec3<f32>(0.0, 0.0, 1.0), abs(n_base.z) < 0.999);
        T = normalize(cross(up, n_base));
    } else {
        T = normalize(T);
    }
    let B = normalize(cross(n_base, T)) * tri.tangent_sign;
    let uv = (tri.uv0 * w + tri.uv1 * u + tri.uv2 * v) * mat.uv_scale + mat.uv_offset;
    let n_dot_v = abs(dot(n_base, ray_dir));

    var n = n_base;
    if (mat.normal_tex != INVALID_ID) {
        let nm_lod = tex_lod_for_cone(mat.normal_tex, cone_radius, n_dot_v);
        let nm = sample_tex_2d(mat.normal_tex, uv, nm_lod).xyz * 2.0 - vec3<f32>(1.0);
        let ts = normalize(vec3<f32>(nm.x * mat.normal_strength, nm.y * mat.normal_strength, max(nm.z, 0.02)));
        n = normalize(T * ts.x + B * ts.y + n_base * ts.z);
    }
    if (mat.height_tex != INVALID_ID && abs(mat.bump_scale) > 1e-6) {
        let hw = f32(max(read_meta_u32(mat.height_tex, 0u), 1u));
        let hh = f32(max(read_meta_u32(mat.height_tex, 1u), 1u));
        let h_lod = tex_lod_for_cone(mat.height_tex, cone_radius, n_dot_v);
        let h0 = sample_tex_2d(mat.height_tex, uv, h_lod).x;
        let hu = sample_tex_2d(mat.height_tex, uv + vec2<f32>(1.0 / hw, 0.0), h_lod).x;
        let hv = sample_tex_2d(mat.height_tex, uv + vec2<f32>(0.0, 1.0 / hh), h_lod).x;
        let du = (hu - h0) * mat.bump_scale * 8.0;
        let dv = (hv - h0) * mat.bump_scale * 8.0;
        n = normalize(n - T * du - B * dv);
    }

    var T_o = T - n * dot(n, T);
    if (dot(T_o, T_o) < 1e-8) {
        let up = select(vec3<f32>(1.0, 0.0, 0.0), vec3<f32>(0.0, 0.0, 1.0), abs(n.z) < 0.999);
        T_o = normalize(cross(up, n));
    } else {
        T_o = normalize(T_o);
    }
    let B_o = normalize(cross(n, T_o)) * tri.tangent_sign;
    *n_out = n;

    var base_color = mat.base_color;
    var uv_sample = uv;
    var is_iris = false;
    var is_pupil = false;

    if (mat.material_type == MAT_EYE) {
        let d_center = uv - vec2<f32>(0.5, 0.5);
        let r_outer = length(d_center);
        if (r_outer < mat.eye_iris_radius) {
            is_iris = true;
            let eta = 1.0 / max(mat.ior, 1.01);
            let refr = refract(ray_dir, n, eta);
            let refr_uv = vec2<f32>(dot(refr, T_o), dot(refr, B_o)) * mat.transmission;
            uv_sample = uv + refr_uv;
            let r_in = length(uv_sample - vec2<f32>(0.5, 0.5));
            if (r_in < mat.eye_pupil_radius) {
                is_pupil = true;
                base_color = vec3<f32>(0.015, 0.015, 0.018);
            } else if (mat.albedo_tex != INVALID_ID) {
                let alb_lod = tex_lod_for_cone(mat.albedo_tex, cone_radius, n_dot_v);
                base_color = base_color * sample_tex_2d(mat.albedo_tex, uv_sample, alb_lod).xyz;
            }
            let limbus = smoothstep(mat.eye_iris_radius * 0.85, mat.eye_iris_radius, r_outer);
            base_color = base_color * mix(1.0, 0.45, limbus);
        } else if (mat.albedo_tex != INVALID_ID) {
            let alb_lod = tex_lod_for_cone(mat.albedo_tex, cone_radius, n_dot_v);
            base_color = base_color * sample_tex_2d(mat.albedo_tex, uv, alb_lod).xyz;
        }
    } else if (mat.albedo_tex != INVALID_ID) {
        let alb_lod = tex_lod_for_cone(mat.albedo_tex, cone_radius, n_dot_v);
        base_color = base_color * sample_tex_2d(mat.albedo_tex, uv, alb_lod).xyz;
    }

    var rough = mat.roughness;
    if (mat.roughness_tex != INVALID_ID) {
        let r_lod = tex_lod_for_cone(mat.roughness_tex, cone_radius, n_dot_v);
        let rs = sample_tex_2d(mat.roughness_tex, uv, r_lod);
        let ch = select(rs.x, rs.y, (mat.flags & MAT_FLAG_ORM_PACKED) != 0u);
        rough = rough * ch;
    }

    var metallic = mat.metallic;
    if (mat.metallic_tex != INVALID_ID) {
        let m_lod = tex_lod_for_cone(mat.metallic_tex, cone_radius, n_dot_v);
        let ms = sample_tex_2d(mat.metallic_tex, uv, m_lod);
        let ch = select(ms.x, ms.z, (mat.flags & MAT_FLAG_ORM_PACKED) != 0u);
        metallic = metallic * ch;
    }

    var ao = 1.0;
    if (mat.ao_tex != INVALID_ID) {
        let ao_lod = tex_lod_for_cone(mat.ao_tex, cone_radius, n_dot_v);
        let aos = sample_tex_2d(mat.ao_tex, uv, ao_lod).x;
        ao = mix(1.0, aos, clamp(mat.ao_strength, 0.0, 1.0));
    }

    var emission = mat.emission;
    if (mat.emissive_tex != INVALID_ID) {
        let e_lod = tex_lod_for_cone(mat.emissive_tex, cone_radius, n_dot_v);
        emission = emission * sample_tex_2d(mat.emissive_tex, uv, e_lod).xyz;
    }

    var sm: SurfaceMat;
    sm.base_color = base_color;
    sm.emission = emission;
    sm.roughness = rough;
    sm.metallic = metallic;
    sm.ior = mat.ior;
    sm.ao = ao;
    sm.material_type = mat.material_type;
    sm.subsurface_color = mat.subsurface_color;
    sm.subsurface_weight = mat.subsurface_weight;
    sm.subsurface_radius = mat.subsurface_radius;
    sm.anisotropy = mat.anisotropy;
    sm.sheen_color = mat.sheen_color;
    sm.sheen_roughness = mat.sheen_roughness;
    sm.coat_weight = mat.coat_weight;
    sm.coat_roughness = mat.coat_roughness;
    sm.specular_lobe_mix = mat.specular_lobe_mix;
    sm.transmission = mat.transmission;
    sm.flags = mat.flags;
    sm.hair_shift = mat.hair_shift;
    sm.hair_azimuthal_roughness = mat.hair_azimuthal_roughness;
    sm.eye_iris_radius = mat.eye_iris_radius;
    sm.eye_pupil_radius = mat.eye_pupil_radius;
    sm.tangent = T_o;
    sm.bitangent = B_o;
    sm.uv = uv;
    sm.is_iris = is_iris;
    sm.is_pupil = is_pupil;
    return sm;
}

fn sample_direct_lights(
    hit_pos: vec3<f32>,
    n: vec3<f32>,
    wo: vec3<f32>,
    sm: SurfaceMat,
    rng: ptr<function, u32>,
    ray_counter: ptr<function, u32>,
) -> vec3<f32> {
    var direct = vec3<f32>(0.0);
    let num_lights = params.scene_counts.w;
    let allow_back = sm.material_type == MAT_HAIR
        || (sm.material_type == MAT_CLOTH && sm.transmission > 0.0)
        || (sm.material_type == MAT_DIELECTRIC && sm.roughness > 0.08);
    var shadow_rq: ray_query;

    // 1. Area lights NEE + MIS
    if (num_lights > 0u) {
        let light_pick = min(u32(rand_f32(rng) * f32(num_lights)), num_lights - 1u);
        let light = lights[light_pick];
        let r1 = rand_f32(rng);
        let r2 = rand_f32(rng);
        let sr1 = sqrt(r1);
        let b1 = sr1 * (1.0 - r2);
        let b2 = sr1 * r2;
        let light_pt = light.p0 + light.e1 * b1 + light.e2 * b2;

        let to_light = light_pt - hit_pos;
        let dist2 = dot(to_light, to_light);
        let dist = sqrt(max(dist2, 1e-12));
        let wi = to_light / dist;
        let cos_raw = dot(n, wi);
        let cos_surf = select(cos_raw, max(abs(cos_raw), 0.15), allow_back);

        if (cos_surf > 0.0 && dist > 1e-4) {
            let light_n = normalize(cross(light.e1, light.e2));
            let cos_light = abs(dot(light_n, -wi));
            if (cos_light > 1e-6 && light.area > 1e-8) {
                let pdf_light = dist2 / (cos_light * light.area * f32(num_lights));
                let eval_res = eval_brdf_and_pdf(sm, n, wo, wi);
                let brdf = eval_res.xyz;
                let pdf_bsdf = eval_res.w;
                if (pdf_light > 1e-8 && pdf_bsdf > 1e-8) {
                    let s_sign = select(-1.0, 1.0, cos_raw >= 0.0);
                    var s_orig = hit_pos + n * (EPS_HIT * s_sign);
                    var rem_t = dist - 2.0 * EPS_HIT;
                    var shadow_tr = vec3<f32>(1.0);
                    var in_mat = INVALID_ID;
                    var enter_t = 0.0;
                    var traveled = 0.0;
                    for (var step: u32 = 0u; step < 16u; step = step + 1u) {
                        if (rem_t <= EPS_HIT) { break; }
                        *ray_counter = *ray_counter + 1u;
                        rayQueryInitialize(&shadow_rq, tlas, RayDesc(RAY_FLAG_NONE, 0xFFu, 1e-5, rem_t, s_orig, wi));
                        while (rayQueryProceed(&shadow_rq)) {}
                        let isect = rayQueryGetCommittedIntersection(&shadow_rq);
                        if (isect.kind == RAY_QUERY_INTERSECTION_NONE) { break; }
                        let stm = resolve_tri_and_mat(isect.primitive_index, isect.instance_custom_index);
                        let smat = materials[stm.y];
                        traveled = traveled + isect.t;
                        if (smat.material_type == MAT_DIELECTRIC) {
                            if (bends_light_link(smat)) {
                                shadow_tr = vec3<f32>(0.0);
                                break;
                            }
                            let stri = triangles[stm.x];
                            var gn = normalize(cross(stri.e1, stri.e2));
                            if (params.scene_counts.x > 0u) {
                                let sinst = instances[isect.instance_custom_index];
                                gn = normalize(cross(xform_inst_vec(sinst, stri.e1), xform_inst_vec(sinst, stri.e2))) * sinst.inv_t_row0.w;
                            }
                            let fs = eval_dielectric_fresnel(abs(dot(wi, gn)), 1.0 / max(smat.ior, 1.01));
                            if ((smat.flags & MAT_FLAG_THIN_WALLED) != 0u) {
                                shadow_tr = shadow_tr * (1.0 - fs) * smat.base_color;
                            } else if (dot(wi, gn) < 0.0) {
                                shadow_tr = shadow_tr * (1.0 - fs);
                                in_mat = stm.y;
                                enter_t = traveled;
                            } else {
                                if (in_mat == stm.y) {
                                    let seg_d = max(traveled - enter_t, 0.0);
                                    shadow_tr = shadow_tr * exp(-dielectric_sigma_a(smat) * seg_d);
                                    in_mat = INVALID_ID;
                                }
                                shadow_tr = shadow_tr * (1.0 - fs);
                            }
                            if (max(shadow_tr.x, max(shadow_tr.y, shadow_tr.z)) < 1e-3) {
                                shadow_tr = vec3<f32>(0.0);
                                break;
                            }
                        } else if (hit_is_opaque(isect.primitive_index, isect.instance_custom_index, isect.barycentrics.x, isect.barycentrics.y, 0.02, rng)) {
                            shadow_tr = vec3<f32>(0.0);
                            break;
                        }
                        let adv = isect.t + EPS_HIT;
                        s_orig = s_orig + wi * adv;
                        rem_t = rem_t - adv;
                    }
                    if (max(shadow_tr.x, max(shadow_tr.y, shadow_tr.z)) > 0.0) {
                        let w_mis = power_heuristic(pdf_light, pdf_bsdf);
                        direct = direct + brdf * shadow_tr * light.emission * (cos_surf * w_mis / pdf_light);
                    }
                }
            }
        }
    }

    // 2. Analytic sun cone NEE + MIS
    if (params.env_sun_dir.w > 0.5) {
        let cos_max = params.env_horizon.w;
        let wi = sample_cone(params.env_sun_dir.xyz, cos_max, rand_f32(rng), rand_f32(rng));
        let cos_raw = dot(n, wi);
        let cos_surf = select(cos_raw, max(abs(cos_raw), 0.15), allow_back);
        if (cos_surf > 0.0) {
            let omega = max(2.0 * PI * (1.0 - cos_max), 1e-7);
            let pdf_sun = 1.0 / omega;
            let eval_res = eval_brdf_and_pdf(sm, n, wo, wi);
            let brdf = eval_res.xyz;
            let pdf_bsdf = eval_res.w;
            if (pdf_bsdf > 1e-8) {
                let s_sign = select(-1.0, 1.0, cos_raw >= 0.0);
                var s_orig = hit_pos + n * (EPS_HIT * s_sign);
                var shadow_tr = vec3<f32>(1.0);
                var in_mat = INVALID_ID;
                var enter_t = 0.0;
                var traveled = 0.0;
                for (var step: u32 = 0u; step < 16u; step = step + 1u) {
                    *ray_counter = *ray_counter + 1u;
                    rayQueryInitialize(&shadow_rq, tlas, RayDesc(RAY_FLAG_NONE, 0xFFu, 1e-5, T_MAX_INF, s_orig, wi));
                    while (rayQueryProceed(&shadow_rq)) {}
                    let isect = rayQueryGetCommittedIntersection(&shadow_rq);
                    if (isect.kind == RAY_QUERY_INTERSECTION_NONE) { break; }
                    let stm = resolve_tri_and_mat(isect.primitive_index, isect.instance_custom_index);
                    let smat = materials[stm.y];
                    traveled = traveled + isect.t;
                    if (smat.material_type == MAT_DIELECTRIC) {
                        if (bends_light_link(smat)) {
                            shadow_tr = vec3<f32>(0.0);
                            break;
                        }
                        let stri = triangles[stm.x];
                        var gn = normalize(cross(stri.e1, stri.e2));
                        if (params.scene_counts.x > 0u) {
                            let sinst = instances[isect.instance_custom_index];
                            gn = normalize(cross(xform_inst_vec(sinst, stri.e1), xform_inst_vec(sinst, stri.e2))) * sinst.inv_t_row0.w;
                        }
                        let fs = eval_dielectric_fresnel(abs(dot(wi, gn)), 1.0 / max(smat.ior, 1.01));
                        if ((smat.flags & MAT_FLAG_THIN_WALLED) != 0u) {
                            shadow_tr = shadow_tr * (1.0 - fs) * smat.base_color;
                        } else if (dot(wi, gn) < 0.0) {
                            shadow_tr = shadow_tr * (1.0 - fs);
                            in_mat = stm.y;
                            enter_t = traveled;
                        } else {
                            if (in_mat == stm.y) {
                                let seg_d = max(traveled - enter_t, 0.0);
                                shadow_tr = shadow_tr * exp(-dielectric_sigma_a(smat) * seg_d);
                                in_mat = INVALID_ID;
                            }
                            shadow_tr = shadow_tr * (1.0 - fs);
                        }
                        if (max(shadow_tr.x, max(shadow_tr.y, shadow_tr.z)) < 1e-3) {
                            shadow_tr = vec3<f32>(0.0);
                            break;
                        }
                    } else if (hit_is_opaque(isect.primitive_index, isect.instance_custom_index, isect.barycentrics.x, isect.barycentrics.y, 0.02, rng)) {
                        shadow_tr = vec3<f32>(0.0);
                        break;
                    }
                    s_orig = s_orig + wi * (isect.t + EPS_HIT);
                }
                if (max(shadow_tr.x, max(shadow_tr.y, shadow_tr.z)) > 0.0) {
                    let w_mis = power_heuristic(pdf_sun, pdf_bsdf);
                    direct = direct + brdf * shadow_tr * params.env_sun_radiance.xyz * (cos_surf * w_mis / pdf_sun);
                }
            }
        }
    }

    // 3. 2D-CDF Equirectangular HDRI NEE + MIS
    if (params.hdri_params.x != INVALID_ID && params.hdri_fparams.x > 0.0) {
        let s = sample_hdri(rand_f32(rng), rand_f32(rng));
        let wi = s.xyz;
        let pdf_env = s.w;
        let cos_raw = dot(n, wi);
        let cos_surf = select(cos_raw, max(abs(cos_raw), 0.15), allow_back);
        if (cos_surf > 0.0 && pdf_env > 1e-8) {
            let eval_res = eval_brdf_and_pdf(sm, n, wo, wi);
            let brdf = eval_res.xyz;
            let pdf_bsdf = eval_res.w;
            if (pdf_bsdf > 1e-8) {
                let s_sign = select(-1.0, 1.0, cos_raw >= 0.0);
                var s_orig = hit_pos + n * (EPS_HIT * s_sign);
                var shadow_tr = vec3<f32>(1.0);
                var in_mat = INVALID_ID;
                var enter_t = 0.0;
                var traveled = 0.0;
                for (var step: u32 = 0u; step < 16u; step = step + 1u) {
                    *ray_counter = *ray_counter + 1u;
                    rayQueryInitialize(&shadow_rq, tlas, RayDesc(RAY_FLAG_NONE, 0xFFu, 1e-5, T_MAX_INF, s_orig, wi));
                    while (rayQueryProceed(&shadow_rq)) {}
                    let isect = rayQueryGetCommittedIntersection(&shadow_rq);
                    if (isect.kind == RAY_QUERY_INTERSECTION_NONE) { break; }
                    let stm = resolve_tri_and_mat(isect.primitive_index, isect.instance_custom_index);
                    let smat = materials[stm.y];
                    traveled = traveled + isect.t;
                    if (smat.material_type == MAT_DIELECTRIC) {
                        if (bends_light_link(smat)) {
                            shadow_tr = vec3<f32>(0.0);
                            break;
                        }
                        let stri = triangles[stm.x];
                        var gn = normalize(cross(stri.e1, stri.e2));
                        if (params.scene_counts.x > 0u) {
                            let sinst = instances[isect.instance_custom_index];
                            gn = normalize(cross(xform_inst_vec(sinst, stri.e1), xform_inst_vec(sinst, stri.e2))) * sinst.inv_t_row0.w;
                        }
                        let fs = eval_dielectric_fresnel(abs(dot(wi, gn)), 1.0 / max(smat.ior, 1.01));
                        if ((smat.flags & MAT_FLAG_THIN_WALLED) != 0u) {
                            shadow_tr = shadow_tr * (1.0 - fs) * smat.base_color;
                        } else if (dot(wi, gn) < 0.0) {
                            shadow_tr = shadow_tr * (1.0 - fs);
                            in_mat = stm.y;
                            enter_t = traveled;
                        } else {
                            if (in_mat == stm.y) {
                                let seg_d = max(traveled - enter_t, 0.0);
                                shadow_tr = shadow_tr * exp(-dielectric_sigma_a(smat) * seg_d);
                                in_mat = INVALID_ID;
                            }
                            shadow_tr = shadow_tr * (1.0 - fs);
                        }
                        if (max(shadow_tr.x, max(shadow_tr.y, shadow_tr.z)) < 1e-3) {
                            shadow_tr = vec3<f32>(0.0);
                            break;
                        }
                    } else if (hit_is_opaque(isect.primitive_index, isect.instance_custom_index, isect.barycentrics.x, isect.barycentrics.y, 0.02, rng)) {
                        shadow_tr = vec3<f32>(0.0);
                        break;
                    }
                    s_orig = s_orig + wi * (isect.t + EPS_HIT);
                }
                if (max(shadow_tr.x, max(shadow_tr.y, shadow_tr.z)) > 0.0) {
                    let env_rad = eval_env(wi, false);
                    let w_mis = power_heuristic(pdf_env, pdf_bsdf);
                    direct = direct + brdf * shadow_tr * env_rad * (cos_surf * w_mis / pdf_env);
                }
            }
        }
    }

    return direct;
}

struct PathSampleOut {
    radiance: vec3<f32>,
    albedo: vec3<f32>,
    normal: vec3<f32>,
    depth: f32,
    hit_primary: f32,
};

fn trace_path(
    px: u32,
    py: u32,
    sample_idx: u32,
    ray_counter: ptr<function, u32>,
) -> PathSampleOut {
    var rng = init_rng(px, py, sample_idx, params.rng_params.x);
    var rq: ray_query;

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

    var ray_orig = params.cam_origin.xyz;
    var ray_dir = pinhole_dir;
    let aperture = params.cam_forward.w;
    if (aperture > 0.0) {
        let disk = sample_concentric_disk(rand_f32(&rng), rand_f32(&rng)) * aperture;
        let focus_pt = ray_orig + pinhole_dir * params.cam_right.w;
        ray_orig = ray_orig + params.cam_right.xyz * disk.x + params.cam_up.xyz * disk.y;
        ray_dir = normalize(focus_pt - ray_orig);
    }

    var out: PathSampleOut;
    out.radiance = vec3<f32>(0.0);
    out.albedo = vec3<f32>(0.0);
    out.normal = vec3<f32>(0.0);
    out.depth = 0.0;
    out.hit_primary = 0.0;

    var radiance = vec3<f32>(0.0);
    var throughput = vec3<f32>(1.0);
    var prev_was_delta = true;
    var prev_bsdf_pdf = 1.0;
    var cone_angle = (2.0 * half_h) / max(height, 1.0);
    var cone_dist = 0.0;

    let max_bounces = params.img_params.w;
    let max_diel_bounces = 12u;
    let num_lights = params.scene_counts.w;
    var med_stack = med_empty();
    var bounce: u32 = 0u;
    var diel_bounces: u32 = 0u;

    for (var path_step: u32 = 0u; path_step < max_bounces + max_diel_bounces; path_step = path_step + 1u) {
        if (bounce >= max_bounces) {
            break;
        }
        let est_cone_r = max((cone_dist + 1.0) * cone_angle, 1e-4);
        var hit = HitInfo(false, T_MAX_INF, 0.0, 0.0, 0u, 0u);
        var cur_orig = ray_orig;
        for (var alpha_step: u32 = 0u; alpha_step < 16u; alpha_step = alpha_step + 1u) {
            *ray_counter = *ray_counter + 1u;
            rayQueryInitialize(&rq, tlas, RayDesc(RAY_FLAG_NONE, 0xFFu, 1e-5, T_MAX_INF, cur_orig, ray_dir));
            while (rayQueryProceed(&rq)) {}
            let isect = rayQueryGetCommittedIntersection(&rq);
            if (isect.kind == RAY_QUERY_INTERSECTION_NONE) {
                hit.hit = false;
                break;
            }
            if (hit_is_opaque(isect.primitive_index, isect.instance_custom_index, isect.barycentrics.x, isect.barycentrics.y, est_cone_r, &rng)) {
                hit.hit = true;
                hit.t = length((cur_orig + ray_dir * isect.t) - ray_orig);
                hit.u = isect.barycentrics.x;
                hit.v = isect.barycentrics.y;
                hit.tri_idx = isect.primitive_index;
                hit.inst_idx = isect.instance_custom_index;
                break;
            }
            cur_orig = cur_orig + ray_dir * (isect.t + EPS_HIT);
        }

        if (!hit.hit) {
            let has_hdri = params.hdri_params.x != INVALID_ID && params.hdri_fparams.x > 0.0;
            if (prev_was_delta || (params.env_sun_dir.w < 0.5 && !has_hdri)) {
                radiance = radiance + throughput * eval_env(ray_dir, true);
            } else {
                var sky_contrib = vec3<f32>(0.0);
                if (has_hdri) {
                    let p_hdri = pdf_hdri(ray_dir);
                    let w_bsdf = power_heuristic(prev_bsdf_pdf, p_hdri);
                    sky_contrib = eval_env(ray_dir, false) * w_bsdf;
                } else {
                    sky_contrib = eval_env(ray_dir, false);
                }
                var sun_contrib = vec3<f32>(0.0);
                if (params.env_sun_dir.w > 0.5 && dot(ray_dir, params.env_sun_dir.xyz) >= params.env_horizon.w) {
                    let omega = max(2.0 * PI * (1.0 - params.env_horizon.w), 1e-7);
                    let pdf_sun = 1.0 / omega;
                    let w_bsdf = power_heuristic(prev_bsdf_pdf, pdf_sun);
                    sun_contrib = params.env_sun_radiance.xyz * w_bsdf;
                }
                radiance = radiance + throughput * (sky_contrib + sun_contrib);
            }
            if (bounce == 0u && diel_bounces == 0u) {
                out.albedo = clamp(eval_env(ray_dir, true), vec3<f32>(0.0), vec3<f32>(1.0));
            }
            break;
        }

        if (med_stack.count > 0u) {
            let cur_med = med_active(med_stack, INVALID_ID);
            throughput = throughput * exp(-cur_med.xyz * min(hit.t, 1e4));
        }

        cone_dist = cone_dist + hit.t;
        let tm = resolve_tri_and_mat(hit.tri_idx, hit.inst_idx);
        var tri = triangles[tm.x];
        tri.material_id = tm.y;
        var det_sign = 1.0;
        if (params.scene_counts.x > 0u) {
            let inst = instances[hit.inst_idx];
            det_sign = inst.inv_t_row0.w;
            tri.e1 = xform_inst_vec(inst, tri.e1);
            tri.e2 = xform_inst_vec(inst, tri.e2);
            tri.n0 = normalize(xform_inst_normal(inst, tri.n0));
            tri.n1 = normalize(xform_inst_normal(inst, tri.n1));
            tri.n2 = normalize(xform_inst_normal(inst, tri.n2));
            tri.t0 = normalize(xform_inst_vec(inst, tri.t0));
            tri.t1 = normalize(xform_inst_vec(inst, tri.t1));
            tri.t2 = normalize(xform_inst_vec(inst, tri.t2));
        }
        let mat = materials[tri.material_id];
        let hit_pos = ray_orig + ray_dir * hit.t;
        let w = 1.0 - hit.u - hit.v;
        let interp_n = normalize(tri.n0 * w + tri.n1 * hit.u + tri.n2 * hit.v);
        let geom_n = normalize(cross(tri.e1, tri.e2)) * det_sign;
        let front_face = dot(ray_dir, geom_n) < 0.0;

        var n = interp_n;
        let sm = build_surface_mat(tri, mat, hit.u, hit.v, cone_dist * cone_angle, ray_dir, &n);
        cone_angle = max(cone_angle, sm.roughness * 0.25);

        if (bounce == 0u && diel_bounces == 0u) {
            out.albedo = select(sm.base_color, clamp(sm.emission, vec3<f32>(0.0), vec3<f32>(1.0)), mat.material_type == MAT_EMISSIVE);
            out.normal = n;
            out.depth = hit.t;
            out.hit_primary = 1.0;
        }

        if (mat.material_type == MAT_EMISSIVE) {
            // A prototype has no per-copy light ID. Its transformed edges give
            // the sampling area for this hit, including nonuniform scaling.
            let area = 0.5 * length(cross(tri.e1, tri.e2));
            if (prev_was_delta || area <= 1e-8 || num_lights == 0u) {
                radiance = radiance + throughput * sm.emission;
            } else {
                let cos_light = abs(dot(geom_n, -ray_dir));
                if (cos_light > 1e-6) {
                    let pdf_light = (hit.t * hit.t) / (cos_light * area * f32(num_lights));
                    let w_bsdf = power_heuristic(prev_bsdf_pdf, pdf_light);
                    radiance = radiance + throughput * sm.emission * w_bsdf;
                }
            }
            break;
        }

        if (mat.emissive_tex != INVALID_ID || dot(sm.emission, sm.emission) > 1e-8) {
            radiance = radiance + throughput * sm.emission;
        }

        let wo = -ray_dir;

        if (mat.material_type == MAT_DIFFUSE) {
            radiance = radiance + throughput * sample_direct_lights(hit_pos, n, wo, sm, &rng, ray_counter);
            let wi = sample_cosine_hemisphere(n, rand_f32(&rng), rand_f32(&rng));
            let n_dot_l = max(dot(n, wi), 0.0);
            let pdf = n_dot_l * INV_PI;
            if (pdf <= 1e-7) {
                break;
            }
            throughput = throughput * (sm.base_color * sm.ao);
            ray_orig = hit_pos + n * EPS_HIT;
            ray_dir = wi;
            prev_was_delta = false;
            prev_bsdf_pdf = pdf;
            bounce = bounce + 1u;
        } else if (mat.material_type == MAT_METALLIC_ROUGHNESS) {
            radiance = radiance + throughput * sample_direct_lights(hit_pos, n, wo, sm, &rng, ray_counter);
            let rough = clamp(sm.roughness, 0.02, 1.0);
            let alpha = rough * rough;
            let metallic = clamp(sm.metallic, 0.0, 1.0);
            let p_spec = clamp(mix(0.25, 1.0, metallic), 0.25, 1.0);

            var wi: vec3<f32>;
            if (rand_f32(&rng) < p_spec) {
                let h = sample_ggx_half_vector(n, alpha, rand_f32(&rng), rand_f32(&rng));
                wi = reflect(-wo, h);
            } else {
                wi = sample_cosine_hemisphere(n, rand_f32(&rng), rand_f32(&rng));
            }

            let n_dot_l = dot(n, wi);
            if (n_dot_l <= 0.0) {
                break;
            }
            let eval_res = eval_brdf_and_pdf(sm, n, wo, wi);
            let brdf = eval_res.xyz;
            let pdf = eval_res.w;
            if (pdf <= 1e-7) {
                break;
            }
            throughput = throughput * (brdf * n_dot_l / pdf);
            ray_orig = hit_pos + n * EPS_HIT;
            ray_dir = wi;
            prev_was_delta = false;
            prev_bsdf_pdf = pdf;
            bounce = bounce + 1u;
        } else if (mat.material_type == MAT_DIELECTRIC) {
            var n_eff = select(-interp_n, interp_n, front_face);
            if (dot(wo, n_eff) <= 1e-4) {
                n_eff = select(-geom_n, geom_n, front_face);
            }
            if (dot(wo, n_eff) <= 1e-4) {
                n_eff = normalize(n_eff + wo * (1e-3 - dot(wo, n_eff)));
            }
            let mat_ior = max(sm.ior, 1.01);
            let is_thin = (sm.flags & MAT_FLAG_THIN_WALLED) != 0u;
            let mat_prio = (sm.flags >> MAT_FLAG_DIELECTRIC_PRIO_SHIFT) & 0xFFu;
            let mat_sigma = dielectric_sigma_a(mat);

            var skip_interface = false;
            var eta = 1.0;
            if (is_thin) {
                eta = 1.0 / mat_ior;
            } else if (front_face) {
                let cur_med = med_active(med_stack, INVALID_ID);
                let cur_prio = med_active_prio(med_stack);
                if (med_stack.count > 0u && mat_prio < cur_prio) {
                    med_push(&med_stack, tri.material_id, mat_ior, mat_prio, mat_sigma);
                    skip_interface = true;
                } else {
                    eta = cur_med.w / mat_ior;
                }
            } else {
                let in_idx = med_find(med_stack, tri.material_id);
                if (in_idx >= 0) {
                    let cur_med = med_active(med_stack, INVALID_ID);
                    let cur_prio = med_active_prio(med_stack);
                    let this_prio = med_slot_prio(med_stack, u32(in_idx));
                    if (this_prio < cur_prio) {
                        med_remove(&med_stack, tri.material_id);
                        skip_interface = true;
                    } else {
                        let next_med = med_active(med_stack, tri.material_id);
                        eta = cur_med.w / next_med.w;
                    }
                } else if (med_stack.count == 0u) {
                    eta = mat_ior;
                } else {
                    skip_interface = true;
                }
            }

            if (skip_interface) {
                ray_orig = hit_pos + ray_dir * EPS_HIT;
            } else if (is_thin) {
                let cos_i = clamp(dot(wo, n_eff), 0.0, 1.0);
                let f_val = eval_dielectric_fresnel(cos_i, eta);
                if (rand_f32(&rng) < f_val) {
                    ray_dir = normalize(reflect(-wo, n_eff));
                    ray_orig = hit_pos + n_eff * EPS_HIT;
                } else {
                    ray_orig = hit_pos - n_eff * EPS_HIT;
                    throughput = throughput * sm.base_color;
                }
                prev_was_delta = true;
                prev_bsdf_pdf = 1.0;
            } else if (sm.roughness <= 0.025) {
                let cos_i = clamp(dot(wo, n_eff), 0.0, 1.0);
                let sin2_t = eta * eta * max(0.0, 1.0 - cos_i * cos_i);
                let f_val = eval_dielectric_fresnel(cos_i, eta);
                let r_f = rand_f32(&rng);
                if (sin2_t >= 1.0 || r_f < f_val) {
                    ray_dir = normalize(reflect(-wo, n_eff));
                    ray_orig = hit_pos + n_eff * EPS_HIT;
                } else {
                    let cos_t = sqrt(max(0.0, 1.0 - sin2_t));
                    ray_dir = normalize(-wo * eta + n_eff * (eta * cos_i - cos_t));
                    ray_orig = hit_pos - n_eff * EPS_HIT;
                    if (front_face) {
                        med_push(&med_stack, tri.material_id, mat_ior, mat_prio, mat_sigma);
                    } else {
                        med_remove(&med_stack, tri.material_id);
                    }
                }
                prev_was_delta = true;
                prev_bsdf_pdf = 1.0;
            } else {
                if (sm.roughness > 0.08) {
                    radiance = radiance + throughput * sample_direct_lights(hit_pos, n_eff, wo, sm, &rng, ray_counter);
                }
                let rough = clamp(sm.roughness, 0.025, 1.0);
                let alpha = rough * rough;
                let m = sample_ggx_vndf(n_eff, wo, alpha, rand_f32(&rng), rand_f32(&rng));
                let wo_dot_m = clamp(dot(wo, m), 0.0, 1.0);
                let sin2_t = eta * eta * max(0.0, 1.0 - wo_dot_m * wo_dot_m);
                let f_val = eval_dielectric_fresnel(wo_dot_m, eta);
                let r_f = rand_f32(&rng);
                if (sin2_t >= 1.0 || r_f < f_val) {
                    let wi = normalize(reflect(-wo, m));
                    let n_dot_l = dot(n_eff, wi);
                    if (n_dot_l <= 0.0) { break; }
                    throughput = throughput * min(ggx_g1(n_dot_l, alpha), 1.0);
                    ray_dir = wi;
                    ray_orig = hit_pos + n_eff * EPS_HIT;
                } else {
                    let cos_t = sqrt(max(0.0, 1.0 - sin2_t));
                    let wi = normalize(-wo * eta + m * (eta * wo_dot_m - cos_t));
                    let n_dot_l = -dot(n_eff, wi);
                    if (n_dot_l <= 0.0) { break; }
                    throughput = throughput * min(ggx_g1(n_dot_l, alpha), 1.0);
                    ray_dir = wi;
                    ray_orig = hit_pos - n_eff * EPS_HIT;
                    if (front_face) {
                        med_push(&med_stack, tri.material_id, mat_ior, mat_prio, mat_sigma);
                    } else {
                        med_remove(&med_stack, tri.material_id);
                    }
                }
                prev_was_delta = sm.roughness <= 0.08;
                prev_bsdf_pdf = 1.0;
            }

            if (diel_bounces < max_diel_bounces) {
                diel_bounces = diel_bounces + 1u;
            } else {
                bounce = bounce + 1u;
            }
        } else if (mat.material_type == MAT_SKIN) {
            radiance = radiance + throughput * sample_direct_lights(hit_pos, n, wo, sm, &rng, ray_counter);
            let a1 = clamp(sm.roughness, 0.04, 1.0);
            let a2 = clamp(sm.coat_roughness, 0.15, 0.95);
            var wi: vec3<f32>;
            if (rand_f32(&rng) < 0.28) {
                let alpha = select(a1 * a1, a2 * a2, rand_f32(&rng) < sm.specular_lobe_mix);
                let h = sample_ggx_half_vector(n, alpha, rand_f32(&rng), rand_f32(&rng));
                wi = reflect(-wo, h);
            } else {
                wi = sample_cosine_hemisphere(n, rand_f32(&rng), rand_f32(&rng));
            }
            let n_dot_l = dot(n, wi);
            if (n_dot_l <= 0.0) {
                break;
            }
            let eval_res = eval_brdf_and_pdf(sm, n, wo, wi);
            if (eval_res.w <= 1e-7) {
                break;
            }
            throughput = throughput * (eval_res.xyz * n_dot_l / eval_res.w);
            ray_orig = hit_pos + n * EPS_HIT;
            ray_dir = wi;
            prev_was_delta = false;
            prev_bsdf_pdf = eval_res.w;
            bounce = bounce + 1u;
        } else if (mat.material_type == MAT_EYE) {
            radiance = radiance + throughput * sample_direct_lights(hit_pos, n, wo, sm, &rng, ray_counter);
            let alpha_c = clamp(sm.coat_roughness, 0.01, 0.25);
            var wi: vec3<f32>;
            if (rand_f32(&rng) < 0.45) {
                let h = sample_ggx_half_vector(n, alpha_c * alpha_c, rand_f32(&rng), rand_f32(&rng));
                wi = reflect(-wo, h);
            } else {
                wi = sample_cosine_hemisphere(n, rand_f32(&rng), rand_f32(&rng));
            }
            let n_dot_l = dot(n, wi);
            if (n_dot_l <= 0.0) {
                break;
            }
            let eval_res = eval_brdf_and_pdf(sm, n, wo, wi);
            if (eval_res.w <= 1e-7) {
                break;
            }
            throughput = throughput * (eval_res.xyz * n_dot_l / eval_res.w);
            ray_orig = hit_pos + n * EPS_HIT;
            ray_dir = wi;
            prev_was_delta = false;
            prev_bsdf_pdf = eval_res.w;
            bounce = bounce + 1u;
        } else if (mat.material_type == MAT_HAIR) {
            radiance = radiance + throughput * sample_direct_lights(hit_pos, n, wo, sm, &rng, ray_counter);
            let hemi_n = select(-n, n, rand_f32(&rng) < 0.65);
            let wi = sample_cosine_hemisphere(hemi_n, rand_f32(&rng), rand_f32(&rng));
            let eval_res = eval_brdf_and_pdf(sm, n, wo, wi);
            let cos_w = max(abs(dot(n, wi)), 0.15);
            if (eval_res.w <= 1e-7) {
                break;
            }
            throughput = throughput * (eval_res.xyz * cos_w / eval_res.w);
            ray_orig = hit_pos + select(-n, n, dot(n, wi) >= 0.0) * EPS_HIT;
            ray_dir = wi;
            prev_was_delta = false;
            prev_bsdf_pdf = eval_res.w;
            bounce = bounce + 1u;
        } else if (mat.material_type == MAT_CLOTH) {
            radiance = radiance + throughput * sample_direct_lights(hit_pos, n, wo, sm, &rng, ray_counter);
            let rough = clamp(sm.roughness, 0.04, 1.0);
            let alpha = rough * rough;
            var wi: vec3<f32>;
            let r_pick = rand_f32(&rng);
            if (sm.transmission > 0.0 && r_pick < sm.transmission) {
                wi = sample_cosine_hemisphere(-n, rand_f32(&rng), rand_f32(&rng));
                let eval_res = eval_brdf_and_pdf(sm, n, wo, wi);
                let back_cos = max(-dot(n, wi), 0.0);
                if (eval_res.w <= 1e-7 || back_cos <= 0.0) {
                    break;
                }
                throughput = throughput * (eval_res.xyz * back_cos / eval_res.w);
                ray_orig = hit_pos - n * EPS_HIT;
                ray_dir = wi;
                prev_was_delta = false;
                prev_bsdf_pdf = eval_res.w;
                bounce = bounce + 1u;
            } else {
                if (rand_f32(&rng) < 0.25) {
                    let h = sample_ggx_half_vector(n, alpha, rand_f32(&rng), rand_f32(&rng));
                    wi = reflect(-wo, h);
                } else {
                    wi = sample_cosine_hemisphere(n, rand_f32(&rng), rand_f32(&rng));
                }
                let n_dot_l = dot(n, wi);
                if (n_dot_l <= 0.0) {
                    break;
                }
                let eval_res = eval_brdf_and_pdf(sm, n, wo, wi);
                if (eval_res.w <= 1e-7) {
                    break;
                }
                throughput = throughput * (eval_res.xyz * n_dot_l / eval_res.w);
                ray_orig = hit_pos + n * EPS_HIT;
                ray_dir = wi;
                prev_was_delta = false;
                prev_bsdf_pdf = eval_res.w;
                bounce = bounce + 1u;
            }
        }

        if (bounce >= 2u && mat.material_type != MAT_DIELECTRIC) {
            let p_survive = clamp(max(throughput.x, max(throughput.y, throughput.z)), 0.05, 0.95);
            if (rand_f32(&rng) > p_survive) {
                break;
            }
            throughput = throughput / p_survive;
        }
    }

    out.radiance = max(radiance, vec3<f32>(0.0));
    return out;
}

fn linear_to_srgb_ch(c: f32) -> f32 {
    let x = clamp(c, 0.0, 1.0);
    if (x <= 0.0031308) {
        return x * 12.92;
    }
    return 1.055 * pow(max(x, 1e-6), 1.0 / 2.4) - 0.055;
}

fn linear_to_srgb(rgb: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(
        linear_to_srgb_ch(rgb.x),
        linear_to_srgb_ch(rgb.y),
        linear_to_srgb_ch(rgb.z),
    );
}

fn aces_filmic_narkowicz(x: vec3<f32>) -> vec3<f32> {
    let a = 2.51;
    let b = 0.03;
    let c = 2.43;
    let d = 0.59;
    let e = 0.14;
    return clamp((x * (a * x + b)) / (x * (c * x + d) + e), vec3<f32>(0.0), vec3<f32>(1.0));
}

fn lut3d_normalize(rgb: vec3<f32>) -> vec3<f32> {
    let mode = params.lut_params.y;
    if (mode == LUT_MODE_LINEAR) {
        let span = max(params.lut_domain_max.xyz - params.lut_domain_min.xyz, vec3<f32>(1e-6));
        return clamp((rgb - params.lut_domain_min.xyz) / span, vec3<f32>(0.0), vec3<f32>(1.0));
    }
    let eps = max(params.lut_shaper.x, 1e-6);
    let max_lin = max(params.lut_shaper.y, 1e-3);
    let log_eps = log2(eps);
    let inv_span = 1.0 / max(log2(max_lin + eps) - log_eps, 1e-6);
    let v = max(rgb, vec3<f32>(0.0));
    return clamp((log2(v + vec3<f32>(eps)) - vec3<f32>(log_eps)) * inv_span, vec3<f32>(0.0), vec3<f32>(1.0));
}

fn sample_lut3d_trilinear(rgb: vec3<f32>) -> vec3<f32> {
    let n = params.lut_params.x;
    if (n < 2u) {
        return linear_to_srgb(rgb);
    }
    let u = lut3d_normalize(rgb);
    let scale = f32(n - 1u);
    let cx = u.x * scale;
    let cy = u.y * scale;
    let cz = u.z * scale;

    let max_idx = i32(n) - 2;
    let x0 = min(i32(floor(cx)), max_idx);
    let y0 = min(i32(floor(cy)), max_idx);
    let z0 = min(i32(floor(cz)), max_idx);
    let fx = cx - f32(x0);
    let fy = cy - f32(y0);
    let fz = cz - f32(z0);

    let ni = i32(n);
    let base = i32(params.atlas_offsets.w);
    let idx000 = base + (z0 * ni + y0) * ni + x0;
    let c000 = atlas_tables[idx000].xyz;
    let c100 = atlas_tables[idx000 + 1].xyz;
    let c010 = atlas_tables[idx000 + ni].xyz;
    let c110 = atlas_tables[idx000 + ni + 1].xyz;
    let dz = ni * ni;
    let c001 = atlas_tables[idx000 + dz].xyz;
    let c101 = atlas_tables[idx000 + dz + 1].xyz;
    let c011 = atlas_tables[idx000 + dz + ni].xyz;
    let c111 = atlas_tables[idx000 + dz + ni + 1].xyz;

    let c00 = mix(c000, c100, fx);
    let c10 = mix(c010, c110, fx);
    let c01 = mix(c001, c101, fx);
    let c11 = mix(c011, c111, fx);
    let c0 = mix(c00, c10, fy);
    let c1 = mix(c01, c11, fy);
    return mix(c0, c1, fz);
}

fn pack_rgba8(rgb: vec3<f32>) -> u32 {
    let r = u32(round(clamp(rgb.x, 0.0, 1.0) * 255.0));
    let g = u32(round(clamp(rgb.y, 0.0, 1.0) * 255.0));
    let b = u32(round(clamp(rgb.z, 0.0, 1.0) * 255.0));
    return r | (g << 8u) | (b << 16u) | (255u << 24u);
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

        var prev = vec4<f32>(0.0);
        var prev_alb = vec4<f32>(0.0);
        var prev_nd = vec4<f32>(0.0);
        if (reset_accum == 0u) {
            prev = accum_buffers[px_idx];
            if (aov_enabled) {
                prev_alb = accum_buffers[px_count + px_idx];
                prev_nd = accum_buffers[2u * px_count + px_idx];
            }
        }

        var sum_rgb = prev.xyz;
        var sum_alb = prev_alb.xyz;
        var sum_hits = prev_alb.w;
        var sum_norm = prev_nd.xyz;
        var sum_depth = prev_nd.w;

        for (var s: u32 = 0u; s < samples_per_dispatch; s = s + 1u) {
            let p_out = trace_path(gid.x, gid.y, sample_offset + s, &local_rays);
            sum_rgb = sum_rgb + p_out.radiance;
            if (aov_enabled) {
                sum_alb = sum_alb + p_out.albedo;
                sum_hits = sum_hits + p_out.hit_primary;
                sum_norm = sum_norm + p_out.normal;
                sum_depth = sum_depth + p_out.depth;
            }
        }
        let total_samples = prev.w + f32(samples_per_dispatch);
        accum_buffers[px_idx] = vec4<f32>(sum_rgb, total_samples);
        if (aov_enabled) {
            accum_buffers[px_count + px_idx] = vec4<f32>(sum_alb, sum_hits);
            accum_buffers[2u * px_count + px_idx] = vec4<f32>(sum_norm, sum_depth);
        }

        let mean_hdr = (sum_rgb / max(total_samples, 1.0)) * params.env_sun_radiance.w * params.wb_params.xyz;
        var display_rgb: vec3<f32>;
        let tone_mode = params.rng_params.w;
        if (tone_mode == TONE_LUT3D && params.lut_params.y != LUT_MODE_OFF) {
            let lut_rgb = sample_lut3d_trilinear(mean_hdr);
            if (params.lut_params.z != 0u) {
                display_rgb = lut_rgb;
            } else {
                display_rgb = linear_to_srgb(lut_rgb);
            }
        } else if (tone_mode == TONE_ACES_FILMIC) {
            display_rgb = linear_to_srgb(aces_filmic_narkowicz(mean_hdr));
        } else {
            display_rgb = linear_to_srgb(mean_hdr);
        }

        out_rgba8[px_idx] = pack_rgba8(display_rgb);
    }

    // See the rt-ray-stats allocation in compute_rt.rs for the Naga 24
    // validation errors. Use one storage slice per group, including zeroes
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
