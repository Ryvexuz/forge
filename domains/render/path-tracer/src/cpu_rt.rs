//! Multi-threaded CPU path tracer parameterized over [`CpuRtAccel`].
//!
//! Mirrors `platform/gpu/shaders/hw_ray_query.wgsl` 1:1 (including instanced scene
//! transforms, dielectric Beer-Lambert absorption without artificial density scaling,
//! unbiased rough dielectric NEE, and MIS direct lighting) while running across CPU
//! worker threads on top of either Intel Embree 4 (`Embree4Accel`) or our own `TreeAccel`.

use std::cell::UnsafeCell;
use std::f32::consts::PI;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use gpu::compute_rt::{
    GpuHdriEnvMap, GpuLut3D, GpuRtMaterial, GpuRtTriangle, GpuTextureAtlas, INVALID_ID, MAT_CLOTH,
    MAT_DIELECTRIC, MAT_DIFFUSE, MAT_EMISSIVE, MAT_EYE, MAT_FLAG_ALPHA_STOCHASTIC,
    MAT_FLAG_DIELECTRIC_PRIO_MASK, MAT_FLAG_DIELECTRIC_PRIO_SHIFT, MAT_FLAG_EXPLICIT_ABSORPTION,
    MAT_FLAG_OPACITY_FROM_ALPHA, MAT_FLAG_ORM_PACKED, MAT_FLAG_THIN_WALLED, MAT_HAIR,
    MAT_METALLIC_ROUGHNESS, MAT_SKIN, RayTracingBackend, RtCamera, RtEnvironment, RtRenderOptions,
    RtRenderOutput, RtScene, RtToneMapMode, white_balance_rgb,
};

use crate::embree_rt::{CpuRtAccel, resolve_hit_triangle};

const INV_PI: f32 = std::f32::consts::FRAC_1_PI;
const EPS_HIT: f32 = 1e-4;
const T_MAX_INF: f32 = 1e20;
const CHUNK_ROWS: usize = 8;

#[inline]
fn add3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

#[inline]
fn sub3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

#[inline]
fn mul3_s(a: [f32; 3], s: f32) -> [f32; 3] {
    [a[0] * s, a[1] * s, a[2] * s]
}

#[inline]
fn mul3_c(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] * b[0], a[1] * b[1], a[2] * b[2]]
}

#[inline]
fn lerp3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

#[inline]
fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
fn cross3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[inline]
fn len3(v: [f32; 3]) -> f32 {
    dot3(v, v).sqrt()
}

#[inline]
fn normalize3(v: [f32; 3]) -> [f32; 3] {
    let l = len3(v);
    if l > 1e-12 && l.is_finite() {
        [v[0] / l, v[1] / l, v[2] / l]
    } else {
        [0.0, 1.0, 0.0]
    }
}

#[inline]
fn reflect3(i: [f32; 3], n: [f32; 3]) -> [f32; 3] {
    sub3(i, mul3_s(n, 2.0 * dot3(n, i)))
}

#[inline]
fn refract3(i: [f32; 3], n: [f32; 3], eta: f32) -> [f32; 3] {
    let cosi = (-dot3(n, i)).clamp(-1.0, 1.0);
    let k = 1.0 - eta * eta * (1.0 - cosi * cosi);
    if k < 0.0 {
        [0.0; 3]
    } else {
        add3(mul3_s(i, eta), mul3_s(n, eta * cosi - k.sqrt()))
    }
}

#[inline]
fn pcg_next(state: &mut u32) -> u32 {
    let old = *state;
    *state = old.wrapping_mul(747_796_405).wrapping_add(2_891_336_453);
    let word = ((old >> ((old >> 28) + 4)) ^ old).wrapping_mul(277_803_737);
    (word >> 22) ^ word
}

#[inline]
fn pcg_hash(v: u32) -> u32 {
    let mut s = v;
    pcg_next(&mut s)
}

#[inline]
fn rand_f32(state: &mut u32) -> f32 {
    (pcg_next(state) as f32) * (1.0 / 4_294_967_296.0)
}

#[inline]
fn init_rng(px: u32, py: u32, sample_idx: u32, base_seed: u32) -> u32 {
    // Same ordered dimension mix as compute_rt and both GPU paths.
    let sequence = pcg_hash(sample_idx ^ pcg_hash(base_seed));
    let s = pcg_hash(px ^ pcg_hash(py ^ sequence));
    if s == 0 { 1 } else { s }
}

#[inline]
fn build_onb(n: [f32; 3]) -> [[f32; 3]; 3] {
    let up = if n[2].abs() < 0.999 {
        [0.0, 0.0, 1.0]
    } else {
        [1.0, 0.0, 0.0]
    };
    let t = normalize3(cross3(up, n));
    let b = cross3(n, t);
    [t, b, n]
}

#[inline]
fn mul_onb(onb: [[f32; 3]; 3], v: [f32; 3]) -> [f32; 3] {
    normalize3([
        onb[0][0] * v[0] + onb[1][0] * v[1] + onb[2][0] * v[2],
        onb[0][1] * v[0] + onb[1][1] * v[1] + onb[2][1] * v[2],
        onb[0][2] * v[0] + onb[1][2] * v[1] + onb[2][2] * v[2],
    ])
}

fn sample_concentric_disk(u1: f32, u2: f32) -> [f32; 2] {
    let sx = 2.0 * u1 - 1.0;
    let sy = 2.0 * u2 - 1.0;
    if sx == 0.0 && sy == 0.0 {
        return [0.0, 0.0];
    }
    let (r, theta) = if sx.abs() > sy.abs() {
        (sx, (PI * 0.25) * (sy / sx))
    } else {
        (sy, (PI * 0.5) - (PI * 0.25) * (sx / sy))
    };
    [r * theta.cos(), r * theta.sin()]
}

fn sample_cosine_hemisphere(n: [f32; 3], u1: f32, u2: f32) -> [f32; 3] {
    let d = sample_concentric_disk(u1, u2);
    let z = (1.0 - d[0] * d[0] - d[1] * d[1]).max(0.0).sqrt();
    mul_onb(build_onb(n), [d[0], d[1], z])
}

fn sample_ggx_half(n: [f32; 3], alpha: f32, u1: f32, u2: f32) -> [f32; 3] {
    let phi = 2.0 * PI * u1;
    let a2 = alpha * alpha;
    let cos_t = ((1.0 - u2) / (1.0 + (a2 - 1.0) * u2).max(1e-8))
        .max(0.0)
        .sqrt();
    let sin_t = (1.0 - cos_t * cos_t).max(0.0).sqrt();
    mul_onb(build_onb(n), [phi.cos() * sin_t, phi.sin() * sin_t, cos_t])
}

fn sample_ggx_vndf(n: [f32; 3], wo: [f32; 3], alpha: f32, u1: f32, u2: f32) -> [f32; 3] {
    let onb = build_onb(n);
    let (t1, t2) = (onb[0], onb[1]);
    let ve = [dot3(wo, t1), dot3(wo, t2), dot3(wo, n).max(1e-4)];
    let vh = normalize3([alpha * ve[0], alpha * ve[1], ve[2]]);
    let lensq = vh[0] * vh[0] + vh[1] * vh[1];
    let vt1 = if lensq > 1e-10 {
        let inv = 1.0 / lensq.sqrt();
        [-vh[1] * inv, vh[0] * inv, 0.0]
    } else {
        [1.0, 0.0, 0.0]
    };
    let vt2 = cross3(vh, vt1);
    let r = u1.clamp(0.0, 0.999_999).sqrt();
    let phi = 2.0 * PI * u2;
    let p1 = r * phi.cos();
    let mut p2 = r * phi.sin();
    let s = 0.5 * (1.0 + vh[2]);
    p2 = (1.0 - s) * (1.0 - p1 * p1).max(0.0).sqrt() + s * p2;
    let pz = (1.0 - p1 * p1 - p2 * p2).max(0.0).sqrt();
    let nh = [
        p1 * vt1[0] + p2 * vt2[0] + pz * vh[0],
        p1 * vt1[1] + p2 * vt2[1] + pz * vh[1],
        p1 * vt1[2] + p2 * vt2[2] + pz * vh[2],
    ];
    let ne = normalize3([alpha * nh[0], alpha * nh[1], nh[2].max(0.0)]);
    normalize3(add3(
        mul3_s(t1, ne[0]),
        add3(mul3_s(t2, ne[1]), mul3_s(n, ne[2])),
    ))
}

#[inline]
fn power_heuristic(a: f32, b: f32) -> f32 {
    let a2 = a * a;
    let d = a2 + b * b;
    if d > 1e-12 { a2 / d } else { 0.0 }
}

#[inline]
fn fresnel_schlick(cos_t: f32, f0: [f32; 3]) -> [f32; 3] {
    let m = (1.0 - cos_t).clamp(0.0, 1.0);
    let m5 = m * m * m * m * m;
    [
        f0[0] + (1.0 - f0[0]) * m5,
        f0[1] + (1.0 - f0[1]) * m5,
        f0[2] + (1.0 - f0[2]) * m5,
    ]
}

#[inline]
fn ggx_d(n_dot_h: f32, alpha: f32) -> f32 {
    let a2 = alpha * alpha;
    let d = n_dot_h * n_dot_h * (a2 - 1.0) + 1.0;
    a2 / (PI * d * d).max(1e-8)
}

#[inline]
fn ggx_g1(n_dot_x: f32, alpha: f32) -> f32 {
    let a2 = alpha * alpha;
    let denom = n_dot_x + (a2 + (1.0 - a2) * n_dot_x * n_dot_x).max(1e-8).sqrt();
    (2.0 * n_dot_x) / denom.max(1e-8)
}

#[inline]
fn eval_dielectric_fresnel(cos_i_in: f32, eta: f32) -> f32 {
    let cos_i = cos_i_in.clamp(0.0, 1.0);
    let sin2_t = eta * eta * (1.0 - cos_i * cos_i).max(0.0);
    if sin2_t >= 1.0 {
        return 1.0;
    }
    let cos_t = (1.0 - sin2_t).max(0.0).sqrt();
    let rs = (eta * cos_i - cos_t) / (eta * cos_i + cos_t).max(1e-6);
    let rp = (cos_i - eta * cos_t) / (cos_i + eta * cos_t).max(1e-6);
    (0.5 * (rs * rs + rp * rp)).clamp(0.0, 1.0)
}

/// Physical Beer-Lambert absorption coefficient `sigma_a = -ln(T)` per unit distance.
#[inline]
fn dielectric_sigma_a(mat: &GpuRtMaterial) -> [f32; 3] {
    if (mat.flags & MAT_FLAG_EXPLICIT_ABSORPTION) != 0 {
        return [
            mat.subsurface_radius[0].max(0.0),
            mat.subsurface_radius[1].max(0.0),
            mat.subsurface_radius[2].max(0.0),
        ];
    }
    if (mat.flags & MAT_FLAG_THIN_WALLED) != 0 {
        return [0.0; 3];
    }
    [
        (-mat.base_color[0].clamp(1e-3, 1.0).ln()).max(0.0),
        (-mat.base_color[1].clamp(1e-3, 1.0).ln()).max(0.0),
        (-mat.base_color[2].clamp(1e-3, 1.0).ln()).max(0.0),
    ]
}

#[derive(Clone, Copy)]
struct CpuMedEntry {
    mat_id: u32,
    ior: f32,
    prio: u32,
    sigma: [f32; 3],
}

fn med_active(stack: &[CpuMedEntry], skip_mat: Option<u32>) -> (f32, u32, [f32; 3]) {
    let mut best_ior = 1.0_f32;
    let mut best_prio = 0_u32;
    let mut best_sig = [0.0_f32; 3];
    let mut found = false;
    for e in stack {
        if Some(e.mat_id) == skip_mat {
            continue;
        }
        if !found || e.prio >= best_prio {
            found = true;
            best_prio = e.prio;
            best_ior = e.ior;
            best_sig = e.sigma;
        }
    }
    (best_ior, best_prio, best_sig)
}

fn med_push(stack: &mut Vec<CpuMedEntry>, entry: CpuMedEntry) {
    if let Some(slot) = stack.iter_mut().find(|e| e.mat_id == entry.mat_id) {
        *slot = entry;
    } else if stack.len() < 4 {
        stack.push(entry);
    }
}

fn med_remove(stack: &mut Vec<CpuMedEntry>, mat_id: u32) {
    if let Some(pos) = stack.iter().position(|e| e.mat_id == mat_id) {
        stack.remove(pos);
    }
}

#[inline]
fn tex_lod(atlas: &GpuTextureAtlas, tex_id: u32, cone_radius: f32, n_dot_v: f32) -> f32 {
    if let Some(desc) = atlas.desc(tex_id) {
        let dim = desc.width.max(desc.height) as f32;
        (cone_radius * dim / n_dot_v.abs().max(0.15))
            .max(1.0)
            .log2()
            .max(0.0)
    } else {
        0.0
    }
}

fn hit_is_opaque(
    scene: &RtScene,
    tri: &GpuRtTriangle,
    mat: &GpuRtMaterial,
    u: f32,
    v: f32,
    cone_radius: f32,
    rng: &mut u32,
) -> bool {
    if mat.opacity_tex == INVALID_ID && mat.opacity >= 0.999 {
        return true;
    }
    let w = 1.0 - u - v;
    let uv = [
        (tri.uv0[0] * w + tri.uv1[0] * u + tri.uv2[0] * v) * mat.uv_scale[0] + mat.uv_offset[0],
        (tri.uv0[1] * w + tri.uv1[1] * u + tri.uv2[1] * v) * mat.uv_scale[1] + mat.uv_offset[1],
    ];
    let mut alpha = mat.opacity;
    if mat.opacity_tex != INVALID_ID {
        let lod = tex_lod(&scene.texture_atlas, mat.opacity_tex, cone_radius, 1.0);
        let s = scene.texture_atlas.sample_rgba(mat.opacity_tex, uv, lod);
        let use_w =
            (mat.flags & MAT_FLAG_OPACITY_FROM_ALPHA) != 0 || mat.opacity_tex == mat.albedo_tex;
        alpha *= if use_w { s[3] } else { s[0] };
    }
    if (mat.flags & MAT_FLAG_ALPHA_STOCHASTIC) != 0 {
        return rand_f32(rng) <= alpha;
    }
    if mat.alpha_cutoff > 0.0 {
        return alpha >= mat.alpha_cutoff;
    }
    alpha >= 0.999 || rand_f32(rng) <= alpha
}

struct AccelHitResolved {
    t: f32,
    u: f32,
    v: f32,
    tri: GpuRtTriangle,
    det_sign: f32,
}

struct TraceRay {
    orig: [f32; 3],
    dir: [f32; 3],
}

fn trace_closest(
    scene: &RtScene,
    accel: &dyn CpuRtAccel,
    TraceRay { orig, dir }: TraceRay,
    cone_radius: f32,
    has_cutout_mats: bool,
    rng: &mut u32,
    rays: &mut u64,
) -> Option<AccelHitResolved> {
    if !has_cutout_mats {
        *rays += 1;
        let hit = accel.intersect_closest(orig, dir, 1e-5, T_MAX_INF)?;
        let (tri, det_sign) = resolve_hit_triangle(scene, hit);
        return Some(AccelHitResolved {
            t: hit.t,
            u: hit.u,
            v: hit.v,
            tri,
            det_sign,
        });
    }

    let mut cur_orig = orig;
    let mut accum_t = 0.0_f32;
    for _ in 0..16 {
        *rays += 1;
        let hit = accel.intersect_closest(cur_orig, dir, 1e-5, T_MAX_INF)?;
        let (tri, det_sign) = resolve_hit_triangle(scene, hit);
        let mat = &scene.materials[tri.material_id as usize];
        if hit_is_opaque(scene, &tri, mat, hit.u, hit.v, cone_radius, rng) {
            return Some(AccelHitResolved {
                t: accum_t + hit.t,
                u: hit.u,
                v: hit.v,
                tri,
                det_sign,
            });
        }
        let adv = hit.t + EPS_HIT;
        accum_t += adv;
        cur_orig = add3(cur_orig, mul3_s(dir, adv));
    }
    None
}

fn trace_shadow_transmittance(
    scene: &RtScene,
    accel: &dyn CpuRtAccel,
    TraceRay { orig, dir }: TraceRay,
    t_max: f32,
    has_transmissive_or_cutout: bool,
    rng: &mut u32,
    rays: &mut u64,
) -> [f32; 3] {
    if !has_transmissive_or_cutout {
        *rays += 1;
        if t_max <= EPS_HIT {
            return [1.0; 3];
        }
        return if accel.occluded(orig, dir, 1e-5, t_max) {
            [0.0; 3]
        } else {
            [1.0; 3]
        };
    }

    let mut cur_orig = orig;
    let mut rem_t = t_max;
    let mut tr = [1.0_f32; 3];
    let mut in_mat = INVALID_ID;
    let mut enter_t = 0.0_f32;
    let mut traveled = 0.0_f32;
    for _ in 0..16 {
        if rem_t <= EPS_HIT {
            return tr;
        }
        *rays += 1;
        let Some(hit) = accel.intersect_closest(cur_orig, dir, 1e-5, rem_t) else {
            return tr;
        };
        let (tri, det_sign) = resolve_hit_triangle(scene, hit);
        let mid = tri.material_id;
        let mat = &scene.materials[mid as usize];
        traveled += hit.t;
        if mat.material_type == MAT_DIELECTRIC {
            // Smooth solids bend the light path, already sampled by BSDF continuation.
            if mat.flags & MAT_FLAG_THIN_WALLED == 0
                && (mat.ior - 1.0).abs() > 1e-6
                && mat.roughness_tex == INVALID_ID
                && mat.roughness <= 0.025
            {
                return [0.0; 3];
            }
            let gn = normalize3(mul3_s(cross3(tri.e1, tri.e2), det_sign));
            let fs = eval_dielectric_fresnel(dot3(dir, gn).abs(), 1.0 / mat.ior.max(1.01));
            if (mat.flags & MAT_FLAG_THIN_WALLED) != 0 {
                tr = mul3_c(mul3_s(tr, 1.0 - fs), mat.base_color);
            } else if dot3(dir, gn) < 0.0 {
                tr = mul3_s(tr, 1.0 - fs);
                in_mat = mid;
                enter_t = traveled;
            } else {
                if in_mat == mid {
                    let seg_d = (traveled - enter_t).max(0.0);
                    let sig = dielectric_sigma_a(mat);
                    tr = mul3_c(
                        tr,
                        [
                            (-sig[0] * seg_d).exp(),
                            (-sig[1] * seg_d).exp(),
                            (-sig[2] * seg_d).exp(),
                        ],
                    );
                    in_mat = INVALID_ID;
                }
                tr = mul3_s(tr, 1.0 - fs);
            }
            if tr[0].max(tr[1]).max(tr[2]) < 1e-3 {
                return [0.0; 3];
            }
        } else if hit_is_opaque(scene, &tri, mat, hit.u, hit.v, 0.02, rng) {
            return [0.0; 3];
        }
        let adv = hit.t + EPS_HIT;
        cur_orig = add3(cur_orig, mul3_s(dir, adv));
        rem_t -= adv;
    }
    tr
}

struct SurfaceMat {
    base_color: [f32; 3],
    emission: [f32; 3],
    roughness: f32,
    metallic: f32,
    ior: f32,
    ao: f32,
    material_type: u32,
    subsurface_color: [f32; 3],
    subsurface_weight: f32,
    subsurface_radius: [f32; 3],
    anisotropy: f32,
    sheen_color: [f32; 3],
    sheen_roughness: f32,
    coat_weight: f32,
    coat_roughness: f32,
    specular_lobe_mix: f32,
    transmission: f32,
    hair_shift: f32,
    hair_azimuthal_roughness: f32,
    tangent: [f32; 3],
    bitangent: [f32; 3],
    is_iris: bool,
}

fn build_surface_mat(
    scene: &RtScene,
    tri: &GpuRtTriangle,
    mat: &GpuRtMaterial,
    u: f32,
    v: f32,
    cone_radius: f32,
    ray_dir: [f32; 3],
) -> (SurfaceMat, [f32; 3]) {
    let w = 1.0 - u - v;
    let interp_n = normalize3(add3(
        mul3_s(tri.n0, w),
        add3(mul3_s(tri.n1, u), mul3_s(tri.n2, v)),
    ));
    let n_base = if dot3(interp_n, ray_dir) < 0.0 {
        interp_n
    } else {
        mul3_s(interp_n, -1.0)
    };
    let interp_t = add3(mul3_s(tri.t0, w), add3(mul3_s(tri.t1, u), mul3_s(tri.t2, v)));
    let mut t = sub3(interp_t, mul3_s(n_base, dot3(n_base, interp_t)));
    if dot3(t, t) < 1e-8 {
        let up = if n_base[2].abs() < 0.999 {
            [0.0, 0.0, 1.0]
        } else {
            [1.0, 0.0, 0.0]
        };
        t = normalize3(cross3(up, n_base));
    } else {
        t = normalize3(t);
    }
    let b = mul3_s(normalize3(cross3(n_base, t)), tri.tangent_sign);
    let uv = [
        (tri.uv0[0] * w + tri.uv1[0] * u + tri.uv2[0] * v) * mat.uv_scale[0] + mat.uv_offset[0],
        (tri.uv0[1] * w + tri.uv1[1] * u + tri.uv2[1] * v) * mat.uv_scale[1] + mat.uv_offset[1],
    ];
    let n_dot_v = dot3(n_base, ray_dir).abs();
    let atlas = &scene.texture_atlas;

    let mut n = n_base;
    if mat.normal_tex != INVALID_ID {
        let lod = tex_lod(atlas, mat.normal_tex, cone_radius, n_dot_v);
        let nm = atlas.sample_rgba(mat.normal_tex, uv, lod);
        let ts = normalize3([
            (nm[0] * 2.0 - 1.0) * mat.normal_strength,
            (nm[1] * 2.0 - 1.0) * mat.normal_strength,
            (nm[2] * 2.0 - 1.0).max(0.02),
        ]);
        n = normalize3(add3(
            mul3_s(t, ts[0]),
            add3(mul3_s(b, ts[1]), mul3_s(n_base, ts[2])),
        ));
    }
    if mat.height_tex != INVALID_ID && mat.bump_scale.abs() > 1e-6 {
        let desc = atlas.desc(mat.height_tex).copied().unwrap_or_default();
        let hw = desc.width.max(1) as f32;
        let hh = desc.height.max(1) as f32;
        let lod = tex_lod(atlas, mat.height_tex, cone_radius, n_dot_v);
        let h0 = atlas.sample_rgba(mat.height_tex, uv, lod)[0];
        let hu = atlas.sample_rgba(mat.height_tex, [uv[0] + 1.0 / hw, uv[1]], lod)[0];
        let hv = atlas.sample_rgba(mat.height_tex, [uv[0], uv[1] + 1.0 / hh], lod)[0];
        let du = (hu - h0) * mat.bump_scale * 8.0;
        let dv = (hv - h0) * mat.bump_scale * 8.0;
        n = normalize3(sub3(sub3(n, mul3_s(t, du)), mul3_s(b, dv)));
    }

    let mut t_o = sub3(t, mul3_s(n, dot3(n, t)));
    if dot3(t_o, t_o) < 1e-8 {
        let up = if n[2].abs() < 0.999 {
            [0.0, 0.0, 1.0]
        } else {
            [1.0, 0.0, 0.0]
        };
        t_o = normalize3(cross3(up, n));
    } else {
        t_o = normalize3(t_o);
    }
    let b_o = mul3_s(normalize3(cross3(n, t_o)), tri.tangent_sign);

    let mut base_color = mat.base_color;
    let mut is_iris = false;
    if mat.material_type == MAT_EYE {
        let dx = uv[0] - 0.5;
        let dy = uv[1] - 0.5;
        let r_outer = (dx * dx + dy * dy).sqrt();
        if r_outer < mat.eye_iris_radius {
            is_iris = true;
            let eta = 1.0 / mat.ior.max(1.01);
            let refr = refract3(ray_dir, n, eta);
            let uv_s = [
                uv[0] + dot3(refr, t_o) * mat.transmission,
                uv[1] + dot3(refr, b_o) * mat.transmission,
            ];
            let r_in = ((uv_s[0] - 0.5).powi(2) + (uv_s[1] - 0.5).powi(2)).sqrt();
            if r_in < mat.eye_pupil_radius {
                base_color = [0.015, 0.015, 0.018];
            } else if mat.albedo_tex != INVALID_ID {
                let lod = tex_lod(atlas, mat.albedo_tex, cone_radius, n_dot_v);
                let s = atlas.sample_rgba(mat.albedo_tex, uv_s, lod);
                base_color = mul3_c(base_color, [s[0], s[1], s[2]]);
            }
            let edge0 = mat.eye_iris_radius * 0.85;
            let edge1 = mat.eye_iris_radius;
            let t_lim = ((r_outer - edge0) / (edge1 - edge0).max(1e-6)).clamp(0.0, 1.0);
            let smooth = t_lim * t_lim * (3.0 - 2.0 * t_lim);
            base_color = mul3_s(base_color, 1.0 - 0.55 * smooth);
        } else if mat.albedo_tex != INVALID_ID {
            let lod = tex_lod(atlas, mat.albedo_tex, cone_radius, n_dot_v);
            let s = atlas.sample_rgba(mat.albedo_tex, uv, lod);
            base_color = mul3_c(base_color, [s[0], s[1], s[2]]);
        }
    } else if mat.albedo_tex != INVALID_ID {
        let lod = tex_lod(atlas, mat.albedo_tex, cone_radius, n_dot_v);
        let s = atlas.sample_rgba(mat.albedo_tex, uv, lod);
        base_color = mul3_c(base_color, [s[0], s[1], s[2]]);
    }

    let mut rough = mat.roughness;
    if mat.roughness_tex != INVALID_ID {
        let lod = tex_lod(atlas, mat.roughness_tex, cone_radius, n_dot_v);
        let s = atlas.sample_rgba(mat.roughness_tex, uv, lod);
        rough *= if (mat.flags & MAT_FLAG_ORM_PACKED) != 0 {
            s[1]
        } else {
            s[0]
        };
    }
    let mut metallic = mat.metallic;
    if mat.metallic_tex != INVALID_ID {
        let lod = tex_lod(atlas, mat.metallic_tex, cone_radius, n_dot_v);
        let s = atlas.sample_rgba(mat.metallic_tex, uv, lod);
        metallic *= if (mat.flags & MAT_FLAG_ORM_PACKED) != 0 {
            s[2]
        } else {
            s[0]
        };
    }
    let mut ao = 1.0;
    if mat.ao_tex != INVALID_ID {
        let lod = tex_lod(atlas, mat.ao_tex, cone_radius, n_dot_v);
        let s = atlas.sample_rgba(mat.ao_tex, uv, lod)[0];
        ao = 1.0 + (s - 1.0) * mat.ao_strength.clamp(0.0, 1.0);
    }
    let mut emission = mat.emission;
    if mat.emissive_tex != INVALID_ID {
        let lod = tex_lod(atlas, mat.emissive_tex, cone_radius, n_dot_v);
        let s = atlas.sample_rgba(mat.emissive_tex, uv, lod);
        emission = mul3_c(emission, [s[0], s[1], s[2]]);
    }

    (
        SurfaceMat {
            base_color,
            emission,
            roughness: rough,
            metallic,
            ior: mat.ior,
            ao,
            material_type: mat.material_type,
            subsurface_color: mat.subsurface_color,
            subsurface_weight: mat.subsurface_weight,
            subsurface_radius: mat.subsurface_radius,
            anisotropy: mat.anisotropy,
            sheen_color: mat.sheen_color,
            sheen_roughness: mat.sheen_roughness,
            coat_weight: mat.coat_weight,
            coat_roughness: mat.coat_roughness,
            specular_lobe_mix: mat.specular_lobe_mix,
            transmission: mat.transmission,
            hair_shift: mat.hair_shift,
            hair_azimuthal_roughness: mat.hair_azimuthal_roughness,
            tangent: t_o,
            bitangent: b_o,
            is_iris,
        },
        n,
    )
}

fn eval_brdf_pdf(sm: &SurfaceMat, n: [f32; 3], wo: [f32; 3], wi: [f32; 3]) -> ([f32; 3], f32) {
    let n_dot_l = dot3(n, wi);
    let n_dot_v = dot3(n, wo);

    if sm.material_type == MAT_HAIR {
        let t_strand = sm.tangent;
        let sin_ti = dot3(wi, t_strand).clamp(-0.999, 0.999);
        let sin_to = dot3(wo, t_strand).clamp(-0.999, 0.999);
        let theta_i = sin_ti.asin();
        let theta_o = sin_to.asin();
        let theta_h = 0.5 * (theta_i + theta_o);
        let theta_d = 0.5 * (theta_o - theta_i);
        let cos_td = theta_d.cos().max(0.08);
        let wi_p = sub3(wi, mul3_s(t_strand, sin_ti));
        let wo_p = sub3(wo, mul3_s(t_strand, sin_to));
        let lwi = len3(wi_p);
        let lwo = len3(wo_p);
        let cos_phi = if lwi > 1e-5 && lwo > 1e-5 {
            dot3(mul3_s(wi_p, 1.0 / lwi), mul3_s(wo_p, 1.0 / lwo)).clamp(-1.0, 1.0)
        } else {
            0.0
        };
        let beta_r = sm.roughness.clamp(0.04, 0.65);
        let gauss = |x: f32, b: f32| {
            let bb = b.max(0.03);
            (-(x * x) / (2.0 * bb * bb)).exp() / ((2.0 * PI).sqrt() * bb)
        };
        let m_r = gauss(theta_h - sm.hair_shift, beta_r);
        let m_trt = gauss(theta_h + 1.5 * sm.hair_shift, beta_r * 2.0);
        let m_tt = gauss(theta_h + 0.5 * sm.hair_shift, beta_r * 0.55);
        let f_r = fresnel_schlick(cos_td, [0.046; 3])[0];
        let n_r = 0.25 * (0.5 + 0.5 * cos_phi).max(0.0).sqrt();
        let az_var = (2.0 * sm.hair_azimuthal_roughness * sm.hair_azimuthal_roughness).max(0.03);
        let n_trt = (-((cos_phi - 1.0).powi(2)) / az_var).exp() * 0.45 + 0.12;
        let n_tt = (-((cos_phi + 1.0).powi(2)) / az_var).exp() * 0.55;
        let r_lobe = [m_r * f_r * n_r; 3];
        let trt_lobe = mul3_s(mul3_c(sm.base_color, sm.base_color), m_trt * n_trt * (1.0 - f_r));
        let tt_lobe = mul3_s(sm.base_color, m_tt * n_tt * (1.0 - f_r));
        let multi = mul3_s(sm.base_color, 0.14 * INV_PI);
        let f_total = add3(
            mul3_s(
                add3(r_lobe, add3(trt_lobe, tt_lobe)),
                1.0 / (cos_td * cos_td).max(0.12),
            ),
            multi,
        );
        let pdf = n_dot_l.abs().max(0.15) * (0.5 * INV_PI);
        return (mul3_s(f_total, sm.ao), pdf);
    }

    if sm.material_type == MAT_DIELECTRIC {
        let rough = sm.roughness.clamp(0.04, 1.0);
        if rough <= 0.08 {
            return ([0.0; 3], 0.0);
        }
        let alpha = rough * rough;
        let ior = sm.ior.max(1.01);
        let eta_r = 1.0 / ior;
        if n_dot_l > 0.0 && n_dot_v > 0.0 {
            let h = normalize3(add3(wo, wi));
            let n_dot_h = dot3(n, h).max(0.0);
            let v_dot_h = dot3(wo, h).max(0.0);
            let f_term = eval_dielectric_fresnel(v_dot_h, eta_r);
            let d_term = ggx_d(n_dot_h, alpha);
            let g_term = ggx_g1(n_dot_v, alpha) * ggx_g1(n_dot_l, alpha);
            let spec = (f_term * d_term * g_term) / (4.0 * n_dot_v * n_dot_l).max(1e-6);
            let pdf_spec = (f_term * d_term * ggx_g1(n_dot_v, alpha)) / (4.0 * n_dot_v).max(1e-6);
            return ([spec; 3], pdf_spec);
        } else if n_dot_l < 0.0 && n_dot_v > 0.0 {
            let eta_t = ior;
            let h_raw = mul3_s(add3(wo, mul3_s(wi, eta_t)), -1.0);
            let h_len2 = dot3(h_raw, h_raw);
            if h_len2 <= 1e-10 {
                return ([0.0; 3], 0.0);
            }
            let mut h = mul3_s(h_raw, 1.0 / h_len2.sqrt());
            if dot3(n, h) < 0.0 {
                h = mul3_s(h, -1.0);
            }
            let wo_dot_h = dot3(wo, h);
            let wi_dot_h = dot3(wi, h);
            if wo_dot_h <= 0.0 || wi_dot_h >= 0.0 {
                return ([0.0; 3], 0.0);
            }
            let n_dot_h = dot3(n, h).max(0.0);
            let f_term = eval_dielectric_fresnel(wo_dot_h, eta_r);
            let d_term = ggx_d(n_dot_h, alpha);
            let g_term = ggx_g1(n_dot_v, alpha) * ggx_g1(-n_dot_l, alpha);
            let denom = wo_dot_h + eta_t * wi_dot_h;
            let denom2 = (denom * denom).max(1e-8);
            let jac = (eta_t * eta_t * wi_dot_h.abs()) / denom2;
            let btdf =
                ((1.0 - f_term) * d_term * g_term * wo_dot_h * jac) / (n_dot_v * (-n_dot_l)).max(1e-6);
            let pdf_t = ((1.0 - f_term) * d_term * ggx_g1(n_dot_v, alpha) * wo_dot_h * jac)
                / n_dot_v.max(1e-6);
            return ([btdf; 3], pdf_t);
        }
        return ([0.0; 3], 0.0);
    }

    if sm.material_type == MAT_CLOTH && n_dot_l < 0.0 && sm.transmission > 0.0 && n_dot_v > 0.0 {
        let back_cos = -n_dot_l;
        return (
            mul3_s(sm.base_color, sm.transmission * sm.ao * INV_PI),
            sm.transmission * back_cos * INV_PI,
        );
    }

    if n_dot_l <= 0.0 || n_dot_v <= 0.0 {
        return ([0.0; 3], 0.0);
    }
    if sm.material_type == MAT_DIFFUSE {
        return (mul3_s(sm.base_color, sm.ao * INV_PI), n_dot_l * INV_PI);
    }

    let h = normalize3(add3(wo, wi));
    let n_dot_h = dot3(n, h).max(0.0);
    let v_dot_h = dot3(wo, h).max(0.0);

    if sm.material_type == MAT_METALLIC_ROUGHNESS {
        let rough = sm.roughness.clamp(0.02, 1.0);
        let alpha = rough * rough;
        let metallic = sm.metallic.clamp(0.0, 1.0);
        let f0 = lerp3([0.04; 3], sm.base_color, metallic);
        let f_term = fresnel_schlick(v_dot_h, f0);
        let d_term = ggx_d(n_dot_h, alpha);
        let g_term = ggx_g1(n_dot_v, alpha) * ggx_g1(n_dot_l, alpha);
        let spec = mul3_s(f_term, d_term * g_term / (4.0 * n_dot_v * n_dot_l).max(1e-6));
        let kd = mul3_s(sub3([1.0; 3], f_term), 1.0 - metallic);
        let diff = mul3_s(mul3_c(kd, sm.base_color), sm.ao * INV_PI);
        let p_spec = (0.25 + 0.75 * metallic).clamp(0.25, 1.0);
        let pdf_spec = (d_term * n_dot_h) / (4.0 * v_dot_h).max(1e-6);
        let pdf_diff = n_dot_l * INV_PI;
        return (add3(diff, spec), p_spec * pdf_spec + (1.0 - p_spec) * pdf_diff);
    }

    if sm.material_type == MAT_SKIN {
        let a1 = sm.roughness.clamp(0.04, 1.0);
        let alpha1 = a1 * a1;
        let a2 = sm.coat_roughness.clamp(0.15, 0.95);
        let alpha2 = a2 * a2;
        let d1 = ggx_d(n_dot_h, alpha1);
        let g1 = ggx_g1(n_dot_v, alpha1) * ggx_g1(n_dot_l, alpha1);
        let d2 = ggx_d(n_dot_h, alpha2);
        let g2 = ggx_g1(n_dot_v, alpha2) * ggx_g1(n_dot_l, alpha2);
        let f_spec = fresnel_schlick(v_dot_h, [0.028; 3]);
        let dg_mix = d1 * g1 + (d2 * g2 - d1 * g1) * sm.specular_lobe_mix;
        let spec = mul3_s(
            f_spec,
            dg_mix * (0.65 + sm.coat_weight) / (4.0 * n_dot_v * n_dot_l).max(1e-6),
        );

        let wrap = ((n_dot_l + 0.35 * sm.subsurface_weight) / (1.0 + 0.35 * sm.subsurface_weight))
            .clamp(0.0, 1.0);
        let mut sss_col = [0.0_f32; 3];
        for c in 0..3 {
            let bd = sm.subsurface_radius[c].max(0.05);
            let prof = ((-3.0 * (1.0 - n_dot_l) / bd).exp() + (-(1.0 - n_dot_l) / bd).exp()) * 0.5;
            let blended =
                sm.base_color[c] * (0.5 + 0.5 * prof) + sm.subsurface_color[c] * (0.14 * wrap);
            sss_col[c] = sm.base_color[c] + (blended - sm.base_color[c]) * sm.subsurface_weight;
        }
        let diff = mul3_s(mul3_c(sub3([1.0; 3], f_spec), sss_col), sm.ao * INV_PI);
        let d_mix = d1 + (d2 - d1) * sm.specular_lobe_mix;
        let pdf_spec = (d_mix * n_dot_h) / (4.0 * v_dot_h).max(1e-6);
        let pdf_diff = n_dot_l * INV_PI;
        return (add3(diff, spec), 0.28 * pdf_spec + 0.72 * pdf_diff);
    }

    if sm.material_type == MAT_EYE {
        let eta = (sm.ior - 1.0) / (sm.ior + 1.0);
        let f_coat = mul3_s(fresnel_schlick(v_dot_h, [eta * eta; 3]), sm.coat_weight);
        let ac = sm.coat_roughness.clamp(0.01, 0.25);
        let alpha_c = ac * ac;
        let dc = ggx_d(n_dot_h, alpha_c);
        let gc = ggx_g1(n_dot_v, alpha_c) * ggx_g1(n_dot_l, alpha_c);
        let spec = mul3_s(f_coat, (dc * gc) / (4.0 * n_dot_v * n_dot_l).max(1e-6));
        let mut body = sm.base_color;
        if !sm.is_iris {
            let wrap = ((n_dot_l + 0.25 * sm.subsurface_weight) / (1.0 + 0.25 * sm.subsurface_weight))
                .clamp(0.0, 1.0);
            body = lerp3(
                body,
                add3(body, mul3_s(sm.subsurface_color, 0.08 * wrap)),
                sm.subsurface_weight,
            );
        }
        let diff = mul3_s(mul3_c(sub3([1.0; 3], f_coat), body), sm.ao * INV_PI);
        let pdf_spec = (dc * n_dot_h) / (4.0 * v_dot_h).max(1e-6);
        return (add3(diff, spec), 0.45 * pdf_spec + 0.55 * n_dot_l * INV_PI);
    }

    if sm.material_type == MAT_CLOTH {
        let rough = sm.roughness.clamp(0.04, 1.0);
        let alpha = rough * rough;
        let aniso = sm.anisotropy.clamp(-0.9, 0.9);
        let ax = (alpha * (1.0 + aniso)).max(0.01);
        let ay = (alpha * (1.0 - aniso)).max(0.01);
        let ht = dot3(h, sm.tangent) / ax;
        let hb = dot3(h, sm.bitangent) / ay;
        let da_denom = ht * ht + hb * hb + n_dot_h * n_dot_h;
        let d_aniso = 1.0 / (PI * ax * ay * da_denom * da_denom).max(1e-6);
        let g_aniso = ggx_g1(n_dot_v, alpha) * ggx_g1(n_dot_l, alpha);
        let f_spec = fresnel_schlick(v_dot_h, [0.04; 3]);
        let spec = mul3_s(
            f_spec,
            (d_aniso * g_aniso) / (4.0 * n_dot_v * n_dot_l).max(1e-6),
        );
        let inv_r = 1.0 / sm.sheen_roughness.clamp(0.05, 1.0);
        let sin_th = (1.0 - n_dot_h * n_dot_h).max(0.0).sqrt();
        let charlie_d = (2.0 + inv_r) * sin_th.max(1e-4).powf(inv_r) / (2.0 * PI);
        let charlie_v = 1.0 / (4.0 * (n_dot_l + n_dot_v - n_dot_l * n_dot_v)).max(1e-4);
        let sheen = mul3_s(sm.sheen_color, charlie_d * charlie_v);
        let diff = mul3_s(
            mul3_c(sub3([1.0; 3], f_spec), sm.base_color),
            (1.0 - sm.transmission.clamp(0.0, 0.95)) * sm.ao * INV_PI,
        );
        let pdf_spec = (ggx_d(n_dot_h, alpha) * n_dot_h) / (4.0 * v_dot_h).max(1e-6);
        let pdf_diff = (1.0 - sm.transmission) * n_dot_l * INV_PI;
        return (
            add3(add3(diff, spec), sheen),
            0.25 * pdf_spec + 0.75 * pdf_diff,
        );
    }

    ([0.0; 3], 0.0)
}

fn eval_hdri(hdri: &GpuHdriEnvMap, dir: [f32; 3], env: &RtEnvironment) -> [f32; 3] {
    let d = normalize3(dir);
    let theta = d[1].clamp(-1.0, 1.0).acos();
    let phi = d[2].atan2(d[0]) + env.hdri_rotation_rad;
    let u = (phi / (2.0 * PI)).rem_euclid(1.0);
    let v = (theta / PI).clamp(0.0, 1.0);
    let fx = u * (hdri.width as f32) - 0.5;
    let fy = v * (hdri.height as f32) - 0.5;
    let x0 = fx.floor() as i32;
    let y0 = fy.floor() as i32;
    let tx = fx - (x0 as f32);
    let ty = fy - (y0 as f32);
    let fetch = |x: i32, y: i32| -> [f32; 4] {
        let ix = x.rem_euclid(hdri.width as i32) as usize;
        let iy = y.clamp(0, hdri.height as i32 - 1) as usize;
        hdri.pixels[iy * (hdri.width as usize) + ix]
    };
    let c00 = fetch(x0, y0);
    let c10 = fetch(x0 + 1, y0);
    let c01 = fetch(x0, y0 + 1);
    let c11 = fetch(x0 + 1, y0 + 1);
    let mut rgb = [0.0_f32; 3];
    for ch in 0..3 {
        let a = c00[ch] + (c10[ch] - c00[ch]) * tx;
        let b = c01[ch] + (c11[ch] - c01[ch]) * tx;
        rgb[ch] = (a + (b - a) * ty) * env.hdri_intensity;
    }
    rgb
}

fn eval_env(
    env: &RtEnvironment,
    hdri: Option<&GpuHdriEnvMap>,
    dir: [f32; 3],
    include_sun: bool,
) -> [f32; 3] {
    let mut rad = if env.hdri_enabled && env.hdri_intensity > 0.0 {
        if let Some(h) = hdri {
            eval_hdri(h, dir, env)
        } else {
            [0.0; 3]
        }
    } else if env.enabled {
        if dir[1] >= 0.0 {
            lerp3(
                env.horizon,
                env.zenith,
                dir[1].clamp(0.0, 1.0).max(1e-6).powf(0.6),
            )
        } else {
            mul3_s(env.horizon, 0.25)
        }
    } else {
        [0.0; 3]
    };
    if include_sun && env.sun_enabled {
        let sun_cos = env.sun_half_angle_rad.clamp(1e-4, 0.5).cos();
        if dot3(dir, normalize3(env.sun_dir)) >= sun_cos {
            rad = add3(rad, env.sun_radiance);
        }
    }
    rad
}

#[allow(clippy::too_many_arguments)]
fn sample_direct(
    scene: &RtScene,
    accel: &dyn CpuRtAccel,
    env: &RtEnvironment,
    hdri: Option<&GpuHdriEnvMap>,
    hit_pos: [f32; 3],
    n: [f32; 3],
    wo: [f32; 3],
    sm: &SurfaceMat,
    has_transmissive_or_cutout: bool,
    rng: &mut u32,
    rays: &mut u64,
) -> [f32; 3] {
    let mut direct = [0.0_f32; 3];
    let allow_back = sm.material_type == MAT_HAIR
        || (sm.material_type == MAT_CLOTH && sm.transmission > 0.0)
        || (sm.material_type == MAT_DIELECTRIC && sm.roughness > 0.08);
    let num_lights = scene.lights.len();

    if num_lights > 0 {
        let pick = ((rand_f32(rng) * (num_lights as f32)) as usize).min(num_lights - 1);
        let light = &scene.lights[pick];
        let r1 = rand_f32(rng);
        let r2 = rand_f32(rng);
        let sr1 = r1.sqrt();
        let b1 = sr1 * (1.0 - r2);
        let b2 = sr1 * r2;
        let light_pt = add3(light.p0, add3(mul3_s(light.e1, b1), mul3_s(light.e2, b2)));
        let to_light = sub3(light_pt, hit_pos);
        let dist2 = dot3(to_light, to_light);
        let dist = dist2.max(1e-12).sqrt();
        let wi = mul3_s(to_light, 1.0 / dist);
        let cos_raw = dot3(n, wi);
        let cos_surf = if allow_back {
            cos_raw.abs().max(0.15)
        } else {
            cos_raw
        };
        if cos_surf > 0.0 && dist > 1e-4 {
            let light_n = normalize3(cross3(light.e1, light.e2));
            let cos_light = dot3(light_n, mul3_s(wi, -1.0)).abs();
            if cos_light > 1e-6 && light.area > 1e-8 {
                let pdf_light = dist2 / (cos_light * light.area * (num_lights as f32));
                let (brdf, pdf_bsdf) = eval_brdf_pdf(sm, n, wo, wi);
                if pdf_light > 1e-8 && pdf_bsdf > 1e-8 {
                    let s_sign = if cos_raw >= 0.0 { 1.0 } else { -1.0 };
                    let shadow_orig = add3(hit_pos, mul3_s(n, EPS_HIT * s_sign));
                    let shadow_tr = trace_shadow_transmittance(
                        scene,
                        accel,
                        TraceRay { orig: shadow_orig, dir: wi },
                        dist - 2.0 * EPS_HIT,
                        has_transmissive_or_cutout,
                        rng,
                        rays,
                    );
                    if shadow_tr[0].max(shadow_tr[1]).max(shadow_tr[2]) > 0.0 {
                        let w_mis = power_heuristic(pdf_light, pdf_bsdf);
                        let contrib = mul3_s(
                            mul3_c(mul3_c(brdf, shadow_tr), light.emission),
                            cos_surf * w_mis / pdf_light,
                        );
                        direct = add3(direct, contrib);
                    }
                }
            }
        }
    }

    if env.sun_enabled {
        let sun_dir = normalize3(env.sun_dir);
        let cos_max = env.sun_half_angle_rad.clamp(1e-4, 0.5).cos();
        let cos_t = cos_max + (1.0 - cos_max) * rand_f32(rng);
        let sin_t = (1.0 - cos_t * cos_t).max(0.0).sqrt();
        let phi = 2.0 * PI * rand_f32(rng);
        let wi = mul_onb(build_onb(sun_dir), [phi.cos() * sin_t, phi.sin() * sin_t, cos_t]);
        let cos_raw = dot3(n, wi);
        let cos_surf = if allow_back {
            cos_raw.abs().max(0.15)
        } else {
            cos_raw
        };
        if cos_surf > 0.0 {
            let omega = (2.0 * PI * (1.0 - cos_max)).max(1e-7);
            let pdf_sun = 1.0 / omega;
            let (brdf, pdf_bsdf) = eval_brdf_pdf(sm, n, wo, wi);
            if pdf_bsdf > 1e-8 {
                let s_sign = if cos_raw >= 0.0 { 1.0 } else { -1.0 };
                let shadow_orig = add3(hit_pos, mul3_s(n, EPS_HIT * s_sign));
                let shadow_tr = trace_shadow_transmittance(
                    scene,
                    accel,
                    TraceRay { orig: shadow_orig, dir: wi },
                    T_MAX_INF,
                    has_transmissive_or_cutout,
                    rng,
                    rays,
                );
                if shadow_tr[0].max(shadow_tr[1]).max(shadow_tr[2]) > 0.0 {
                    let w_mis = power_heuristic(pdf_sun, pdf_bsdf);
                    let contrib = mul3_s(
                        mul3_c(mul3_c(brdf, shadow_tr), env.sun_radiance),
                        cos_surf * w_mis / pdf_sun,
                    );
                    direct = add3(direct, contrib);
                }
            }
        }
    }

    if env.hdri_enabled && env.hdri_intensity > 0.0
        && let Some(h) = hdri {
            let (wi, pdf_env) = h.sample(rand_f32(rng), rand_f32(rng), env.hdri_rotation_rad);
            let cos_raw = dot3(n, wi);
            let cos_surf = if allow_back {
                cos_raw.abs().max(0.15)
            } else {
                cos_raw
            };
            if cos_surf > 0.0 && pdf_env > 1e-8 {
                let (brdf, pdf_bsdf) = eval_brdf_pdf(sm, n, wo, wi);
                if pdf_bsdf > 1e-8 {
                    let s_sign = if cos_raw >= 0.0 { 1.0 } else { -1.0 };
                    let shadow_orig = add3(hit_pos, mul3_s(n, EPS_HIT * s_sign));
                    let shadow_tr = trace_shadow_transmittance(
                        scene,
                        accel,
                        TraceRay { orig: shadow_orig, dir: wi },
                        T_MAX_INF,
                        has_transmissive_or_cutout,
                        rng,
                        rays,
                    );
                    if shadow_tr[0].max(shadow_tr[1]).max(shadow_tr[2]) > 0.0 {
                        let env_rad = eval_env(env, Some(h), wi, false);
                        let w_mis = power_heuristic(pdf_env, pdf_bsdf);
                        let contrib = mul3_s(
                            mul3_c(mul3_c(brdf, shadow_tr), env_rad),
                            cos_surf * w_mis / pdf_env,
                        );
                        direct = add3(direct, contrib);
                    }
                }
            }
        }

    direct
}

#[inline]
fn linear_to_srgb_ch(c: f32) -> f32 {
    let x = c.clamp(0.0, 1.0);
    if x <= 0.003_130_8 {
        x * 12.92
    } else {
        1.055 * x.max(1e-6).powf(1.0 / 2.4) - 0.055
    }
}

#[inline]
fn linear_to_srgb(rgb: [f32; 3]) -> [f32; 3] {
    [
        linear_to_srgb_ch(rgb[0]),
        linear_to_srgb_ch(rgb[1]),
        linear_to_srgb_ch(rgb[2]),
    ]
}

#[inline]
fn aces_filmic(rgb: [f32; 3]) -> [f32; 3] {
    let map = |x: f32| -> f32 {
        ((x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14)).clamp(0.0, 1.0)
    };
    [map(rgb[0]), map(rgb[1]), map(rgb[2])]
}

struct RowSlice<'a> {
    start_y: u32,
    rows: u32,
    hdr: &'a mut [[f32; 4]],
    alb: Option<&'a mut [[f32; 4]]>,
    norm: Option<&'a mut [[f32; 4]]>,
    depth: Option<&'a mut [f32]>,
    display: Option<&'a mut [u8]>,
}

/// About how many rays a picture takes. Most paths end after a few steps, each with a ray to a light.
#[must_use]
pub fn rays_expected(params: &gpu::compute_rt::RtRenderParams) -> u64 {
    let paths = u64::from(params.width) * u64::from(params.height) * u64::from(params.samples_per_dispatch);
    paths.saturating_mul(1 + 2 * u64::from(params.max_bounces.min(3)))
}

/// Multi-threaded CPU path tracer using any [`CpuRtAccel`] (Embree 4 or our own [`TreeAccel`](crate::tree_accel::TreeAccel)).
pub fn cpu_trace_with_accel(
    scene: &RtScene,
    accel: &dyn CpuRtAccel,
    cam: &RtCamera,
    env: &RtEnvironment,
    hdri: Option<&GpuHdriEnvMap>,
    lut: Option<&GpuLut3D>,
    options: &RtRenderOptions,
) -> Result<RtRenderOutput, String> {
    let params = &options.params;
    if params.width == 0
        || params.height == 0
        || params.samples_per_dispatch == 0
        || params.max_bounces == 0
    {
        return Err(
            "width, height, samples_per_dispatch, and max_bounces must be > 0".to_owned(),
        );
    }

    let t0 = Instant::now();
    let w = params.width;
    let h = params.height;
    let n_px = (w as usize) * (h as usize);
    let aspect = (w as f32) / (h as f32);
    let half_h = (cam.fov_y_rad * 0.5).tan();
    let half_w = half_h * aspect;
    let sun_dir_norm = normalize3(env.sun_dir);
    let sun_cos_max = env.sun_half_angle_rad.clamp(1e-4, 0.5).cos();
    let eff_exposure = params.exposure_scale * options.exposure_ev.exp2();
    let wb = white_balance_rgb(options.white_balance_temp_k, options.white_balance_tint);

    let has_cutout_mats = scene
        .materials
        .iter()
        .any(|m| m.opacity_tex != INVALID_ID || m.opacity < 0.999);
    let has_transmissive_or_cutout = has_cutout_mats
        || scene
            .materials
            .iter()
            .any(|m| m.material_type == MAT_DIELECTRIC);

    let mut hdr = vec![[0.0_f32; 4]; n_px];
    let mut alb_aov = if options.output_aovs {
        Some(vec![[0.0_f32; 4]; n_px])
    } else {
        None
    };
    let mut norm_aov = if options.output_aovs {
        Some(vec![[0.0_f32; 4]; n_px])
    } else {
        None
    };
    let mut depth_aov = if options.output_aovs {
        Some(vec![0.0_f32; n_px])
    } else {
        None
    };
    let mut display_rgba8 = if options.readback_display {
        Some(vec![0_u8; n_px * 4])
    } else {
        None
    };

    let row_stride = w as usize;
    let total_rays_count = {
        let chunk_px = CHUNK_ROWS * row_stride;
        let mut hdr_chunks: Vec<&mut [[f32; 4]]> = hdr.chunks_mut(chunk_px).collect();
        let mut alb_chunks: Option<Vec<&mut [[f32; 4]]>> = alb_aov
            .as_mut()
            .map(|v| v.chunks_mut(chunk_px).collect());
        let mut norm_chunks: Option<Vec<&mut [[f32; 4]]>> = norm_aov
            .as_mut()
            .map(|v| v.chunks_mut(chunk_px).collect());
        let mut depth_chunks: Option<Vec<&mut [f32]>> = depth_aov
            .as_mut()
            .map(|v| v.chunks_mut(chunk_px).collect());
        let mut disp_chunks: Option<Vec<&mut [u8]>> = display_rgba8
            .as_mut()
            .map(|v| v.chunks_mut(chunk_px * 4).collect());

        let num_chunks = hdr_chunks.len();
        struct SyncChunkSlot<'a>(UnsafeCell<Option<RowSlice<'a>>>);
        // SAFETY: `Pool::parallel_for` executes each `c_idx` in `0..num_chunks` at most once,
        // guaranteeing disjoint mutable access to `slots[c_idx]`.
        unsafe impl<'a> Sync for SyncChunkSlot<'a> {}

        let mut slots = Vec::with_capacity(num_chunks);
        let mut alb_iter = alb_chunks.as_mut().map(|v| v.drain(..));
        let mut norm_iter = norm_chunks.as_mut().map(|v| v.drain(..));
        let mut depth_iter = depth_chunks.as_mut().map(|v| v.drain(..));
        let mut disp_iter = disp_chunks.as_mut().map(|v| v.drain(..));

        for (c_idx, h_chunk) in hdr_chunks.drain(..).enumerate() {
            let start_y = (c_idx * CHUNK_ROWS) as u32;
            let rows = (h_chunk.len() / row_stride) as u32;
            slots.push(SyncChunkSlot(UnsafeCell::new(Some(RowSlice {
                start_y,
                rows,
                hdr: h_chunk,
                alb: alb_iter.as_mut().and_then(|it| it.next()),
                norm: norm_iter.as_mut().and_then(|it| it.next()),
                depth: depth_iter.as_mut().and_then(|it| it.next()),
                display: disp_iter.as_mut().and_then(|it| it.next()),
            }))));
        }

        let total_rays = AtomicU64::new(0);
        let pool = threads::Pool::shared();
        if let Err(panicked_chunk) = pool.parallel_for(num_chunks, |c_idx| {
            // SAFETY: `parallel_for` visits each `c_idx` in `0..num_chunks` once.
            let Some(mut slice) = (unsafe { &mut *slots[c_idx].0.get() }).take() else {
                return;
            };
            let mut local_rays = 0_u64;
            let mut med_stack: Vec<CpuMedEntry> = Vec::with_capacity(4);

                    for ly in 0..slice.rows {
                        let py = slice.start_y + ly;
                        let row_off = (ly as usize) * row_stride;
                        for px in 0..w {
                            let mut sum = [0.0_f32; 3];
                            let mut sum_alb = [0.0_f32; 3];
                            let mut sum_norm = [0.0_f32; 3];
                            let mut sum_depth = 0.0_f32;
                            let mut sum_hits = 0.0_f32;

                            for sample_i in 0..params.samples_per_dispatch {
                                let mut rng = init_rng(
                                    px,
                                    py,
                                    params.sample_offset + sample_i,
                                    params.base_seed,
                                );
                                let jx = rand_f32(&mut rng);
                                let jy = rand_f32(&mut rng);
                                let ndc_x = (((px as f32) + jx) / (w as f32)) * 2.0 - 1.0;
                                let ndc_y = 1.0 - (((py as f32) + jy) / (h as f32)) * 2.0;

                                let pinhole_dir = normalize3(add3(
                                    cam.forward,
                                    add3(
                                        mul3_s(cam.right, ndc_x * half_w),
                                        mul3_s(cam.up, ndc_y * half_h),
                                    ),
                                ));
                                let (mut ray_orig, mut ray_dir) = if cam.aperture_radius > 0.0 {
                                    let d = sample_concentric_disk(
                                        rand_f32(&mut rng),
                                        rand_f32(&mut rng),
                                    );
                                    let focus_pt =
                                        add3(cam.origin, mul3_s(pinhole_dir, cam.focus_distance));
                                    let ro = add3(
                                        cam.origin,
                                        add3(
                                            mul3_s(cam.right, d[0] * cam.aperture_radius),
                                            mul3_s(cam.up, d[1] * cam.aperture_radius),
                                        ),
                                    );
                                    (ro, normalize3(sub3(focus_pt, ro)))
                                } else {
                                    (cam.origin, pinhole_dir)
                                };

                                let mut rad = [0.0_f32; 3];
                                let mut throughput = [1.0_f32; 3];
                                let mut prev_was_delta = true;
                                let mut prev_bsdf_pdf = 1.0_f32;
                                let mut cone_angle = (2.0 * half_h) / (h as f32).max(1.0);
                                let mut cone_dist = 0.0_f32;

                                med_stack.clear();
                                let mut bounce = 0_u32;
                                let mut diel_bounces = 0_u32;
                                let max_diel_bounces = 12_u32;

                                for _path_step in 0..(params.max_bounces + max_diel_bounces) {
                                    if bounce >= params.max_bounces {
                                        break;
                                    }
                                    let est_r = ((cone_dist + 1.0) * cone_angle).max(1e-4);
                                    let Some(hit) = trace_closest(
                                        scene,
                                        accel,
                                        TraceRay { orig: ray_orig, dir: ray_dir },
                                        est_r,
                                        has_cutout_mats,
                                        &mut rng,
                                        &mut local_rays,
                                    ) else {
                                        let has_hdri = env.hdri_enabled
                                            && env.hdri_intensity > 0.0
                                            && hdri.is_some();
                                        if prev_was_delta || (!env.sun_enabled && !has_hdri) {
                                            rad = add3(
                                                rad,
                                                mul3_c(
                                                    throughput,
                                                    eval_env(env, hdri, ray_dir, true),
                                                ),
                                            );
                                        } else {
                                            let sky = if let (true, Some(hd)) = (has_hdri, hdri) {
                                                let p_h = hd.pdf(ray_dir, env.hdri_rotation_rad);
                                                mul3_s(
                                                    eval_env(env, Some(hd), ray_dir, false),
                                                    power_heuristic(prev_bsdf_pdf, p_h),
                                                )
                                            } else {
                                                eval_env(env, hdri, ray_dir, false)
                                            };
                                            let sun = if env.sun_enabled
                                                && dot3(ray_dir, sun_dir_norm) >= sun_cos_max
                                            {
                                                let omega =
                                                    (2.0 * PI * (1.0 - sun_cos_max)).max(1e-7);
                                                mul3_s(
                                                    env.sun_radiance,
                                                    power_heuristic(prev_bsdf_pdf, 1.0 / omega),
                                                )
                                            } else {
                                                [0.0; 3]
                                            };
                                            rad = add3(rad, mul3_c(throughput, add3(sky, sun)));
                                        }
                                        if bounce == 0 && diel_bounces == 0 && options.output_aovs {
                                            let env_c = eval_env(env, hdri, ray_dir, true);
                                            sum_alb = add3(
                                                sum_alb,
                                                [
                                                    env_c[0].clamp(0.0, 1.0),
                                                    env_c[1].clamp(0.0, 1.0),
                                                    env_c[2].clamp(0.0, 1.0),
                                                ],
                                            );
                                        }
                                        break;
                                    };

                                    if !med_stack.is_empty() {
                                        let (_, _, cur_sig) = med_active(&med_stack, None);
                                        let t_clamp = hit.t.min(1e4);
                                        throughput = mul3_c(
                                            throughput,
                                            [
                                                (-cur_sig[0] * t_clamp).exp(),
                                                (-cur_sig[1] * t_clamp).exp(),
                                                (-cur_sig[2] * t_clamp).exp(),
                                            ],
                                        );
                                    }

                                    cone_dist += hit.t;
                                    let tri = &hit.tri;
                                    let mat = &scene.materials[tri.material_id as usize];
                                    let hit_pos = add3(ray_orig, mul3_s(ray_dir, hit.t));
                                    let bw = 1.0 - hit.u - hit.v;
                                    let interp_n = normalize3(add3(
                                        mul3_s(tri.n0, bw),
                                        add3(mul3_s(tri.n1, hit.u), mul3_s(tri.n2, hit.v)),
                                    ));
                                    let geom_n =
                                        normalize3(mul3_s(cross3(tri.e1, tri.e2), hit.det_sign));
                                    let front_face = dot3(ray_dir, geom_n) < 0.0;

                                    let (sm, n) = build_surface_mat(
                                        scene,
                                        tri,
                                        mat,
                                        hit.u,
                                        hit.v,
                                        cone_dist * cone_angle,
                                        ray_dir,
                                    );
                                    cone_angle = cone_angle.max(sm.roughness * 0.25);

                                    if bounce == 0 && diel_bounces == 0 && options.output_aovs {
                                        let a = if mat.material_type == MAT_EMISSIVE {
                                            [
                                                sm.emission[0].clamp(0.0, 1.0),
                                                sm.emission[1].clamp(0.0, 1.0),
                                                sm.emission[2].clamp(0.0, 1.0),
                                            ]
                                        } else {
                                            sm.base_color
                                        };
                                        sum_alb = add3(sum_alb, a);
                                        sum_norm = add3(sum_norm, n);
                                        sum_depth += hit.t;
                                        sum_hits += 1.0;
                                    }

                                    if mat.material_type == MAT_EMISSIVE {
                                        if prev_was_delta
                                            || tri.light_id == INVALID_ID
                                            || scene.lights.is_empty()
                                        {
                                            rad = add3(rad, mul3_c(throughput, sm.emission));
                                        } else {
                                            let light = &scene.lights[tri.light_id as usize];
                                            let cos_light =
                                                dot3(geom_n, mul3_s(ray_dir, -1.0)).abs();
                                            if cos_light > 1e-6 && light.area > 1e-8 {
                                                let pdf_light = (hit.t * hit.t)
                                                    / (cos_light
                                                        * light.area
                                                        * (scene.lights.len() as f32));
                                                let w_bsdf =
                                                    power_heuristic(prev_bsdf_pdf, pdf_light);
                                                rad = add3(
                                                    rad,
                                                    mul3_s(mul3_c(throughput, sm.emission), w_bsdf),
                                                );
                                            }
                                        }
                                        break;
                                    }

                                    if mat.emissive_tex != INVALID_ID
                                        || dot3(sm.emission, sm.emission) > 1e-8
                                    {
                                        rad = add3(rad, mul3_c(throughput, sm.emission));
                                    }

                                    let wo = mul3_s(ray_dir, -1.0);
                                    if mat.material_type == MAT_DIFFUSE {
                                        let d = sample_direct(
                                            scene,
                                            accel,
                                            env,
                                            hdri,
                                            hit_pos,
                                            n,
                                            wo,
                                            &sm,
                                            has_transmissive_or_cutout,
                                            &mut rng,
                                            &mut local_rays,
                                        );
                                        rad = add3(rad, mul3_c(throughput, d));
                                        let wi = sample_cosine_hemisphere(
                                            n,
                                            rand_f32(&mut rng),
                                            rand_f32(&mut rng),
                                        );
                                        let pdf = dot3(n, wi).max(0.0) * INV_PI;
                                        if pdf <= 1e-7 {
                                            break;
                                        }
                                        throughput =
                                            mul3_c(throughput, mul3_s(sm.base_color, sm.ao));
                                        ray_orig = add3(hit_pos, mul3_s(n, EPS_HIT));
                                        ray_dir = wi;
                                        prev_was_delta = false;
                                        prev_bsdf_pdf = pdf;
                                        bounce += 1;
                                    } else if mat.material_type == MAT_METALLIC_ROUGHNESS {
                                        let d = sample_direct(
                                            scene,
                                            accel,
                                            env,
                                            hdri,
                                            hit_pos,
                                            n,
                                            wo,
                                            &sm,
                                            has_transmissive_or_cutout,
                                            &mut rng,
                                            &mut local_rays,
                                        );
                                        rad = add3(rad, mul3_c(throughput, d));
                                        let rough = sm.roughness.clamp(0.02, 1.0);
                                        let alpha = rough * rough;
                                        let metallic = sm.metallic.clamp(0.0, 1.0);
                                        let p_spec = (0.25 + 0.75 * metallic).clamp(0.25, 1.0);
                                        let wi = if rand_f32(&mut rng) < p_spec {
                                            let hv = sample_ggx_half(
                                                n,
                                                alpha,
                                                rand_f32(&mut rng),
                                                rand_f32(&mut rng),
                                            );
                                            reflect3(mul3_s(wo, -1.0), hv)
                                        } else {
                                            sample_cosine_hemisphere(
                                                n,
                                                rand_f32(&mut rng),
                                                rand_f32(&mut rng),
                                            )
                                        };
                                        let n_dot_l = dot3(n, wi);
                                        if n_dot_l <= 0.0 {
                                            break;
                                        }
                                        let (brdf, pdf) = eval_brdf_pdf(&sm, n, wo, wi);
                                        if pdf <= 1e-7 {
                                            break;
                                        }
                                        throughput =
                                            mul3_c(throughput, mul3_s(brdf, n_dot_l / pdf));
                                        ray_orig = add3(hit_pos, mul3_s(n, EPS_HIT));
                                        ray_dir = wi;
                                        prev_was_delta = false;
                                        prev_bsdf_pdf = pdf;
                                        bounce += 1;
                                    } else if mat.material_type == MAT_DIELECTRIC {
                                        let mut n_eff = if front_face {
                                            interp_n
                                        } else {
                                            mul3_s(interp_n, -1.0)
                                        };
                                        if dot3(wo, n_eff) <= 1e-4 {
                                            n_eff = if front_face {
                                                geom_n
                                            } else {
                                                mul3_s(geom_n, -1.0)
                                            };
                                        }
                                        if dot3(wo, n_eff) <= 1e-4 {
                                            n_eff = normalize3(add3(
                                                n_eff,
                                                mul3_s(wo, 1e-3 - dot3(wo, n_eff)),
                                            ));
                                        }
                                        let mat_ior = sm.ior.max(1.01);
                                        let is_thin = (mat.flags & MAT_FLAG_THIN_WALLED) != 0;
                                        let mat_prio = (mat.flags & MAT_FLAG_DIELECTRIC_PRIO_MASK)
                                            >> MAT_FLAG_DIELECTRIC_PRIO_SHIFT;
                                        let mat_sigma = dielectric_sigma_a(mat);

                                        let mut skip_interface = false;
                                        let mut eta = 1.0_f32;
                                        if is_thin {
                                            eta = 1.0 / mat_ior;
                                        } else if front_face {
                                            let (cur_ior, cur_prio, _) =
                                                med_active(&med_stack, None);
                                            if !med_stack.is_empty() && mat_prio < cur_prio {
                                                med_push(
                                                    &mut med_stack,
                                                    CpuMedEntry {
                                                        mat_id: tri.material_id,
                                                        ior: mat_ior,
                                                        prio: mat_prio,
                                                        sigma: mat_sigma,
                                                    },
                                                );
                                                skip_interface = true;
                                            } else {
                                                eta = cur_ior / mat_ior;
                                            }
                                        } else if let Some(slot) = med_stack
                                            .iter()
                                            .find(|e| e.mat_id == tri.material_id)
                                            .copied()
                                        {
                                            let (cur_ior, cur_prio, _) =
                                                med_active(&med_stack, None);
                                            if slot.prio < cur_prio {
                                                med_remove(&mut med_stack, tri.material_id);
                                                skip_interface = true;
                                            } else {
                                                let (next_ior, _, _) =
                                                    med_active(&med_stack, Some(tri.material_id));
                                                eta = cur_ior / next_ior;
                                            }
                                        } else if med_stack.is_empty() {
                                            eta = mat_ior;
                                        } else {
                                            skip_interface = true;
                                        }

                                        if skip_interface {
                                            ray_orig = add3(hit_pos, mul3_s(ray_dir, EPS_HIT));
                                        } else if is_thin {
                                            let cos_i = dot3(wo, n_eff).clamp(0.0, 1.0);
                                            let f_val = eval_dielectric_fresnel(cos_i, eta);
                                            if rand_f32(&mut rng) < f_val {
                                                ray_dir = normalize3(reflect3(
                                                    mul3_s(wo, -1.0),
                                                    n_eff,
                                                ));
                                                ray_orig = add3(hit_pos, mul3_s(n_eff, EPS_HIT));
                                            } else {
                                                ray_orig = add3(hit_pos, mul3_s(n_eff, -EPS_HIT));
                                                throughput = mul3_c(throughput, sm.base_color);
                                            }
                                            prev_was_delta = true;
                                            prev_bsdf_pdf = 1.0;
                                        } else if sm.roughness <= 0.025 {
                                            let cos_i = dot3(wo, n_eff).clamp(0.0, 1.0);
                                            let sin2_t = eta * eta * (1.0 - cos_i * cos_i).max(0.0);
                                            let f_val = eval_dielectric_fresnel(cos_i, eta);
                                            let r_f = rand_f32(&mut rng);
                                            if sin2_t >= 1.0 || r_f < f_val {
                                                ray_dir = normalize3(reflect3(
                                                    mul3_s(wo, -1.0),
                                                    n_eff,
                                                ));
                                                ray_orig = add3(hit_pos, mul3_s(n_eff, EPS_HIT));
                                            } else {
                                                let cos_t = (1.0 - sin2_t).max(0.0).sqrt();
                                                ray_dir = normalize3(add3(
                                                    mul3_s(wo, -eta),
                                                    mul3_s(n_eff, eta * cos_i - cos_t),
                                                ));
                                                ray_orig = add3(hit_pos, mul3_s(n_eff, -EPS_HIT));
                                                if front_face {
                                                    med_push(
                                                        &mut med_stack,
                                                        CpuMedEntry {
                                                            mat_id: tri.material_id,
                                                            ior: mat_ior,
                                                            prio: mat_prio,
                                                            sigma: mat_sigma,
                                                        },
                                                    );
                                                } else {
                                                    med_remove(&mut med_stack, tri.material_id);
                                                }
                                            }
                                            prev_was_delta = true;
                                            prev_bsdf_pdf = 1.0;
                                        } else {
                                            if sm.roughness > 0.08 {
                                                let d = sample_direct(
                                                    scene,
                                                    accel,
                                                    env,
                                                    hdri,
                                                    hit_pos,
                                                    n_eff,
                                                    wo,
                                                    &sm,
                                                    has_transmissive_or_cutout,
                                                    &mut rng,
                                                    &mut local_rays,
                                                );
                                                rad = add3(rad, mul3_c(throughput, d));
                                            }
                                            let rough = sm.roughness.clamp(0.025, 1.0);
                                            let alpha = rough * rough;
                                            let m = sample_ggx_vndf(
                                                n_eff,
                                                wo,
                                                alpha,
                                                rand_f32(&mut rng),
                                                rand_f32(&mut rng),
                                            );
                                            let wo_dot_m = dot3(wo, m).clamp(0.0, 1.0);
                                            let sin2_t =
                                                eta * eta * (1.0 - wo_dot_m * wo_dot_m).max(0.0);
                                            let f_val = eval_dielectric_fresnel(wo_dot_m, eta);
                                            let r_f = rand_f32(&mut rng);
                                            if sin2_t >= 1.0 || r_f < f_val {
                                                let wi = normalize3(reflect3(mul3_s(wo, -1.0), m));
                                                let n_dot_l = dot3(n_eff, wi);
                                                if n_dot_l <= 0.0 {
                                                    break;
                                                }
                                                throughput =
                                                    mul3_s(throughput, ggx_g1(n_dot_l, alpha).min(1.0));
                                                ray_dir = wi;
                                                ray_orig = add3(hit_pos, mul3_s(n_eff, EPS_HIT));
                                            } else {
                                                let cos_t = (1.0 - sin2_t).max(0.0).sqrt();
                                                let wi = normalize3(add3(
                                                    mul3_s(wo, -eta),
                                                    mul3_s(m, eta * wo_dot_m - cos_t),
                                                ));
                                                let n_dot_l = -dot3(n_eff, wi);
                                                if n_dot_l <= 0.0 {
                                                    break;
                                                }
                                                throughput =
                                                    mul3_s(throughput, ggx_g1(n_dot_l, alpha).min(1.0));
                                                ray_dir = wi;
                                                ray_orig = add3(hit_pos, mul3_s(n_eff, -EPS_HIT));
                                                if front_face {
                                                    med_push(
                                                        &mut med_stack,
                                                        CpuMedEntry {
                                                            mat_id: tri.material_id,
                                                            ior: mat_ior,
                                                            prio: mat_prio,
                                                            sigma: mat_sigma,
                                                        },
                                                    );
                                                } else {
                                                    med_remove(&mut med_stack, tri.material_id);
                                                }
                                            }
                                            prev_was_delta = sm.roughness <= 0.08;
                                            prev_bsdf_pdf = 1.0;
                                        }
                                        if diel_bounces < max_diel_bounces {
                                            diel_bounces += 1;
                                        } else {
                                            bounce += 1;
                                        }
                                    } else if mat.material_type == MAT_SKIN {
                                        let d = sample_direct(
                                            scene,
                                            accel,
                                            env,
                                            hdri,
                                            hit_pos,
                                            n,
                                            wo,
                                            &sm,
                                            has_transmissive_or_cutout,
                                            &mut rng,
                                            &mut local_rays,
                                        );
                                        rad = add3(rad, mul3_c(throughput, d));
                                        let a1 = sm.roughness.clamp(0.04, 1.0);
                                        let a2 = sm.coat_roughness.clamp(0.15, 0.95);
                                        let wi = if rand_f32(&mut rng) < 0.28 {
                                            let alpha = if rand_f32(&mut rng) < sm.specular_lobe_mix
                                            {
                                                a2 * a2
                                            } else {
                                                a1 * a1
                                            };
                                            let hv = sample_ggx_half(
                                                n,
                                                alpha,
                                                rand_f32(&mut rng),
                                                rand_f32(&mut rng),
                                            );
                                            reflect3(mul3_s(wo, -1.0), hv)
                                        } else {
                                            sample_cosine_hemisphere(
                                                n,
                                                rand_f32(&mut rng),
                                                rand_f32(&mut rng),
                                            )
                                        };
                                        let n_dot_l = dot3(n, wi);
                                        if n_dot_l <= 0.0 {
                                            break;
                                        }
                                        let (brdf, pdf) = eval_brdf_pdf(&sm, n, wo, wi);
                                        if pdf <= 1e-7 {
                                            break;
                                        }
                                        throughput =
                                            mul3_c(throughput, mul3_s(brdf, n_dot_l / pdf));
                                        ray_orig = add3(hit_pos, mul3_s(n, EPS_HIT));
                                        ray_dir = wi;
                                        prev_was_delta = false;
                                        prev_bsdf_pdf = pdf;
                                        bounce += 1;
                                    } else if mat.material_type == MAT_EYE {
                                        let d = sample_direct(
                                            scene,
                                            accel,
                                            env,
                                            hdri,
                                            hit_pos,
                                            n,
                                            wo,
                                            &sm,
                                            has_transmissive_or_cutout,
                                            &mut rng,
                                            &mut local_rays,
                                        );
                                        rad = add3(rad, mul3_c(throughput, d));
                                        let ac = sm.coat_roughness.clamp(0.01, 0.25);
                                        let wi = if rand_f32(&mut rng) < 0.45 {
                                            let hv = sample_ggx_half(
                                                n,
                                                ac * ac,
                                                rand_f32(&mut rng),
                                                rand_f32(&mut rng),
                                            );
                                            reflect3(mul3_s(wo, -1.0), hv)
                                        } else {
                                            sample_cosine_hemisphere(
                                                n,
                                                rand_f32(&mut rng),
                                                rand_f32(&mut rng),
                                            )
                                        };
                                        let n_dot_l = dot3(n, wi);
                                        if n_dot_l <= 0.0 {
                                            break;
                                        }
                                        let (brdf, pdf) = eval_brdf_pdf(&sm, n, wo, wi);
                                        if pdf <= 1e-7 {
                                            break;
                                        }
                                        throughput =
                                            mul3_c(throughput, mul3_s(brdf, n_dot_l / pdf));
                                        ray_orig = add3(hit_pos, mul3_s(n, EPS_HIT));
                                        ray_dir = wi;
                                        prev_was_delta = false;
                                        prev_bsdf_pdf = pdf;
                                        bounce += 1;
                                    } else if mat.material_type == MAT_HAIR {
                                        let d = sample_direct(
                                            scene,
                                            accel,
                                            env,
                                            hdri,
                                            hit_pos,
                                            n,
                                            wo,
                                            &sm,
                                            has_transmissive_or_cutout,
                                            &mut rng,
                                            &mut local_rays,
                                        );
                                        rad = add3(rad, mul3_c(throughput, d));
                                        let hemi_n = if rand_f32(&mut rng) < 0.65 {
                                            n
                                        } else {
                                            mul3_s(n, -1.0)
                                        };
                                        let wi = sample_cosine_hemisphere(
                                            hemi_n,
                                            rand_f32(&mut rng),
                                            rand_f32(&mut rng),
                                        );
                                        let (brdf, pdf) = eval_brdf_pdf(&sm, n, wo, wi);
                                        let cos_w = dot3(n, wi).abs().max(0.15);
                                        if pdf <= 1e-7 {
                                            break;
                                        }
                                        throughput =
                                            mul3_c(throughput, mul3_s(brdf, cos_w / pdf));
                                        let sgn = if dot3(n, wi) >= 0.0 { 1.0 } else { -1.0 };
                                        ray_orig = add3(hit_pos, mul3_s(n, EPS_HIT * sgn));
                                        ray_dir = wi;
                                        prev_was_delta = false;
                                        prev_bsdf_pdf = pdf;
                                        bounce += 1;
                                    } else if mat.material_type == MAT_CLOTH {
                                        let d = sample_direct(
                                            scene,
                                            accel,
                                            env,
                                            hdri,
                                            hit_pos,
                                            n,
                                            wo,
                                            &sm,
                                            has_transmissive_or_cutout,
                                            &mut rng,
                                            &mut local_rays,
                                        );
                                        rad = add3(rad, mul3_c(throughput, d));
                                        let rough = sm.roughness.clamp(0.04, 1.0);
                                        let alpha = rough * rough;
                                        let r_pick = rand_f32(&mut rng);
                                        if sm.transmission > 0.0 && r_pick < sm.transmission {
                                            let wi = sample_cosine_hemisphere(
                                                mul3_s(n, -1.0),
                                                rand_f32(&mut rng),
                                                rand_f32(&mut rng),
                                            );
                                            let (brdf, pdf) = eval_brdf_pdf(&sm, n, wo, wi);
                                            let back_cos = (-dot3(n, wi)).max(0.0);
                                            if pdf <= 1e-7 || back_cos <= 0.0 {
                                                break;
                                            }
                                            throughput = mul3_c(
                                                throughput,
                                                mul3_s(brdf, back_cos / pdf),
                                            );
                                            ray_orig = add3(hit_pos, mul3_s(n, -EPS_HIT));
                                            ray_dir = wi;
                                            prev_was_delta = false;
                                            prev_bsdf_pdf = pdf;
                                        } else {
                                            let wi = if rand_f32(&mut rng) < 0.25 {
                                                let hv = sample_ggx_half(
                                                    n,
                                                    alpha,
                                                    rand_f32(&mut rng),
                                                    rand_f32(&mut rng),
                                                );
                                                reflect3(mul3_s(wo, -1.0), hv)
                                            } else {
                                                sample_cosine_hemisphere(
                                                    n,
                                                    rand_f32(&mut rng),
                                                    rand_f32(&mut rng),
                                                )
                                            };
                                            let n_dot_l = dot3(n, wi);
                                            if n_dot_l <= 0.0 {
                                                break;
                                            }
                                            let (brdf, pdf) = eval_brdf_pdf(&sm, n, wo, wi);
                                            if pdf <= 1e-7 {
                                                break;
                                            }
                                            throughput =
                                                mul3_c(throughput, mul3_s(brdf, n_dot_l / pdf));
                                            ray_orig = add3(hit_pos, mul3_s(n, EPS_HIT));
                                            ray_dir = wi;
                                            prev_was_delta = false;
                                            prev_bsdf_pdf = pdf;
                                        }
                                        bounce += 1;
                                    }

                                    if bounce >= 2 && mat.material_type != MAT_DIELECTRIC {
                                        let p_survive = throughput[0]
                                            .max(throughput[1])
                                            .max(throughput[2])
                                            .clamp(0.05, 0.95);
                                        if rand_f32(&mut rng) > p_survive {
                                            break;
                                        }
                                        throughput = mul3_s(throughput, 1.0 / p_survive);
                                    }
                                }
                                sum = add3(
                                    sum,
                                    [rad[0].max(0.0), rad[1].max(0.0), rad[2].max(0.0)],
                                );
                            }

                            let inv_s = 1.0 / (params.samples_per_dispatch as f32);
                            let mean = mul3_c(mul3_s(sum, eff_exposure * inv_s), wb);
                            let px_off = row_off + (px as usize);
                            slice.hdr[px_off] = [mean[0], mean[1], mean[2], 1.0];

                            if let (Some(a_v), Some(n_v), Some(d_v)) =
                                (slice.alb.as_deref_mut(), slice.norm.as_deref_mut(), slice.depth.as_deref_mut())
                            {
                                a_v[px_off] = [
                                    sum_alb[0] * inv_s,
                                    sum_alb[1] * inv_s,
                                    sum_alb[2] * inv_s,
                                    1.0,
                                ];
                                if sum_hits > 0.5 {
                                    let nn = normalize3(sum_norm);
                                    n_v[px_off] = [
                                        nn[0],
                                        nn[1],
                                        nn[2],
                                        (sum_hits * inv_s).clamp(0.0, 1.0),
                                    ];
                                    d_v[px_off] = sum_depth / sum_hits;
                                }
                            }

                            if let Some(disp_buf) = slice.display.as_deref_mut() {
                                let disp = match (params.tone_map, lut) {
                                    (RtToneMapMode::Lut3D, Some(l)) => {
                                        let c = l.sample_trilinear(mean);
                                        if l.is_display_srgb {
                                            c
                                        } else {
                                            linear_to_srgb(c)
                                        }
                                    }
                                    (RtToneMapMode::AcesFilmic, _) => {
                                        linear_to_srgb(aces_filmic(mean))
                                    }
                                    _ => linear_to_srgb(mean),
                                };
                                let d4 = px_off * 4;
                                disp_buf[d4] = (disp[0].clamp(0.0, 1.0) * 255.0).round() as u8;
                                disp_buf[d4 + 1] = (disp[1].clamp(0.0, 1.0) * 255.0).round() as u8;
                                disp_buf[d4 + 2] = (disp[2].clamp(0.0, 1.0) * 255.0).round() as u8;
                                disp_buf[d4 + 3] = 255;
                            }
                        }
                    }
            total_rays.fetch_add(local_rays, Ordering::Relaxed);
        }) {
            return Err(format!("cpu_trace_with_accel chunk {panicked_chunk} panicked"));
        }

        total_rays.load(Ordering::Relaxed)
    };
    let elapsed_s = t0.elapsed().as_secs_f64();
    let wall_ms = elapsed_s * 1e3;
    let mrays_per_sec = (total_rays_count as f64 / 1e6) / elapsed_s.max(1e-9);

    Ok(RtRenderOutput {
        width: w,
        height: h,
        total_samples: params.samples_per_dispatch,
        total_rays: total_rays_count,
        wall_ms,
        mrays_per_sec,
        display_rgba8: display_rgba8.unwrap_or_default(),
        hdr_rgba32f: if params.readback_hdr { Some(hdr) } else { None },
        albedo_aov: alb_aov,
        normal_aov: norm_aov,
        depth_aov,
        active_backend: RayTracingBackend::ComputeBvh,
    })
}
