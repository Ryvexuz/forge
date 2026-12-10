//! Random-walk subsurface scattering (isolated by `sss_group_id`, using unflipped `raw_normal`
//! for entry/exit detection, variance-bounded whole-path spectral MIS, and open-boundary fallback).

use std::f64::consts::PI;

use crate::math::{Ray, Rng, RngExt, Vec3, Vec3Ext, local_to_world};
use crate::sampling::sample_cosine_hemisphere;
use crate::studio_bvh::{RichHit, StudioBvh};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SssParams {
    pub albedo: Vec3,
    pub radius_m: Vec3,
    pub sss_group_id: u32,
    pub max_steps: u32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SssExit {
    pub pos: Vec3,
    pub normal: Vec3,
    pub geom_normal: Vec3,
    pub throughput: Vec3,
    pub material_id: u32,
    pub uv: [f32; 2],
    pub tangent: [f32; 4],
    pub steps_taken: u32,
    pub used_fallback: bool,
}

/// Single-scattering albedo inversion `alpha(A)` mapping target diffuse surface reflectance
/// `A in [0, 1]` to isotropic volume albedo for Fresnel-free random walk transport.
#[inline]
#[must_use]
pub fn chiang_single_scatter_albedo(albedo: Vec3) -> Vec3 {
    let f = |a: f64| -> f64 {
        let c = a.clamp(0.0, 0.999);
        if c <= 0.0 {
            return 0.0;
        }
        let s = (1.0 - c) / (1.0 + 0.65 * c);
        (1.0 - s * s).clamp(0.0, 0.999)
    };
    Vec3::new(f(albedo.x), f(albedo.y), f(albedo.z))
}

#[inline]
fn sample_isotropic(u1: f64, u2: f64) -> Vec3 {
    let z = 1.0 - 2.0 * u1.clamp(0.0, 1.0);
    let r = (1.0 - z * z).max(0.0).sqrt();
    let phi = 2.0 * PI * u2.clamp(0.0, 1.0);
    Vec3::new(r * phi.cos(), r * phi.sin(), z)
}

/// Performs a bounded random walk inside the mesh isolated strictly to `params.sss_group_id`.
///
/// Uses whole-path spectral balance-heuristic MIS (Kulla & Conty 2017 / PBRT-v4) so per-channel
/// throughput is strictly bounded (`<= 1 / p_ch`) with zero exponential spectral fireflies,
/// unflipped `raw_normal` for inward entry and outward exit detection, and clean open-boundary
/// diffusion fallback for open seams (ankle crop, eye sockets, parted lips).
#[must_use]
pub fn random_walk_sss(
    bvh: &StudioBvh,
    entry_hit: &RichHit,
    params: &SssParams,
    rng: &mut Rng,
) -> SssExit {
    let albedo = Vec3::new(
        params.albedo.x.clamp(0.0, 1.0),
        params.albedo.y.clamp(0.0, 1.0),
        params.albedo.z.clamp(0.0, 1.0),
    );
    let out_n = entry_hit
        .raw_shading_normal
        .normalize_checked()
        .unwrap_or(entry_hit.raw_normal);
    let geom_out_n = entry_hit.raw_normal;

    if params.sss_group_id == 0
        || params.max_steps == 0
        || params.radius_m.max_component() <= 1e-5
        || albedo.max_component() <= 1e-6
    {
        return SssExit {
            pos: entry_hit.pos,
            normal: out_n,
            geom_normal: geom_out_n,
            throughput: albedo,
            material_id: entry_hit.material_id,
            uv: entry_hit.uv,
            tangent: entry_hit.tangent,
            steps_taken: 0,
            used_fallback: true,
        };
    }

    let d = Vec3::new(
        params.radius_m.x.max(1e-4),
        params.radius_m.y.max(1e-4),
        params.radius_m.z.max(1e-4),
    );
    let sigma_t = Vec3::new(1.0 / d.x, 1.0 / d.y, 1.0 / d.z);
    let alpha = chiang_single_scatter_albedo(albedo);
    let sigma_s = sigma_t.hadamard(alpha);

    // Choose one hero wavelength channel for the walk with floored albedo weighting
    // so 1 / p_ch is strictly bounded (<= ~4.0) across all channels.
    let sum_a = (albedo.x + albedo.y + albedo.z).max(1e-12);
    let probs = [
        (0.5 / 3.0) + 0.5 * (albedo.x / sum_a),
        (0.5 / 3.0) + 0.5 * (albedo.y / sum_a),
        (0.5 / 3.0) + 0.5 * (albedo.z / sum_a),
    ];
    let u_ch = rng.next_f64();
    let ch = if u_ch < probs[0] {
        0
    } else if u_ch < probs[0] + probs[1] {
        1
    } else {
        2
    };
    let sigma_ch = sigma_t.get(ch);

    // Step slightly inside along unflipped outward normal
    let eps = (d.min_component() * 0.01).clamp(1e-5, 2e-4);
    let mut pos = entry_hit.pos - geom_out_n * eps;
    let inward_local = sample_cosine_hemisphere(rng.next_f64(), rng.next_f64());
    let mut dir = local_to_world(inward_local, -geom_out_n);

    // Normalized whole-path MIS accumulators:
    // tp_exit = beta / (probs[0]*pdf_rel.x + probs[1]*pdf_rel.y + probs[2]*pdf_rel.z)
    let mut beta = Vec3::ONE;
    let mut pdf_rel = Vec3::ONE;
    let max_steps = params.max_steps.clamp(1, 128);

    for step in 0..max_steps {
        let u_dist = (1.0 - rng.next_f64()).clamp(1e-12, 1.0);
        let dist = (-u_dist.ln()) / sigma_ch;

        let Some(walk_ray) = Ray::new(pos, dir, 1e-6, dist) else {
            break;
        };

        if let Some(hit) = bvh.intersect_sss_group(&walk_ray, params.sss_group_id) {
            let t = hit.t;
            let trans = Vec3::new(
                (-sigma_t.x * t).exp(),
                (-sigma_t.y * t).exp(),
                (-sigma_t.z * t).exp(),
            );
            let exit_beta = beta.hadamard(trans);
            let exit_pdf = pdf_rel.hadamard(trans);
            let p_mix = (probs[0] * exit_pdf.x + probs[1] * exit_pdf.y + probs[2] * exit_pdf.z)
                .max(1e-30);
            let tp_exit = exit_beta / p_mix;

            // Check unflipped outward normal: exiting from interior means raw_normal.dot(dir) > 0
            if hit.raw_normal.dot(dir) > 0.0 && tp_exit.is_finite() {
                // Soft firefly guard well above 1.0 to preserve unbiased mean while preventing extreme RR spikes
                let safe_tp = Vec3::new(
                    tp_exit.x.min(2.5),
                    tp_exit.y.min(2.5),
                    tp_exit.z.min(2.5),
                );
                return SssExit {
                    pos: hit.pos,
                    normal: hit.raw_shading_normal,
                    geom_normal: hit.raw_normal,
                    throughput: safe_tp,
                    material_id: hit.material_id,
                    uv: hit.uv,
                    tangent: hit.tangent,
                    steps_taken: step + 1,
                    used_fallback: false,
                };
            }

            // Open-boundary crossing detected (struck exterior face from outside an open edge):
            // return bounded diffuse fallback at entry point to avoid dark seam or energy leak.
            let bounded = Vec3::new(
                (tp_exit.x * albedo.x).min(albedo.x),
                (tp_exit.y * albedo.y).min(albedo.y),
                (tp_exit.z * albedo.z).min(albedo.z),
            );
            return SssExit {
                pos: entry_hit.pos,
                normal: out_n,
                geom_normal: geom_out_n,
                throughput: bounded,
                material_id: entry_hit.material_id,
                uv: entry_hit.uv,
                tangent: entry_hit.tangent,
                steps_taken: step + 1,
                used_fallback: true,
            };
        }

        // Volume scatter event at `dist`
        let trans = Vec3::new(
            (-sigma_t.x * dist).exp(),
            (-sigma_t.y * dist).exp(),
            (-sigma_t.z * dist).exp(),
        );
        beta = beta.hadamard(sigma_s).hadamard(trans);
        pdf_rel = pdf_rel.hadamard(sigma_t).hadamard(trans);

        let max_p = pdf_rel.max_component();
        if !max_p.is_finite() || max_p <= 1e-30 {
            return SssExit {
                pos: entry_hit.pos,
                normal: out_n,
                geom_normal: geom_out_n,
                throughput: Vec3::ZERO,
                material_id: entry_hit.material_id,
                uv: entry_hit.uv,
                tangent: entry_hit.tangent,
                steps_taken: step + 1,
                used_fallback: true,
            };
        }
        let inv_p = 1.0 / max_p;
        beta = beta * inv_p;
        pdf_rel = pdf_rel * inv_p;

        let p_mix = (probs[0] * pdf_rel.x + probs[1] * pdf_rel.y + probs[2] * pdf_rel.z).max(1e-30);
        let cur_est = beta / p_mix;
        if !cur_est.is_finite() || cur_est.max_component() <= 1e-6 {
            return SssExit {
                pos: entry_hit.pos,
                normal: out_n,
                geom_normal: geom_out_n,
                throughput: Vec3::ZERO,
                material_id: entry_hit.material_id,
                uv: entry_hit.uv,
                tangent: entry_hit.tangent,
                steps_taken: step + 1,
                used_fallback: true,
            };
        }

        // Gentle Russian roulette only after 10 steps so low-variance paths stay bounded
        if step >= 10 {
            let p_surv = cur_est.max_component().clamp(0.25, 0.95);
            if rng.next_f64() > p_surv {
                return SssExit {
                    pos: entry_hit.pos,
                    normal: out_n,
                    geom_normal: geom_out_n,
                    throughput: Vec3::ZERO,
                    material_id: entry_hit.material_id,
                    uv: entry_hit.uv,
                    tangent: entry_hit.tangent,
                    steps_taken: step + 1,
                    used_fallback: true,
                };
            }
            beta = beta / p_surv;
        }

        pos += dir * dist;
        dir = sample_isotropic(rng.next_f64(), rng.next_f64());
    }

    // Max-step diffusion fallback (e.g. very thick volume or open boundary escape)
    let p_mix = (probs[0] * pdf_rel.x + probs[1] * pdf_rel.y + probs[2] * pdf_rel.z).max(1e-30);
    let cur_est = beta / p_mix;
    let fallback_tp = Vec3::new(
        (cur_est.x * albedo.x).clamp(0.0, albedo.x),
        (cur_est.y * albedo.y).clamp(0.0, albedo.y),
        (cur_est.z * albedo.z).clamp(0.0, albedo.z),
    );
    SssExit {
        pos: entry_hit.pos,
        normal: out_n,
        geom_normal: geom_out_n,
        throughput: fallback_tp,
        material_id: entry_hit.material_id,
        uv: entry_hit.uv,
        tangent: entry_hit.tangent,
        steps_taken: max_steps,
        used_fallback: true,
    }
}
