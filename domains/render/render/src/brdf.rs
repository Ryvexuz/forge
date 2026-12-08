//! Cook-Torrance specular with the GGX distribution, plus the glTF Lambert diffuse.
//!
//! The formulas follow glTF 2.0 Appendix B (the informative sample): Schlick Fresnel, α = roughness²,
//! diffuse `(1 - F) * c_diff / π`, specular `D * V * F`. The masking term is the height-correlated Smith
//! function (Heitz 2014), which Appendix B.3.6.1 names as the more accurate form of the separable Smith
//! function printed in the sample. `MIN_ALPHA` keeps a roughness of 0 from making D infinite; a perfect
//! mirror is not representable.

use crate::math::Vec3;

/// Smallest GGX α. Roughness 0 becomes this instead of a delta function.
pub const MIN_ALPHA: f32 = 1.0e-4;

/// `α = max(roughness², MIN_ALPHA)` with roughness clamped to 0..=1.
pub fn alpha(roughness: f32) -> f32 {
    let r = roughness.clamp(0.0, 1.0);
    (r * r).max(MIN_ALPHA)
}

/// Specular color at normal incidence. `lerp(0.04, base, metallic)` from Appendix B.
pub fn f0_of(base: [f32; 3], metallic: f32) -> [f32; 3] {
    let m = metallic.clamp(0.0, 1.0);
    [
        0.04 + (base[0].max(0.0) - 0.04) * m,
        0.04 + (base[1].max(0.0) - 0.04) * m,
        0.04 + (base[2].max(0.0) - 0.04) * m,
    ]
}

/// Diffuse albedo. Metals contribute none.
pub fn c_diff_of(base: [f32; 3], metallic: f32) -> [f32; 3] {
    let m = metallic.clamp(0.0, 1.0);
    [base[0].max(0.0) * (1.0 - m), base[1].max(0.0) * (1.0 - m), base[2].max(0.0) * (1.0 - m)]
}

/// GGX / Trowbridge-Reitz normal distribution. `n_dot_h` is clamped to 0..=1 by the caller or here.
pub fn ggx_d(n_dot_h: f32, alpha: f32) -> f32 {
    let a2 = alpha * alpha;
    let nh = n_dot_h.clamp(0.0, 1.0);
    let d = nh * nh * (a2 - 1.0) + 1.0;
    a2 / (std::f32::consts::PI * d * d)
}

/// Height-correlated Smith visibility `V = G / (4 |N·L| |N·V|)`.
pub fn smith_v(n_dot_l: f32, n_dot_v: f32, alpha: f32) -> f32 {
    let a2 = alpha * alpha;
    let lambda = |n_dot: f32| (n_dot * n_dot * (1.0 - a2) + a2).max(0.0).sqrt();
    let denom = n_dot_l * lambda(n_dot_v) + n_dot_v * lambda(n_dot_l);
    if denom > 0.0 {
        0.5 / denom
    } else {
        0.0
    }
}

/// Schlick Fresnel. `v_dot_h` is `|V·H|`.
pub fn schlick(f0: [f32; 3], v_dot_h: f32) -> [f32; 3] {
    let x = (1.0 - v_dot_h).clamp(0.0, 1.0);
    let x5 = x * x * x * x * x;
    [f0[0] + (1.0 - f0[0]) * x5, f0[1] + (1.0 - f0[1]) * x5, f0[2] + (1.0 - f0[2]) * x5]
}

/// The BRDF value `f(V, L)`. Multiply by `N·L` and the light radiance to get outgoing radiance.
/// Returns zero when the light or the view is behind the surface.
pub fn eval(n: Vec3, v: Vec3, l: Vec3, base: [f32; 3], metallic: f32, roughness: f32) -> [f32; 3] {
    let n_dot_l = n.dot(l);
    let n_dot_v = n.dot(v);
    if n_dot_l <= 0.0 || n_dot_v <= 0.0 {
        return [0.0; 3];
    }
    let h = (l + v).normalize_recip();
    if h.x == 0.0 && h.y == 0.0 && h.z == 0.0 {
        return [0.0; 3];
    }
    let n_dot_h = n.dot(h).max(0.0);
    let v_dot_h = v.dot(h).abs();
    let a = alpha(roughness);
    let d = ggx_d(n_dot_h, a);
    let vis = smith_v(n_dot_l, n_dot_v, a);
    let f0 = f0_of(base, metallic);
    let f = schlick(f0, v_dot_h);
    let c_diff = c_diff_of(base, metallic);
    let inv_pi = 1.0 / std::f32::consts::PI;
    [
        (1.0 - f[0]) * c_diff[0] * inv_pi + f[0] * d * vis,
        (1.0 - f[1]) * c_diff[1] * inv_pi + f[1] * d * vis,
        (1.0 - f[2]) * c_diff[2] * inv_pi + f[2] * d * vis,
    ]
}

/// Van Der Corput radical inverse, base 2. Used by the IBL sample sequence.
pub(crate) fn radical_inverse_vdc(mut bits: u32) -> f32 {
    bits = (bits << 16) | (bits >> 16);
    bits = ((bits & 0x5555_5555) << 1) | ((bits & 0xAAAA_AAAA) >> 1);
    bits = ((bits & 0x3333_3333) << 2) | ((bits & 0xCCCC_CCCC) >> 2);
    bits = ((bits & 0x0F0F_0F0F) << 4) | ((bits & 0xF0F0_F0F0) >> 4);
    bits = ((bits & 0x00FF_00FF) << 8) | ((bits & 0xFF00_FF00) >> 8);
    (bits as f32) * 2.328_306_4e-10
}

pub(crate) fn hammersley(i: u32, n: u32) -> (f32, f32) {
    (i as f32 / n as f32, radical_inverse_vdc(i))
}

/// GGX importance sample in tangent space, N = +Z. `alpha` is roughness².
pub(crate) fn sample_ggx(xi: (f32, f32), alpha: f32) -> Vec3 {
    let a2 = alpha * alpha;
    let phi = std::f32::consts::TAU * xi.0;
    let cos_theta = ((1.0 - xi.1) / (1.0 + (a2 - 1.0) * xi.1)).clamp(0.0, 1.0).sqrt();
    let sin_theta = (1.0 - cos_theta * cos_theta).max(0.0).sqrt();
    let (s, c) = phi.sin_cos();
    Vec3::new(sin_theta * c, sin_theta * s, cos_theta)
}
