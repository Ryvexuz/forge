//! Tapered capsule hair segment intersection and Chiang / Marschner hair BSDF
//! (R, TT, TRT, TRRT+ lobes with melanin/pheomelanin Beer-Lambert absorption).

use std::f64::consts::PI;

use crate::math::{Vec3, Vec3Ext, onb_frisvad};

/// Compact `f32`-backed linear tapered hair segment (48 bytes).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompactHairSegment {
    pub p0: [f32; 3],
    pub r0: f32,
    pub p1: [f32; 3],
    pub r1: f32,
    pub u0: f32,
    pub u1: f32,
    pub strand_id: u32,
    pub material_id: u32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HairSegHit {
    pub t: f64,
    pub pos: Vec3,
    pub raw_normal: Vec3,
    pub tangent: Vec3,
    pub strand_u: f32,
}

#[inline]
fn intersect_sphere_cap(
    origin: Vec3,
    dir: Vec3,
    center: Vec3,
    radius: f64,
    t_min: f64,
    t_max: f64,
) -> Option<(f64, Vec3)> {
    if radius <= 0.0 {
        return None;
    }
    let oc = origin - center;
    // A direction that is off by the last bit of an `f32` would make a hair four times as thick from
    // half a metre away, so its length counts.
    let a = dir.dot(dir);
    let b = oc.dot(dir);
    let c = oc.dot(oc) - radius * radius;
    let disc = b * b - a * c;
    if disc < 0.0 || a <= 0.0 {
        return None;
    }
    let sd = disc.sqrt();
    for t in [(-b - sd) / a, (-b + sd) / a] {
        if t >= t_min && t <= t_max && t.is_finite() {
            let pos = origin + dir * t;
            let n = (pos - center).normalize_checked()?;
            return Some((t, n));
        }
    }
    None
}

/// Analytical ray vs. tapered-capsule (sphere-swept linear segment) intersection.
/// Returns the closest valid intersection in `[t_min, t_max]` with unflipped outward `raw_normal`.
#[must_use]
pub fn intersect_hair_segment(
    seg: &CompactHairSegment,
    origin: Vec3,
    dir: Vec3,
    t_min: f64,
    t_max: f64,
) -> Option<HairSegHit> {
    let a = Vec3::new(f64::from(seg.p0[0]), f64::from(seg.p0[1]), f64::from(seg.p0[2]));
    let b = Vec3::new(f64::from(seg.p1[0]), f64::from(seg.p1[1]), f64::from(seg.p1[2]));
    let r0 = f64::from(seg.r0).max(0.0);
    let r1 = f64::from(seg.r1).max(0.0);
    let ba = b - a;
    let m = ba.dot(ba);
    let len = m.sqrt();

    if len <= 1e-12 {
        let r = r0.max(r1);
        let (t, n) = intersect_sphere_cap(origin, dir, a, r, t_min, t_max)?;
        return Some(HairSegHit {
            t,
            pos: origin + dir * t,
            raw_normal: n,
            tangent: Vec3::new(0.0, 1.0, 0.0),
            strand_u: seg.u0,
        });
    }

    let tangent = ba / len;
    let dr = r1 - r0;

    // If one sphere encloses the other, reduce to single sphere intersection.
    if dr.abs() >= len * 0.9999 {
        let (center, rad, u) = if r0 >= r1 {
            (a, r0, seg.u0)
        } else {
            (b, r1, seg.u1)
        };
        let (t, n) = intersect_sphere_cap(origin, dir, center, rad, t_min, t_max)?;
        return Some(HairSegHit {
            t,
            pos: origin + dir * t,
            raw_normal: n,
            tangent,
            strand_u: u,
        });
    }

    let mut best_t = t_max;
    let mut best: Option<(f64, Vec3, f64)> = None;

    // 1. Cone frustum envelope: || x - a - s*ba ||^2 = (r0 + s*dr)^2 with s in [0, 1]
    let denom = m - dr * dr;
    if denom > 1e-18 {
        let oc = origin - a;
        let s0 = (ba.dot(oc) + r0 * dr) / denom;
        let s1 = ba.dot(dir) / denom;
        let q0 = oc - ba * s0;
        let q1 = dir - ba * s1;
        let rad0 = r0 + dr * s0;
        let rad1 = dr * s1;

        let qa = q1.dot(q1) - rad1 * rad1;
        let qb = q0.dot(q1) - rad0 * rad1;
        let qc = q0.dot(q0) - rad0 * rad0;

        if qa.abs() > 1e-16 {
            let disc = qb * qb - qa * qc;
            if disc >= 0.0 {
                let sd = disc.sqrt();
                let t_a = (-qb - sd) / qa;
                let t_b = (-qb + sd) / qa;
                let (t1, t2) = if t_a <= t_b { (t_a, t_b) } else { (t_b, t_a) };
                for t in [t1, t2] {
                    if t >= t_min && t <= best_t && t.is_finite() {
                        let s = s0 + s1 * t;
                        if (0.0..=1.0).contains(&s) {
                            let pos = origin + dir * t;
                            let axis_pt = a + ba * s;
                            if let Some(n) = (pos - axis_pt).normalize_checked() {
                                best_t = t;
                                best = Some((t, n, s));
                                break;
                            }
                        }
                    }
                }
            }
        } else if qb.abs() > 1e-16 {
            let t = -0.5 * qc / qb;
            if t >= t_min && t <= best_t && t.is_finite() {
                let s = s0 + s1 * t;
                if (0.0..=1.0).contains(&s) {
                    let pos = origin + dir * t;
                    let axis_pt = a + ba * s;
                    if let Some(n) = (pos - axis_pt).normalize_checked() {
                        best_t = t;
                        best = Some((t, n, s));
                    }
                }
            }
        }
    }

    // 2. Endcap spheres at a (s = 0) and b (s = 1)
    if let Some((t, n)) = intersect_sphere_cap(origin, dir, a, r0, t_min, best_t) {
        best_t = t;
        best = Some((t, n, 0.0));
    }
    if let Some((t, n)) = intersect_sphere_cap(origin, dir, b, r1, t_min, best_t) {
        best = Some((t, n, 1.0));
    }

    let (t, raw_normal, s) = best?;
    let strand_u = seg.u0 + (seg.u1 - seg.u0) * (s as f32).clamp(0.0, 1.0);
    Some(HairSegHit {
        t,
        pos: origin + dir * t,
        raw_normal,
        tangent,
        strand_u,
    })
}

/// Parameters for the Chiang et al. (2016) / Marschner physical hair BSDF.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HairBsdfParams {
    pub melanin: f64,
    pub pheomelanin: f64,
    pub longitudinal_roughness: f64,
    pub azimuthal_roughness: f64,
    pub ior: f64,
    pub cuticle_tilt_rad: f64,
}

impl Default for HairBsdfParams {
    fn default() -> Self {
        Self {
            melanin: 0.18,
            pheomelanin: 0.12,
            longitudinal_roughness: 0.25,
            azimuthal_roughness: 0.30,
            ior: 1.55,
            cuticle_tilt_rad: -2.0_f64.to_radians(),
        }
    }
}

/// Computes spectral absorption coefficient `sigma_a` from eumelanin and pheomelanin concentrations
/// calibrated so low-melanin/pheomelanin blonde (`0.02..0.07`) preserves warm golden-cream
/// chroma (`R > G >> B`, matching `#C8AF9A`–`#E0C4AC`) without turning cool ash-grey or olive.
#[inline]
#[must_use]
pub fn sigma_a_from_melanin(melanin: f64, pheomelanin: f64) -> Vec3 {
    let m = melanin.max(0.0);
    let p = pheomelanin.max(0.0);
    Vec3::new(0.40, 1.10, 1.80) * m + Vec3::new(0.07, 0.55, 1.45) * p
}

/// Exponentially scaled modified Bessel function of the first kind `I_0e(x) = exp(-|x|) * I_0(x)`.
#[inline]
#[must_use]
pub fn bessel_i0e(x: f64) -> f64 {
    let ax = x.abs();
    if ax <= 3.75 {
        let y = (ax / 3.75) * (ax / 3.75);
        let i0 = 1.0
            + y * (3.515_622_9
                + y * (3.089_942_4
                    + y * (1.206_749_2
                        + y * (0.265_973_2 + y * (0.036_076_8 + y * 0.004_581_3)))));
        i0 * (-ax).exp()
    } else {
        let y = 3.75 / ax;
        let poly = 0.398_942_28
            + y * (0.013_285_92
                + y * (0.002_253_19
                    + y * (-0.001_575_65
                        + y * (0.009_162_81
                            + y * (-0.020_577_06
                                + y * (0.026_355_37 + y * (-0.016_476_33 + y * 0.003_923_77)))))));
        poly / ax.sqrt()
    }
}

#[inline]
fn longitudinal_variance(beta_m: f64) -> f64 {
    let b = beta_m.clamp(0.04, 1.0);
    let b2 = b * b;
    let b4 = b2 * b2;
    let b20 = b4 * b4 * b4 * b4 * b4;
    let s = 0.726 * b + 0.812 * b2 + 3.7 * b20;
    (s * s).max(1e-4)
}

#[inline]
fn azimuthal_scale(beta_n: f64) -> f64 {
    let b = beta_n.clamp(0.04, 1.0);
    let b2 = b * b;
    let b4 = b2 * b2;
    let b22 = b4 * b4 * b4 * b4 * b4 * b2;
    let sqrt_pi_8 = (PI / 8.0).sqrt();
    (sqrt_pi_8 * (0.265 * b + 1.194 * b2 + 5.372 * b22)).max(1e-4)
}

/// Longitudinal scattering lobe `M_p(theta_i, theta_o)` normalized such that
/// `integral_{-pi/2}^{pi/2} M_p(theta_i, theta_o) * cos(theta_i) dtheta_i = 1.0`.
#[inline]
#[must_use]
pub fn longitudinal_m(sin_theta_i: f64, cos_theta_i: f64, sin_theta_o: f64, cos_theta_o: f64, v: f64) -> f64 {
    let kappa = 1.0 / v.max(1e-5);
    let factor = if kappa < 1e-4 {
        0.5 / (1.0 - kappa + (2.0 / 3.0) * kappa * kappa)
    } else if kappa > 25.0 {
        kappa
    } else {
        kappa / (1.0 - (-2.0 * kappa).exp())
    };
    let exponent = kappa * (-sin_theta_i * sin_theta_o + cos_theta_i * cos_theta_o - 1.0);
    factor * exponent.exp() * bessel_i0e(kappa * cos_theta_i * cos_theta_o)
}

#[inline]
fn logistic(x: f64, s: f64) -> f64 {
    let ax = x.abs();
    let e = (-ax / s).exp();
    e / (s * (1.0 + e) * (1.0 + e))
}

#[inline]
fn logistic_cdf(x: f64, s: f64) -> f64 {
    1.0 / (1.0 + (-x / s).exp())
}

#[inline]
fn wrap_pi(mut a: f64) -> f64 {
    while a > PI {
        a -= 2.0 * PI;
    }
    while a < -PI {
        a += 2.0 * PI;
    }
    a
}

#[inline]
fn trimmed_logistic_pdf(x: f64, s: f64) -> f64 {
    let w = wrap_pi(x);
    let norm = logistic_cdf(PI, s) - logistic_cdf(-PI, s);
    logistic(w, s) / norm.max(1e-12)
}

#[inline]
fn fresnel_dielectric(cos_theta_i: f64, ior: f64) -> f64 {
    let cos_i = cos_theta_i.clamp(0.0, 1.0);
    let sin2_t = (1.0 - cos_i * cos_i) / (ior * ior);
    if sin2_t >= 1.0 {
        return 1.0;
    }
    let cos_t = (1.0 - sin2_t).sqrt();
    let r_par = (ior * cos_i - cos_t) / (ior * cos_i + cos_t);
    let r_perp = (cos_i - ior * cos_t) / (cos_i + ior * cos_t);
    0.5 * (r_par * r_par + r_perp * r_perp)
}

// 8-point Gauss-Legendre quadrature nodes and weights on [-1, 1]
const GL8_NODES: [f64; 8] = [
    -0.960_289_856_497_536_3,
    -0.796_666_477_413_626_7,
    -0.525_532_409_916_329,
    -0.183_434_642_495_649_8,
    0.183_434_642_495_649_8,
    0.525_532_409_916_329,
    0.796_666_477_413_626_7,
    0.960_289_856_497_536_3,
];
const GL8_WEIGHTS: [f64; 8] = [
    0.101_228_536_290_376_26,
    0.222_381_034_453_374_47,
    0.313_706_645_877_887_3,
    0.362_683_783_378_362,
    0.362_683_783_378_362,
    0.313_706_645_877_887_3,
    0.222_381_034_453_374_47,
    0.101_228_536_290_376_26,
];

#[inline]
fn lobe_attenuation(
    h: f64,
    cos_theta_o: f64,
    sin_theta_o: f64,
    ior: f64,
    sigma_a: Vec3,
) -> ([Vec3; 4], f64) {
    let cos_gamma_o = (1.0 - h * h).max(0.0).sqrt();
    let cos_theta = (cos_theta_o * cos_gamma_o).clamp(0.0, 1.0);
    let f = fresnel_dielectric(cos_theta, ior);

    let sin_theta_t = (sin_theta_o / ior).clamp(-1.0, 1.0);
    let cos_theta_t = (1.0 - sin_theta_t * sin_theta_t).max(1e-6).sqrt();
    let eta_prime = (ior * ior - sin_theta_o * sin_theta_o).max(1e-6).sqrt() / cos_theta_o.max(1e-6);
    let sin_gamma_t = (h / eta_prime.max(1.0)).clamp(-1.0, 1.0);
    let cos_gamma_t = (1.0 - sin_gamma_t * sin_gamma_t).max(0.0).sqrt();
    let gamma_t = sin_gamma_t.asin();

    let path = 2.0 * cos_gamma_t / cos_theta_t;
    let t = Vec3::new(
        (-sigma_a.x * path).exp(),
        (-sigma_a.y * path).exp(),
        (-sigma_a.z * path).exp(),
    );

    let one_m_f = 1.0 - f;
    let a0 = Vec3::splat(f);
    let a1 = t * (one_m_f * one_m_f);
    let a2 = a1.hadamard(t) * f;
    // Geometric sum of remaining internal reflections p >= 3 (TRRT+)
    let denom = Vec3::new(
        (1.0 - f * t.x).max(1e-6),
        (1.0 - f * t.y).max(1e-6),
        (1.0 - f * t.z).max(1e-6),
    );
    let a3 = Vec3::new(
        a2.x * f * t.x / denom.x,
        a2.y * f * t.y / denom.y,
        a2.z * f * t.z / denom.z,
    );
    ([a0, a1, a2, a3], gamma_t)
}

#[inline]
fn lobe_longitudinal_params(
    theta_o: f64,
    tilt: f64,
    v0: f64,
) -> [(f64, f64, f64); 4] {
    let v = [v0, 0.25 * v0, 4.0 * v0, 4.0 * v0];
    let shifts = [-2.0 * tilt, tilt, 4.0 * tilt, 4.0 * tilt];
    let mut out = [(0.0, 1.0, v0); 4];
    for p in 0..4 {
        let tp = (theta_o - shifts[p]).clamp(-PI * 0.499, PI * 0.499);
        let (st, ct) = tp.sin_cos();
        out[p] = (st, ct, v[p]);
    }
    out
}

#[inline]
fn strand_angles(tangent: Vec3, dir: Vec3) -> (f64, f64, f64, f64) {
    let u = tangent.normalize_checked().unwrap_or(Vec3::new(0.0, 1.0, 0.0));
    let (v_axis, w_axis) = onb_frisvad(u);
    let sin_theta = dir.dot(u).clamp(-1.0, 1.0);
    let cos_theta = (1.0 - sin_theta * sin_theta).max(0.0).sqrt();
    let theta = sin_theta.asin();
    let phi = dir.dot(w_axis).atan2(dir.dot(v_axis));
    (theta, sin_theta, cos_theta, phi)
}

/// Evaluates the solid-angle Chiang hair scattering kernel `S(wo, wi)` integrated over strand width,
/// such that `integral_{S^2} S(wo, wi) d_omega_i <= 1.0`.
#[must_use]
pub fn eval_hair_bsdf(params: &HairBsdfParams, tangent: Vec3, wo: Vec3, wi: Vec3) -> Vec3 {
    let (theta_o, sin_theta_o, cos_theta_o, phi_o) = strand_angles(tangent, wo);
    let (_theta_i, sin_theta_i, cos_theta_i, phi_i) = strand_angles(tangent, wi);
    let dphi_base = phi_i - phi_o;

    let v0 = longitudinal_variance(params.longitudinal_roughness);
    let s = azimuthal_scale(params.azimuthal_roughness);
    let sigma_a = sigma_a_from_melanin(params.melanin, params.pheomelanin);
    let long_p = lobe_longitudinal_params(theta_o, params.cuticle_tilt_rad, v0);

    let mut m_p = [0.0_f64; 4];
    for p in 0..4 {
        let (st_o, ct_o, vp) = long_p[p];
        m_p[p] = longitudinal_m(sin_theta_i, cos_theta_i, st_o, ct_o, vp);
    }

    let mut total = Vec3::ZERO;
    for k in 0..8 {
        let h = GL8_NODES[k];
        let w = 0.5 * GL8_WEIGHTS[k];
        let gamma_o = h.asin();
        let (a_p, gamma_t) = lobe_attenuation(h, cos_theta_o, sin_theta_o, params.ior, sigma_a);

        let mut local = Vec3::ZERO;
        for p in 0..4 {
            let big_phi = 2.0 * (p as f64) * gamma_t - 2.0 * gamma_o + (p as f64) * PI;
            let n_p = if p == 3 {
                1.0 / (2.0 * PI)
            } else {
                trimmed_logistic_pdf(dphi_base - big_phi, s)
            };
            local += a_p[p] * (m_p[p] * n_p);
        }
        total += local * w;
    }
    total
}

/// Evaluates the exact solid-angle PDF matching `sample_hair_bsdf`.
#[must_use]
pub fn pdf_hair_bsdf(params: &HairBsdfParams, tangent: Vec3, wo: Vec3, wi: Vec3) -> f64 {
    let (theta_o, sin_theta_o, cos_theta_o, phi_o) = strand_angles(tangent, wo);
    let (_theta_i, sin_theta_i, cos_theta_i, phi_i) = strand_angles(tangent, wi);
    let dphi_base = phi_i - phi_o;

    let v0 = longitudinal_variance(params.longitudinal_roughness);
    let s = azimuthal_scale(params.azimuthal_roughness);
    let sigma_a = sigma_a_from_melanin(params.melanin, params.pheomelanin);
    let long_p = lobe_longitudinal_params(theta_o, params.cuticle_tilt_rad, v0);

    let mut m_p = [0.0_f64; 4];
    for p in 0..4 {
        let (st_o, ct_o, vp) = long_p[p];
        m_p[p] = longitudinal_m(sin_theta_i, cos_theta_i, st_o, ct_o, vp);
    }

    let mut pdf = 0.0_f64;
    for k in 0..8 {
        let h = GL8_NODES[k];
        let w = 0.5 * GL8_WEIGHTS[k];
        let gamma_o = h.asin();
        let (a_p, gamma_t) = lobe_attenuation(h, cos_theta_o, sin_theta_o, params.ior, sigma_a);

        let mut ap_lum = [0.0_f64; 4];
        let mut sum_lum = 0.0_f64;
        for p in 0..4 {
            ap_lum[p] = a_p[p].max_component();
            sum_lum += ap_lum[p];
        }
        if sum_lum <= 1e-12 {
            continue;
        }
        let mut local_pdf = 0.0_f64;
        for p in 0..4 {
            let prob_p = ap_lum[p] / sum_lum;
            let big_phi = 2.0 * (p as f64) * gamma_t - 2.0 * gamma_o + (p as f64) * PI;
            let n_p = if p == 3 {
                1.0 / (2.0 * PI)
            } else {
                trimmed_logistic_pdf(dphi_base - big_phi, s)
            };
            local_pdf += prob_p * m_p[p] * n_p;
        }
        pdf += local_pdf * w;
    }
    pdf.max(0.0)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HairBsdfSample {
    pub wi_world: Vec3,
    pub weight: Vec3,
    pub pdf: f64,
}

/// Importance-samples a scattered outgoing direction `wi_world` for the Chiang hair BSDF.
#[must_use]
pub fn sample_hair_bsdf(
    params: &HairBsdfParams,
    tangent: Vec3,
    wo: Vec3,
    u: [f64; 5],
) -> Option<HairBsdfSample> {
    let [u0, u1, u2, u3, u4] = u;
    let u_tan = tangent.normalize_checked()?;
    let (v_axis, w_axis) = onb_frisvad(u_tan);
    let (theta_o, sin_theta_o, cos_theta_o, phi_o) = strand_angles(u_tan, wo);

    // 1. Select GL8 h-node proportional to quadrature weights (matches eval/pdf exactly)
    let mut k_sel = 7_usize;
    let mut cdf = 0.0_f64;
    let u_h = u0.clamp(0.0, 0.999_999_999);
    for (k, &w) in GL8_WEIGHTS.iter().enumerate() {
        cdf += 0.5 * w;
        if u_h <= cdf {
            k_sel = k;
            break;
        }
    }
    let h = GL8_NODES[k_sel];
    let gamma_o = h.asin();

    let v0 = longitudinal_variance(params.longitudinal_roughness);
    let s = azimuthal_scale(params.azimuthal_roughness);
    let sigma_a = sigma_a_from_melanin(params.melanin, params.pheomelanin);
    let (a_p, gamma_t) = lobe_attenuation(h, cos_theta_o, sin_theta_o, params.ior, sigma_a);

    // 2. Select lobe p in 0..4 proportional to A_p
    let mut ap_lum = [0.0_f64; 4];
    let mut sum_lum = 0.0_f64;
    for p in 0..4 {
        ap_lum[p] = a_p[p].max_component();
        sum_lum += ap_lum[p];
    }
    if sum_lum <= 1e-12 {
        return None;
    }
    let mut p_sel = 3_usize;
    let mut p_cdf = 0.0_f64;
    let u_lobe = u1.clamp(0.0, 0.999_999_999) * sum_lum;
    for (p, &lum) in ap_lum.iter().enumerate() {
        p_cdf += lum;
        if u_lobe <= p_cdf {
            p_sel = p;
            break;
        }
    }

    // 3. Sample longitudinal sin(theta_i) via exact vMF cone sampling around -theta_o_p
    let long_p = lobe_longitudinal_params(theta_o, params.cuticle_tilt_rad, v0);
    let (st_o, ct_o, vp) = long_p[p_sel];
    let kappa = 1.0 / vp.max(1e-5);
    let uu = u2.clamp(1e-12, 1.0 - 1e-12);
    let cos_cone = if kappa < 1e-4 {
        1.0 - 2.0 * uu
    } else if kappa > 25.0 {
        1.0 + vp * uu.ln()
    } else {
        1.0 + vp * (uu + (1.0 - uu) * (-2.0 * kappa).exp()).ln()
    }
    .clamp(-1.0, 1.0);
    let sin_cone = (1.0 - cos_cone * cos_cone).max(0.0).sqrt();

    // Sample azimuthal deflection dphi
    let dphi = if p_sel == 3 {
        2.0 * PI * u3 - PI
    } else {
        let c0 = logistic_cdf(-PI, s);
        let c1 = logistic_cdf(PI, s);
        let target = (c0 + (c1 - c0) * u3.clamp(1e-9, 1.0 - 1e-9)).clamp(1e-12, 1.0 - 1e-12);
        -s * ((1.0 / target) - 1.0).ln()
    };

    let psi = 2.0 * PI * u4.clamp(0.0, 1.0);
    let sin_theta_i = (-cos_cone * st_o + sin_cone * psi.cos() * ct_o).clamp(-1.0, 1.0);
    let cos_theta_i = (1.0 - sin_theta_i * sin_theta_i).max(0.0).sqrt();

    let big_phi = 2.0 * (p_sel as f64) * gamma_t - 2.0 * gamma_o + (p_sel as f64) * PI;
    let phi_i = phi_o + big_phi + dphi;

    let wi_world = (u_tan * sin_theta_i
        + (v_axis * phi_i.cos() + w_axis * phi_i.sin()) * cos_theta_i)
        .normalize_checked()?;

    let pdf = pdf_hair_bsdf(params, u_tan, wo, wi_world);
    if pdf <= 1e-12 || !pdf.is_finite() {
        return None;
    }
    let val = eval_hair_bsdf(params, u_tan, wo, wi_world);
    let weight = val / pdf;
    if !weight.is_finite() || weight.min_component() < 0.0 {
        return None;
    }
    Some(HairBsdfSample {
        wi_world,
        weight,
        pdf,
    })
}
