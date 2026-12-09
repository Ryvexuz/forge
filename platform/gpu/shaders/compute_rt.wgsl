// Shared GPU Compute Path-Tracer & OCIO 3D-LUT Display Pipeline.
//
// Features:
// - Flat BVH2 acceleration structure + compact triangles (Moller-Trumbore)
// - Materials: Diffuse (Lambertian), Metallic-Roughness (GGX), Dielectric (Fresnel/refract), Emissive
// - NEE + MIS (Power Heuristic) for triangular area lights & optional analytic sun cone
// - Analytic gradient environment dome light
// - Thin-lens camera with aperture & focus distance
// - Deterministic PCG32 RNG + progressive HDR RGBA32F accumulation
// - Optional 3D LUT (linear or Log2Shaper domain) ACES/sRGB display transform output

const PI: f32 = 3.14159265358979323846;
const INV_PI: f32 = 0.31830988618379067154;
const INVALID_ID: u32 = 0xFFFFFFFFu;
const EPS_HIT: f32 = 1e-4;
const T_MAX_INF: f32 = 1e20;

const MAT_DIFFUSE: u32 = 0u;
const MAT_METALLIC_ROUGHNESS: u32 = 1u;
const MAT_DIELECTRIC: u32 = 2u;
const MAT_EMISSIVE: u32 = 3u;

const LUT_MODE_OFF: u32 = 0u;
const LUT_MODE_LINEAR: u32 = 1u;
const LUT_MODE_LOG2_SHAPER: u32 = 2u;

const TONE_RAW_SRGB: u32 = 0u;
const TONE_ACES_FILMIC: u32 = 1u;
const TONE_LUT3D: u32 = 2u;

struct RtUniforms {
    cam_origin: vec4<f32>,       // xyz = origin, w = fov_y_rad
    cam_forward: vec4<f32>,      // xyz = forward, w = aperture_radius
    cam_right: vec4<f32>,        // xyz = right, w = focus_distance
    cam_up: vec4<f32>,           // xyz = up, w = aspect (width / height)
    env_zenith: vec4<f32>,       // xyz = zenith radiance, w = env_enabled (0 or 1)
    env_horizon: vec4<f32>,      // xyz = horizon radiance, w = sun_cos_half_angle
    env_sun_dir: vec4<f32>,      // xyz = normalized dir toward sun, w = sun_enabled (0 or 1)
    env_sun_radiance: vec4<f32>, // xyz = sun radiance, w = exposure_scale
    img_params: vec4<u32>,       // x = width, y = height, z = samples_per_dispatch, w = max_bounces
    rng_params: vec4<u32>,       // x = base_seed, y = sample_offset, z = reset_accum (0/1), w = tone_map_mode
    scene_counts: vec4<u32>,     // x = node_count, y = tri_count, z = mat_count, w = light_count
    lut_params: vec4<u32>,       // x = lut_size, y = lut_mode, z = lut_is_display_srgb (0/1), w = unused
    lut_shaper: vec4<f32>,       // x = epsilon, y = max_linear, z = unused, w = unused
    lut_domain_min: vec4<f32>,   // xyz = domain_min
    lut_domain_max: vec4<f32>,   // xyz = domain_max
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
    _pad0: u32,
    n0: vec3<f32>,
    _pad1: u32,
    n1: vec3<f32>,
    _pad2: u32,
    n2: vec3<f32>,
    _pad3: u32,
};

struct GpuRtMaterial {
    base_color: vec3<f32>,
    material_type: u32,
    emission: vec3<f32>,
    roughness: f32,
    metallic: f32,
    ior: f32,
    _pad0: f32,
    _pad1: f32,
};

struct GpuRtAreaLight {
    p0: vec3<f32>,
    area: f32,
    e1: vec3<f32>,
    tri_index: u32,
    e2: vec3<f32>,
    _pad0: u32,
    emission: vec3<f32>,
    _pad1: f32,
};

struct HitInfo {
    hit: bool,
    t: f32,
    u: f32,
    v: f32,
    tri_idx: u32,
};

@group(0) @binding(0) var<uniform> params: RtUniforms;
@group(0) @binding(1) var<storage, read> bvh_nodes: array<GpuBvhNode>;
@group(0) @binding(2) var<storage, read> triangles: array<GpuRtTriangle>;
@group(0) @binding(3) var<storage, read> materials: array<GpuRtMaterial>;
@group(0) @binding(4) var<storage, read> lights: array<GpuRtAreaLight>;
@group(0) @binding(5) var<storage, read> lut3d: array<vec4<f32>>;
@group(0) @binding(6) var<storage, read_write> accum_hdr: array<vec4<f32>>;
@group(0) @binding(7) var<storage, read_write> out_rgba8: array<u32>;
@group(0) @binding(8) var<storage, read_write> ray_stats: array<atomic<u32>>;

var<workgroup> wg_rays: atomic<u32>;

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
    var s = pcg_hash(px ^ pcg_hash(py) ^ pcg_hash(sample_idx) ^ pcg_hash(base_seed));
    if (s == 0u) {
        s = 1u;
    }
    return s;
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

fn intersect_triangle(orig: vec3<f32>, dir: vec3<f32>, t_max: f32, tri_idx: u32, best: ptr<function, HitInfo>) {
    let tri = triangles[tri_idx];
    let pvec = cross(dir, tri.e2);
    let det = dot(tri.e1, pvec);
    if (abs(det) < 1e-8) {
        return;
    }
    let inv_det = 1.0 / det;
    let tvec = orig - tri.p0;
    let u = dot(tvec, pvec) * inv_det;
    if (u < 0.0 || u > 1.0) {
        return;
    }
    let qvec = cross(tvec, tri.e1);
    let v = dot(dir, qvec) * inv_det;
    if (v < 0.0 || u + v > 1.0) {
        return;
    }
    let t = dot(tri.e2, qvec) * inv_det;
    if (t > 1e-5 && t < t_max) {
        (*best).hit = true;
        (*best).t = t;
        (*best).u = u;
        (*best).v = v;
        (*best).tri_idx = tri_idx;
    }
}

fn trace_closest(orig: vec3<f32>, dir: vec3<f32>, ray_counter: ptr<function, u32>) -> HitInfo {
    *ray_counter = *ray_counter + 1u;
    var best: HitInfo;
    best.hit = false;
    best.t = T_MAX_INF;
    best.u = 0.0;
    best.v = 0.0;
    best.tri_idx = 0u;

    let node_count = params.scene_counts.x;
    if (node_count == 0u) {
        return best;
    }

    let inv_dir = safe_inv_dir(dir);
    if (intersect_aabb(orig, inv_dir, bvh_nodes[0].aabb_min, bvh_nodes[0].aabb_max, best.t) < 0.0) {
        return best;
    }

    var stack: array<u32, 64>;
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
                intersect_triangle(orig, dir, best.t, first + i, &best);
            }
        } else {
            let left_idx = node_idx + 1u;
            let right_idx = node.right_or_first;
            let t_left = intersect_aabb(orig, inv_dir, bvh_nodes[left_idx].aabb_min, bvh_nodes[left_idx].aabb_max, best.t);
            let t_right = intersect_aabb(orig, inv_dir, bvh_nodes[right_idx].aabb_min, bvh_nodes[right_idx].aabb_max, best.t);
            if (t_left >= 0.0 && t_right >= 0.0) {
                if (t_left <= t_right) {
                    if (sp < 64) { stack[sp] = right_idx; sp = sp + 1; }
                    if (sp < 64) { stack[sp] = left_idx; sp = sp + 1; }
                } else {
                    if (sp < 64) { stack[sp] = left_idx; sp = sp + 1; }
                    if (sp < 64) { stack[sp] = right_idx; sp = sp + 1; }
                }
            } else if (t_left >= 0.0) {
                if (sp < 64) { stack[sp] = left_idx; sp = sp + 1; }
            } else if (t_right >= 0.0) {
                if (sp < 64) { stack[sp] = right_idx; sp = sp + 1; }
            }
        }
    }

    return best;
}

fn trace_occluded(orig: vec3<f32>, dir: vec3<f32>, t_max: f32, ray_counter: ptr<function, u32>) -> bool {
    *ray_counter = *ray_counter + 1u;
    let node_count = params.scene_counts.x;
    if (node_count == 0u) {
        return false;
    }
    let inv_dir = safe_inv_dir(dir);
    if (intersect_aabb(orig, inv_dir, bvh_nodes[0].aabb_min, bvh_nodes[0].aabb_max, t_max) < 0.0) {
        return false;
    }

    var stack: array<u32, 64>;
    var sp: i32 = 1;
    stack[0] = 0u;
    var tmp: HitInfo;
    tmp.hit = false;
    tmp.t = t_max;

    while (sp > 0) {
        sp = sp - 1;
        let node_idx = stack[sp];
        let node = bvh_nodes[node_idx];
        if (node.tri_count > 0u) {
            let first = node.right_or_first;
            let count = node.tri_count;
            for (var i: u32 = 0u; i < count; i = i + 1u) {
                intersect_triangle(orig, dir, t_max, first + i, &tmp);
                if (tmp.hit) {
                    return true;
                }
            }
        } else {
            let left_idx = node_idx + 1u;
            let right_idx = node.right_or_first;
            let t_left = intersect_aabb(orig, inv_dir, bvh_nodes[left_idx].aabb_min, bvh_nodes[left_idx].aabb_max, t_max);
            let t_right = intersect_aabb(orig, inv_dir, bvh_nodes[right_idx].aabb_min, bvh_nodes[right_idx].aabb_max, t_max);
            if (t_left >= 0.0 && sp < 64) {
                stack[sp] = left_idx;
                sp = sp + 1;
            }
            if (t_right >= 0.0 && sp < 64) {
                stack[sp] = right_idx;
                sp = sp + 1;
            }
        }
    }

    return false;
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

fn eval_brdf_and_pdf(
    mat: GpuRtMaterial,
    n: vec3<f32>,
    wo: vec3<f32>,
    wi: vec3<f32>,
) -> vec4<f32> {
    // Returns xyz = f(wo, wi), w = pdf(wo, wi)
    let n_dot_l = dot(n, wi);
    let n_dot_v = dot(n, wo);
    if (n_dot_l <= 0.0 || n_dot_v <= 0.0) {
        return vec4<f32>(0.0);
    }

    if (mat.material_type == MAT_DIFFUSE) {
        let f = mat.base_color * INV_PI;
        let pdf = n_dot_l * INV_PI;
        return vec4<f32>(f, pdf);
    }

    if (mat.material_type == MAT_METALLIC_ROUGHNESS) {
        let rough = clamp(mat.roughness, 0.02, 1.0);
        let alpha = rough * rough;
        let metallic = clamp(mat.metallic, 0.0, 1.0);
        let h = normalize(wo + wi);
        let n_dot_h = max(dot(n, h), 0.0);
        let v_dot_h = max(dot(wo, h), 0.0);

        let f0 = mix(vec3<f32>(0.04), mat.base_color, metallic);
        let f_term = fresnel_schlick(v_dot_h, f0);
        let d_term = ggx_d(n_dot_h, alpha);
        let g_term = ggx_g1(n_dot_v, alpha) * ggx_g1(n_dot_l, alpha);
        let spec = (f_term * d_term * g_term) / max(4.0 * n_dot_v * n_dot_l, 1e-6);

        let kd = (vec3<f32>(1.0) - f_term) * (1.0 - metallic);
        let diff = kd * mat.base_color * INV_PI;

        let p_spec = clamp(mix(0.25, 1.0, metallic), 0.25, 1.0);
        let pdf_spec = (d_term * n_dot_h) / max(4.0 * v_dot_h, 1e-6);
        let pdf_diff = n_dot_l * INV_PI;
        let pdf = p_spec * pdf_spec + (1.0 - p_spec) * pdf_diff;
        return vec4<f32>(diff + spec, pdf);
    }

    return vec4<f32>(0.0);
}

fn eval_env(dir: vec3<f32>, include_sun: bool) -> vec3<f32> {
    var rad = vec3<f32>(0.0);
    if (params.env_zenith.w > 0.5) {
        if (dir.y >= 0.0) {
            let t = pow(clamp(dir.y, 0.0, 1.0), 0.6);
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

fn sample_cone(axis: vec3<f32>, cos_max: f32, u1: f32, u2: f32) -> vec3<f32> {
    let cos_theta = mix(cos_max, 1.0, u1);
    let sin_theta = sqrt(max(0.0, 1.0 - cos_theta * cos_theta));
    let phi = 2.0 * PI * u2;
    let local_d = vec3<f32>(cos(phi) * sin_theta, sin(phi) * sin_theta, cos_theta);
    return normalize(build_onb(axis) * local_d);
}

fn sample_direct_lights(
    hit_pos: vec3<f32>,
    n: vec3<f32>,
    wo: vec3<f32>,
    mat: GpuRtMaterial,
    rng: ptr<function, u32>,
    ray_counter: ptr<function, u32>,
) -> vec3<f32> {
    var direct = vec3<f32>(0.0);
    let num_lights = params.scene_counts.w;

    // 1. Area lights NEE + MIS
    if (num_lights > 0u) {
        let light_pick = min(u32(rand_f32(rng) * f32(num_lights)), num_lights - 1u);
        let light = lights[light_pick];
        let r1 = rand_f32(rng);
        let r2 = rand_f32(rng);
        let sr1 = sqrt(r1);
        let b0 = 1.0 - sr1;
        let b1 = sr1 * (1.0 - r2);
        let b2 = sr1 * r2;
        let light_pt = light.p0 + light.e1 * b1 + light.e2 * b2;

        let to_light = light_pt - hit_pos;
        let dist2 = dot(to_light, to_light);
        let dist = sqrt(max(dist2, 1e-12));
        let wi = to_light / dist;
        let cos_surf = dot(n, wi);

        if (cos_surf > 0.0 && dist > 1e-4) {
            let light_n = normalize(cross(light.e1, light.e2));
            let cos_light = abs(dot(light_n, -wi));
            if (cos_light > 1e-6 && light.area > 1e-8) {
                let pdf_light = dist2 / (cos_light * light.area * f32(num_lights));
                let eval_res = eval_brdf_and_pdf(mat, n, wo, wi);
                let brdf = eval_res.xyz;
                let pdf_bsdf = eval_res.w;
                if (pdf_light > 1e-8 && pdf_bsdf > 1e-8) {
                    let shadow_orig = hit_pos + n * EPS_HIT;
                    let occluded = trace_occluded(shadow_orig, wi, dist - 2.0 * EPS_HIT, ray_counter);
                    if (!occluded) {
                        let w_mis = power_heuristic(pdf_light, pdf_bsdf);
                        direct = direct + brdf * light.emission * (cos_surf * w_mis / pdf_light);
                    }
                }
            }
        }
    }

    // 2. Analytic sun cone NEE + MIS
    if (params.env_sun_dir.w > 0.5) {
        let cos_max = params.env_horizon.w;
        let u1 = rand_f32(rng);
        let u2 = rand_f32(rng);
        let wi = sample_cone(params.env_sun_dir.xyz, cos_max, u1, u2);
        let cos_surf = dot(n, wi);
        if (cos_surf > 0.0) {
            let omega = max(2.0 * PI * (1.0 - cos_max), 1e-7);
            let pdf_sun = 1.0 / omega;
            let eval_res = eval_brdf_and_pdf(mat, n, wo, wi);
            let brdf = eval_res.xyz;
            let pdf_bsdf = eval_res.w;
            if (pdf_bsdf > 1e-8) {
                let shadow_orig = hit_pos + n * EPS_HIT;
                let occluded = trace_occluded(shadow_orig, wi, T_MAX_INF, ray_counter);
                if (!occluded) {
                    let w_mis = power_heuristic(pdf_sun, pdf_bsdf);
                    direct = direct + brdf * params.env_sun_radiance.xyz * (cos_surf * w_mis / pdf_sun);
                }
            }
        }
    }

    return direct;
}

fn trace_path(
    px: u32,
    py: u32,
    sample_idx: u32,
    ray_counter: ptr<function, u32>,
) -> vec3<f32> {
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

    var ray_orig = params.cam_origin.xyz;
    var ray_dir = pinhole_dir;
    let aperture = params.cam_forward.w;
    if (aperture > 0.0) {
        let disk = sample_concentric_disk(rand_f32(&rng), rand_f32(&rng)) * aperture;
        let focus_pt = ray_orig + pinhole_dir * params.cam_right.w;
        ray_orig = ray_orig + params.cam_right.xyz * disk.x + params.cam_up.xyz * disk.y;
        ray_dir = normalize(focus_pt - ray_orig);
    }

    var radiance = vec3<f32>(0.0);
    var throughput = vec3<f32>(1.0);
    var prev_was_delta = true;
    var prev_bsdf_pdf = 1.0;

    let max_bounces = params.img_params.w;
    let num_lights = params.scene_counts.w;

    for (var bounce: u32 = 0u; bounce < max_bounces; bounce = bounce + 1u) {
        let hit = trace_closest(ray_orig, ray_dir, ray_counter);
        if (!hit.hit) {
            if (prev_was_delta || params.env_sun_dir.w < 0.5) {
                radiance = radiance + throughput * eval_env(ray_dir, true);
            } else {
                let sky_only = eval_env(ray_dir, false);
                var sun_contrib = vec3<f32>(0.0);
                if (dot(ray_dir, params.env_sun_dir.xyz) >= params.env_horizon.w) {
                    let omega = max(2.0 * PI * (1.0 - params.env_horizon.w), 1e-7);
                    let pdf_sun = 1.0 / omega;
                    let w_bsdf = power_heuristic(prev_bsdf_pdf, pdf_sun);
                    sun_contrib = params.env_sun_radiance.xyz * w_bsdf;
                }
                radiance = radiance + throughput * (sky_only + sun_contrib);
            }
            break;
        }

        let tri = triangles[hit.tri_idx];
        let mat = materials[tri.material_id];
        let hit_pos = ray_orig + ray_dir * hit.t;
        let w = 1.0 - hit.u - hit.v;
        let interp_n = normalize(tri.n0 * w + tri.n1 * hit.u + tri.n2 * hit.v);
        let geom_n = normalize(cross(tri.e1, tri.e2));
        let front_face = dot(ray_dir, geom_n) < 0.0;
        let n = select(-interp_n, interp_n, dot(interp_n, ray_dir) < 0.0);

        if (mat.material_type == MAT_EMISSIVE) {
            if (prev_was_delta || tri.light_id == INVALID_ID || num_lights == 0u) {
                radiance = radiance + throughput * mat.emission;
            } else {
                let light = lights[tri.light_id];
                let cos_light = abs(dot(geom_n, -ray_dir));
                if (cos_light > 1e-6 && light.area > 1e-8) {
                    let pdf_light = (hit.t * hit.t) / (cos_light * light.area * f32(num_lights));
                    let w_bsdf = power_heuristic(prev_bsdf_pdf, pdf_light);
                    radiance = radiance + throughput * mat.emission * w_bsdf;
                }
            }
            break;
        }

        let wo = -ray_dir;

        if (mat.material_type == MAT_DIFFUSE) {
            radiance = radiance + throughput * sample_direct_lights(hit_pos, n, wo, mat, &rng, ray_counter);
            let wi = sample_cosine_hemisphere(n, rand_f32(&rng), rand_f32(&rng));
            let n_dot_l = max(dot(n, wi), 0.0);
            let pdf = n_dot_l * INV_PI;
            if (pdf <= 1e-7) {
                break;
            }
            throughput = throughput * mat.base_color;
            ray_orig = hit_pos + n * EPS_HIT;
            ray_dir = wi;
            prev_was_delta = false;
            prev_bsdf_pdf = pdf;
        } else if (mat.material_type == MAT_METALLIC_ROUGHNESS) {
            radiance = radiance + throughput * sample_direct_lights(hit_pos, n, wo, mat, &rng, ray_counter);

            let rough = clamp(mat.roughness, 0.02, 1.0);
            let alpha = rough * rough;
            let metallic = clamp(mat.metallic, 0.0, 1.0);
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
            let eval_res = eval_brdf_and_pdf(mat, n, wo, wi);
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
        } else if (mat.material_type == MAT_DIELECTRIC) {
            let n_eff = select(-interp_n, interp_n, front_face);
            let ior = max(mat.ior, 1.01);
            let eta = select(ior, 1.0 / ior, front_face);
            let cos_theta = min(dot(wo, n_eff), 1.0);
            let sin2_t = eta * eta * max(0.0, 1.0 - cos_theta * cos_theta);
            let r0_sqrt = (1.0 - eta) / (1.0 + eta);
            let r0 = r0_sqrt * r0_sqrt;
            let fresnel = r0 + (1.0 - r0) * pow(1.0 - cos_theta, 5.0);

            if (sin2_t > 1.0 || rand_f32(&rng) < fresnel) {
                ray_dir = normalize(reflect(ray_dir, n_eff));
                ray_orig = hit_pos + n_eff * EPS_HIT;
            } else {
                ray_dir = normalize(refract(ray_dir, n_eff, eta));
                ray_orig = hit_pos - n_eff * EPS_HIT;
            }
            throughput = throughput * mat.base_color;
            prev_was_delta = true;
            prev_bsdf_pdf = 1.0;
        }

        // Russian roulette after bounce 2
        if (bounce >= 2u) {
            let p_survive = clamp(max(throughput.x, max(throughput.y, throughput.z)), 0.05, 0.95);
            if (rand_f32(&rng) > p_survive) {
                break;
            }
            throughput = throughput / p_survive;
        }
    }

    return max(radiance, vec3<f32>(0.0));
}

fn linear_to_srgb_ch(c: f32) -> f32 {
    let x = clamp(c, 0.0, 1.0);
    if (x <= 0.0031308) {
        return x * 12.92;
    }
    return 1.055 * pow(x, 1.0 / 2.4) - 0.055;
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
    // LUT_MODE_LOG2_SHAPER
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
    let idx000 = (z0 * ni + y0) * ni + x0;
    let c000 = lut3d[idx000].xyz;
    let c100 = lut3d[idx000 + 1].xyz;
    let c010 = lut3d[idx000 + ni].xyz;
    let c110 = lut3d[idx000 + ni + 1].xyz;
    let dz = ni * ni;
    let c001 = lut3d[idx000 + dz].xyz;
    let c101 = lut3d[idx000 + dz + 1].xyz;
    let c011 = lut3d[idx000 + dz + ni].xyz;
    let c111 = lut3d[idx000 + dz + ni + 1].xyz;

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
) {
    if (local_idx == 0u) {
        atomicStore(&wg_rays, 0u);
    }
    workgroupBarrier();

    let width = params.img_params.x;
    let height = params.img_params.y;
    var local_rays: u32 = 0u;

    if (gid.x < width && gid.y < height) {
        let px_idx = gid.y * width + gid.x;
        let samples_per_dispatch = params.img_params.z;
        let sample_offset = params.rng_params.y;
        let reset_accum = params.rng_params.z;

        var prev = vec4<f32>(0.0);
        if (reset_accum == 0u) {
            prev = accum_hdr[px_idx];
        }

        var sum_rgb = prev.xyz;
        for (var s: u32 = 0u; s < samples_per_dispatch; s = s + 1u) {
            sum_rgb = sum_rgb + trace_path(gid.x, gid.y, sample_offset + s, &local_rays);
        }
        let total_samples = prev.w + f32(samples_per_dispatch);
        accum_hdr[px_idx] = vec4<f32>(sum_rgb, total_samples);

        let mean_hdr = (sum_rgb / max(total_samples, 1.0)) * params.env_sun_radiance.w;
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
        atomicAdd(&wg_rays, local_rays);
    }

    workgroupBarrier();
    if (local_idx == 0u) {
        let rays = atomicLoad(&wg_rays);
        if (rays > 0u) {
            atomicAdd(&ray_stats[0], rays);
        }
    }
}
