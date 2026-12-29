//! Cosine-weighted diffuse & GGX importance sampling plus power-heuristic MIS.

use std::f64::consts::PI;

use crate::material::{PbrMaterial, d_ggx, eval_bsdf_local};
use crate::math::{Vec3, Vec3Ext, onb_frisvad};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BsdfSample {
    pub wi_world: Vec3,
    pub weight: Vec3,
    pub pdf: f64,
}

#[inline]
#[must_use]
pub fn power_heuristic(pdf_a: f64, pdf_b: f64) -> f64 {
    let a2 = pdf_a * pdf_a;
    let b2 = pdf_b * pdf_b;
    let sum = a2 + b2;
    if sum <= 1e-30 { 0.0 } else { a2 / sum }
}

/// Evaluates mixture importance-sampling PDF in local coordinates (`n = +Z`).
#[must_use]
pub fn pdf_bsdf_local(mat: &PbrMaterial, wo: Vec3, wi: Vec3) -> f64 {
    if wo.z <= 1e-9 || wi.z <= 1e-9 {
        return 0.0;
    }
    let pdf_diff = wi.z / PI;
    let p_spec = mat.specular_prob();
    if p_spec <= 0.0 {
        return pdf_diff;
    }
    let Some(h) = (wo + wi).normalize_checked() else {
        return (1.0 - p_spec) * pdf_diff;
    };
    let n_dot_h = h.z.max(0.0);
    let v_dot_h = wo.dot(h);
    if v_dot_h <= 1e-12 {
        return (1.0 - p_spec) * pdf_diff;
    }
    let pdf_h = d_ggx(n_dot_h, mat.effective_alpha()) * n_dot_h;
    let pdf_spec = pdf_h / (4.0 * v_dot_h);
    let total = p_spec * pdf_spec + (1.0 - p_spec) * pdf_diff;
    if total.is_finite() { total.max(0.0) } else { 0.0 }
}

/// Draws a cosine-weighted direction around `+Z`.
#[inline]
#[must_use]
pub fn sample_cosine_hemisphere(u1: f64, u2: f64) -> Vec3 {
    let r = u1.clamp(0.0, 1.0).sqrt();
    let phi = 2.0 * PI * u2.clamp(0.0, 1.0);
    let x = r * phi.cos();
    let y = r * phi.sin();
    let z = (1.0 - u1).clamp(0.0, 1.0).sqrt();
    Vec3::new(x, y, z)
}

/// Draws a GGX microfacet normal `h` around `+Z`.
#[inline]
#[must_use]
pub fn sample_ggx_half(alpha: f64, u1: f64, u2: f64) -> Vec3 {
    let a2 = alpha * alpha;
    let u = u1.clamp(1e-12, 1.0 - 1e-12);
    let phi = 2.0 * PI * u2.clamp(0.0, 1.0);
    let cos2 = ((1.0 - u) / (1.0 + (a2 - 1.0) * u)).clamp(0.0, 1.0);
    let cos_theta = cos2.sqrt();
    let sin_theta = (1.0 - cos2).max(0.0).sqrt();
    Vec3::new(sin_theta * phi.cos(), sin_theta * phi.sin(), cos_theta)
}

/// Samples a new outgoing ray direction weighted by `f_r * cos(theta_i) / pdf`.
#[must_use]
pub fn sample_bsdf(mat: &PbrMaterial, n_world: Vec3, wo_world: Vec3, u0: f64, u1: f64, u2: f64) -> Option<BsdfSample> {
    let (t, b) = onb_frisvad(n_world);
    let wo_local = Vec3::new(wo_world.dot(t), wo_world.dot(b), wo_world.dot(n_world));
    if wo_local.z <= 1e-9 {
        return None;
    }
    let p_spec = mat.specular_prob();
    let wi_local = if u0 < p_spec {
        let h = sample_ggx_half(mat.effective_alpha(), u1, u2);
        let wi = h * (2.0 * wo_local.dot(h)) - wo_local;
        if wi.z <= 1e-9 {
            return None;
        }
        wi.normalize_checked()?
    } else {
        sample_cosine_hemisphere(u1, u2)
    };
    let pdf = pdf_bsdf_local(mat, wo_local, wi_local);
    if pdf <= 1e-12 || !pdf.is_finite() {
        return None;
    }
    let f = eval_bsdf_local(mat, wo_local, wi_local);
    let weight = f * (wi_local.z / pdf);
    if !weight.is_finite() || weight.min_component() < 0.0 {
        return None;
    }
    Some(BsdfSample {
        wi_world: t * wi_local.x + b * wi_local.y + n_world * wi_local.z,
        weight,
        pdf,
    })
}

#[must_use]
pub fn eval_bsdf_world(mat: &PbrMaterial, n_world: Vec3, wo_world: Vec3, wi_world: Vec3) -> Vec3 {
    let (t, b) = onb_frisvad(n_world);
    let wo_local = Vec3::new(wo_world.dot(t), wo_world.dot(b), wo_world.dot(n_world));
    let wi_local = Vec3::new(wi_world.dot(t), wi_world.dot(b), wi_world.dot(n_world));
    eval_bsdf_local(mat, wo_local, wi_local)
}

#[must_use]
pub fn pdf_bsdf_world(mat: &PbrMaterial, n_world: Vec3, wo_world: Vec3, wi_world: Vec3) -> f64 {
    let (t, b) = onb_frisvad(n_world);
    let wo_local = Vec3::new(wo_world.dot(t), wo_world.dot(b), wo_world.dot(n_world));
    let wi_local = Vec3::new(wi_world.dot(t), wi_world.dot(b), wi_world.dot(n_world));
    pdf_bsdf_local(mat, wo_local, wi_local)
}

/// Evaluates `(f_r, pdf)` sharing a single orthonormal basis build (bit-identical to separate calls).
#[inline]
#[must_use]
pub(crate) fn eval_and_pdf_bsdf_world(
    mat: &PbrMaterial,
    n_world: Vec3,
    wo_world: Vec3,
    wi_world: Vec3,
) -> (Vec3, f64) {
    let (t, b) = onb_frisvad(n_world);
    let wo_local = Vec3::new(wo_world.dot(t), wo_world.dot(b), wo_world.dot(n_world));
    let wi_local = Vec3::new(wi_world.dot(t), wi_world.dot(b), wi_world.dot(n_world));
    (
        eval_bsdf_local(mat, wo_local, wi_local),
        pdf_bsdf_local(mat, wo_local, wi_local),
    )
}
