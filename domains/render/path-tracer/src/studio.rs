//! Production studio path tracer: `RichMaterial` (textures, normal maps, Charlie cloth sheen,
//! dielectric clearcoat, Fresnel transmission/refraction, isolated SSS), `AreaLightQuad` with MIS,
//! analytical `StudioBackdrop`, `ToneMapOp`, and multi-threaded 16-px halo-overlapped tiled renderer.

use std::f64::consts::PI;

use mediaio::denoise::{AovBuffer, DenoiseInput, ImageDenoiser, JointATrousConfig, JointATrousDenoiser};
use mediaio::visual_eval::{EvalImage, VisualMetrics, evaluate as eval_visual_images};

use crate::camera::ThinLensCamera;
use crate::env::EnvironmentMap;
use crate::hair::{
    HairBsdfParams, eval_hair_bsdf, pdf_hair_bsdf, sample_hair_bsdf, sigma_a_from_melanin,
};
use crate::material::{PbrMaterial, d_ggx, eval_bsdf_local, f_schlick, v_smith_ggx_correlated};
use crate::math::{
    Aabb, Ray, Rng, RngExt, Vec3, Vec3Ext, local_to_world, onb_frisvad, seed_for_pixel,
};
use crate::sampling::{
    pdf_bsdf_local, power_heuristic, sample_bsdf, sample_cosine_hemisphere, sample_ggx_half,
};
use threads::prelude::*;
use crate::scene::Camera;
use crate::sss::{SssParams, random_walk_sss};
use crate::studio_bvh::{RichHit, RichHitKind, StudioBvh};
use crate::texture::{
    Texture2D, decode_tangent_normal, linear_to_srgb_f64, perturb_normal_tangent_space,
    srgb_to_linear_f64,
};

/// Extended production material wrapping `PbrMaterial` with textures, SSS, cloth sheen,
/// dielectric clearcoat, Fresnel refraction/transmission, and optional hair overrides.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RichMaterial {
    pub base: PbrMaterial,
    pub albedo_tex: Option<usize>,
    pub normal_tex: Option<usize>,
    pub normal_strength: f64,
    pub roughness_tex: Option<usize>,
    pub sss_tex: Option<usize>,
    pub alpha_tex: Option<usize>,
    pub alpha_cutoff: f64,
    pub ior: f64,
    pub transmission: f64,
    pub sss_radius_m: Vec3,
    pub sss_weight: f64,
    pub sss_group_id: u32,
    pub sheen: f64,
    pub sheen_color: Vec3,
    pub sheen_roughness: f64,
    pub coat_weight: f64,
    pub coat_roughness: f64,
    pub coat_ior: f64,
    pub hair_params: Option<HairBsdfParams>,
}

impl RichMaterial {
    #[must_use]
    pub fn from_pbr(base: PbrMaterial) -> Self {
        Self {
            base,
            albedo_tex: None,
            normal_tex: None,
            normal_strength: 1.0,
            roughness_tex: None,
            sss_tex: None,
            alpha_tex: None,
            alpha_cutoff: 0.5,
            ior: 1.5,
            transmission: 0.0,
            sss_radius_m: Vec3::ZERO,
            sss_weight: 0.0,
            sss_group_id: 0,
            sheen: 0.0,
            sheen_color: Vec3::ONE,
            sheen_roughness: 0.4,
            coat_weight: 0.0,
            coat_roughness: 0.1,
            coat_ior: 1.5,
            hair_params: None,
        }
    }
}

impl Default for RichMaterial {
    fn default() -> Self {
        Self::from_pbr(PbrMaterial {
            base_color: Vec3::splat(0.8),
            metallic: 0.0,
            roughness: 0.5,
            specular_weight: 1.0,
            emission: Vec3::ZERO,
        })
    }
}

/// Arbitrary-oriented softbox rectangle emitter supporting MIS area + BSDF sampling.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AreaLightQuad {
    pub corner: Vec3,
    pub edge_u: Vec3,
    pub edge_v: Vec3,
    pub normal: Vec3,
    pub area: f64,
    pub emission: Vec3,
    pub two_sided: bool,
}

impl AreaLightQuad {
    #[must_use]
    pub fn new(corner: Vec3, edge_u: Vec3, edge_v: Vec3, emission: Vec3, two_sided: bool) -> Self {
        let cross = edge_u.cross(edge_v);
        let area = cross.length().max(1e-12);
        let normal = cross / area;
        Self {
            corner,
            edge_u,
            edge_v,
            normal,
            area,
            emission,
            two_sided,
        }
    }

    /// Constructs an oriented rectangular softbox centered at `center` aimed toward `target`.
    #[must_use]
    pub fn from_center_target(
        center: Vec3,
        target: Vec3,
        up_hint: Vec3,
        width: f64,
        height: f64,
        emission: Vec3,
    ) -> Self {
        let n = (target - center)
            .normalize_checked()
            .unwrap_or(Vec3::new(0.0, 0.0, -1.0));
        let u_dir = up_hint
            .cross(n)
            .normalize_checked()
            .unwrap_or(Vec3::new(1.0, 0.0, 0.0));
        let v_dir = n.cross(u_dir).normalize_checked().unwrap_or(Vec3::new(0.0, 1.0, 0.0));
        let edge_u = u_dir * width;
        let edge_v = v_dir * height;
        let corner = center - edge_u * 0.5 - edge_v * 0.5;
        // Note: u_dir x v_dir = -n if up x n = u, so orient edge order so edge_u x edge_v aligns with n
        let cross = edge_u.cross(edge_v);
        if cross.dot(n) >= 0.0 {
            Self::new(corner, edge_u, edge_v, emission, false)
        } else {
            let corner2 = center - edge_v * 0.5 - edge_u * 0.5;
            Self::new(corner2, edge_v, edge_u, emission, false)
        }
    }

    #[must_use]
    pub fn intersect(&self, ray: &Ray, t_max: f64) -> Option<(f64, Vec3, Vec3)> {
        let denom = ray.dir.dot(self.normal);
        if denom.abs() < 1e-10 {
            return None;
        }
        if !self.two_sided && denom >= 0.0 {
            return None;
        }
        let t = (self.corner - ray.origin).dot(self.normal) / denom;
        if t < ray.t_min || t > t_max || !t.is_finite() {
            return None;
        }
        let p = ray.at(t);
        let rel = p - self.corner;
        let uu = self.edge_u.dot(self.edge_u);
        let vv = self.edge_v.dot(self.edge_v);
        let uv = self.edge_u.dot(self.edge_v);
        let ru = rel.dot(self.edge_u);
        let rv = rel.dot(self.edge_v);
        let det = uu * vv - uv * uv;
        if det.abs() <= 1e-18 {
            return None;
        }
        let inv_det = 1.0 / det;
        let s = (ru * vv - rv * uv) * inv_det;
        let w = (rv * uu - ru * uv) * inv_det;
        if (0.0..=1.0).contains(&s) && (0.0..=1.0).contains(&w) {
            let n = if denom < 0.0 { self.normal } else { -self.normal };
            Some((t, p, n))
        } else {
            None
        }
    }

    #[inline]
    #[must_use]
    pub fn sample_point(&self, u1: f64, u2: f64) -> (Vec3, Vec3) {
        let p = self.corner + self.edge_u * u1.clamp(0.0, 1.0) + self.edge_v * u2.clamp(0.0, 1.0);
        (p, self.normal)
    }
}

/// Analytical studio cyclorama vertical gradient + soft floor bounce.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StudioBackdrop {
    pub top_color: Vec3,
    pub mid_color: Vec3,
    pub bot_color: Vec3,
    pub mid_y_frac: f64,
    pub floor_bounce_color: Vec3,
}

impl StudioBackdrop {
    /// Default commercial studio cyclorama calibrated to SPEC.md Section 1.3 (`#BDBAB8` -> `#CDCCCA` -> `#D4D4D2`).
    #[must_use]
    pub fn studio_cyclorama_default() -> Self {
        let dec = |r: u8, g: u8, b: u8| -> Vec3 {
            Vec3::new(
                srgb_to_linear_f64(f64::from(r) / 255.0),
                srgb_to_linear_f64(f64::from(g) / 255.0),
                srgb_to_linear_f64(f64::from(b) / 255.0),
            )
        };
        let top = dec(189, 186, 184);
        let mid = dec(205, 204, 202);
        let bot = dec(213, 212, 210);
        Self {
            top_color: top,
            mid_color: mid,
            bot_color: bot,
            mid_y_frac: 0.5,
            floor_bounce_color: bot * 0.85,
        }
    }

    #[must_use]
    pub fn eval_primary(&self, screen_y_norm: f64) -> Vec3 {
        let y = screen_y_norm.clamp(0.0, 1.0);
        let m = self.mid_y_frac.clamp(0.05, 0.95);
        if y <= m {
            let t = (y / m).clamp(0.0, 1.0);
            let s = t * t * (3.0 - 2.0 * t);
            self.top_color.lerp(self.mid_color, s)
        } else {
            let t = ((y - m) / (1.0 - m)).clamp(0.0, 1.0);
            let s = t * t * (3.0 - 2.0 * t);
            self.mid_color.lerp(self.bot_color, s)
        }
    }

    #[must_use]
    pub fn eval_env(&self, dir: Vec3) -> Vec3 {
        if dir.y < 0.0 {
            let t = (-dir.y).clamp(0.0, 1.0);
            self.mid_color.lerp(self.floor_bounce_color, t)
        } else {
            let t = dir.y.clamp(0.0, 1.0);
            self.mid_color.lerp(self.top_color, t)
        }
    }
}

impl Default for StudioBackdrop {
    fn default() -> Self {
        Self::studio_cyclorama_default()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToneMapOp {
    Linear,
    KhronosPbrNeutral,
    AcesFitted,
    AgxPunchy,
}

#[must_use]
pub fn khronos_pbr_neutral_tonemap(rgb: Vec3) -> Vec3 {
    let start_compression = 0.8 - 0.04;
    let desaturation = 0.15;
    let mut r = rgb.x.max(0.0);
    let mut g = rgb.y.max(0.0);
    let mut b = rgb.z.max(0.0);
    let x = r.min(g).min(b);
    let offset = if x < 0.08 { x - 6.25 * x * x } else { 0.04 };
    r -= offset;
    g -= offset;
    b -= offset;
    let peak = r.max(g).max(b);
    if peak < start_compression {
        return Vec3::new(r, g, b);
    }
    let d = 1.0 - start_compression;
    let new_peak = 1.0 - (d * d) / (peak + d - start_compression);
    let scale = new_peak / peak;
    r *= scale;
    g *= scale;
    b *= scale;
    let desat = 1.0 - 1.0 / (desaturation * (peak - new_peak) + 1.0);
    Vec3::new(
        r * (1.0 - desat) + new_peak * desat,
        g * (1.0 - desat) + new_peak * desat,
        b * (1.0 - desat) + new_peak * desat,
    )
}

#[must_use]
pub fn aces_fitted_tonemap(rgb: Vec3) -> Vec3 {
    let c = Vec3::new(rgb.x.max(0.0), rgb.y.max(0.0), rgb.z.max(0.0));
    // sRGB -> AP1/ACEScg-fitted input matrix (Stephen Hill)
    let r = 0.59719 * c.x + 0.35458 * c.y + 0.04823 * c.z;
    let g = 0.07600 * c.x + 0.90834 * c.y + 0.01566 * c.z;
    let b = 0.02840 * c.x + 0.13383 * c.y + 0.83777 * c.z;

    let rrt_odt = |v: f64| -> f64 {
        let a = v * (v + 0.0245786) - 0.000090537;
        let den = v * (0.983729 * v + 0.4329510) + 0.238081;
        a / den
    };
    let ar = rrt_odt(r);
    let ag = rrt_odt(g);
    let ab = rrt_odt(b);

    Vec3::new(
        (1.60475 * ar - 0.53108 * ag - 0.07367 * ab).clamp(0.0, 1.0),
        (-0.10208 * ar + 1.10813 * ag - 0.00605 * ab).clamp(0.0, 1.0),
        (-0.00327 * ar - 0.07276 * ag + 1.07602 * ab).clamp(0.0, 1.0),
    )
}

#[must_use]
pub fn agx_punchy_tonemap(rgb: Vec3) -> Vec3 {
    let f = |v: f64| -> f64 {
        let x = v.max(0.0);
        (x / (x + 0.18)).powf(1.22).clamp(0.0, 1.0)
    };
    Vec3::new(f(rgb.x), f(rgb.y), f(rgb.z))
}

#[must_use]
pub fn apply_tonemap(linear: Vec3, exposure: f64, op: ToneMapOp) -> Vec3 {
    let scaled = Vec3::new(
        (linear.x * exposure).max(0.0),
        (linear.y * exposure).max(0.0),
        (linear.z * exposure).max(0.0),
    );
    match op {
        ToneMapOp::Linear => Vec3::new(
            scaled.x.clamp(0.0, 1.0),
            scaled.y.clamp(0.0, 1.0),
            scaled.z.clamp(0.0, 1.0),
        ),
        ToneMapOp::KhronosPbrNeutral => khronos_pbr_neutral_tonemap(scaled),
        ToneMapOp::AcesFitted => aces_fitted_tonemap(scaled),
        ToneMapOp::AgxPunchy => agx_punchy_tonemap(scaled),
    }
}

#[must_use]
pub fn tonemap_to_srgb_u8(linear: Vec3, exposure: f64, op: ToneMapOp) -> [u8; 3] {
    let toned = apply_tonemap(linear, exposure, op);
    let enc = |c: f64| -> u8 { (linear_to_srgb_f64(c) * 255.0).round().clamp(0.0, 255.0) as u8 };
    [enc(toned.x), enc(toned.y), enc(toned.z)]
}

/// Complete studio render scene containing `StudioBvh`, `RichMaterial`s, `Texture2D`s,
/// `AreaLightQuad`s, and `StudioBackdrop`.
#[derive(Debug, Clone)]
pub struct StudioScene {
    pub camera: Camera,
    pub bvh: StudioBvh,
    pub materials: Vec<RichMaterial>,
    pub textures: Vec<Texture2D>,
    pub lights: Vec<AreaLightQuad>,
    pub backdrop: StudioBackdrop,
    pub character_aabb: Option<Aabb>,
    pub lights_visible_to_camera: bool,
}

impl StudioScene {
    #[must_use]
    pub fn effective_character_aabb(&self) -> Aabb {
        self.character_aabb.unwrap_or_else(|| self.bvh.bounds())
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TileRenderParams {
    pub full_width: u32,
    pub full_height: u32,
    pub tile_x: u32,
    pub tile_y: u32,
    pub tile_w: u32,
    pub tile_h: u32,
    pub halo_px: u32,
    pub spp: u32,
    pub min_spp: u32,
    pub variance_threshold: f64,
    pub max_depth: u32,
    pub sss_max_steps: u32,
    pub seed: u64,
    pub num_threads: usize,
    pub denoise: bool,
    pub sigma_color: f32,
    pub sigma_normal: f32,
    pub sigma_albedo: f32,
}

impl Default for TileRenderParams {
    fn default() -> Self {
        Self {
            full_width: 256,
            full_height: 256,
            tile_x: 0,
            tile_y: 0,
            tile_w: 256,
            tile_h: 256,
            halo_px: 16,
            spp: 32,
            min_spp: 8,
            variance_threshold: 0.0,
            max_depth: 6,
            sss_max_steps: 64,
            seed: 1,
            num_threads: 0,
            denoise: true,
            sigma_color: 0.35,
            sigma_normal: 0.25,
            sigma_albedo: 0.20,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TileOutput {
    pub tile_x: u32,
    pub tile_y: u32,
    pub tile_w: u32,
    pub tile_h: u32,
    pub radiance: Vec<[f32; 3]>,
    pub albedo: Vec<[f32; 3]>,
    pub normal: Vec<[f32; 3]>,
    pub sample_counts: Vec<u32>,
}

// ---------- Charlie microfiber sheen & clearcoat BSDF helpers ----------

#[inline]
fn charlie_d(roughness: f64, n_dot_h: f64) -> f64 {
    let r = roughness.clamp(0.05, 1.0);
    let inv_r = 1.0 / r;
    let cos2 = (n_dot_h * n_dot_h).clamp(0.0, 1.0);
    let sin2 = (1.0 - cos2).max(0.0);
    (2.0 + inv_r) * sin2.powf(0.5 * inv_r) / (2.0 * PI)
}

#[inline]
fn charlie_lambda(x: f64, r: f64) -> f64 {
    let a = [25.3245, 21.5473];
    let b = [3.32435, 3.82987];
    let c = [0.16801, 0.19823];
    let d = [-1.27393, -1.97760];
    let e = [-4.85967, -4.32054];
    let l = |v: f64, idx: usize| -> f64 {
        a[idx] / (1.0 + b[idx] * v.powf(c[idx])) + d[idx] * v + e[idx]
    };
    let alpha = r.clamp(0.05, 1.0);
    let interp = (1.0 - alpha) * (1.0 - alpha);
    let p_a = a[0] + interp * (a[1] - a[0]);
    let p_b = b[0] + interp * (b[1] - b[0]);
    let p_c = c[0] + interp * (c[1] - c[0]);
    let p_d = d[0] + interp * (d[1] - d[0]);
    let p_e = e[0] + interp * (e[1] - e[0]);
    let _ = l;
    let val = if x < 0.5 {
        (p_a / (1.0 + p_b * x.max(1e-6).powf(p_c)) + p_d * x + p_e).exp()
    } else {
        (2.0 * (p_a / (1.0 + p_b * 0.5_f64.powf(p_c)) + p_d * 0.5 + p_e)
            - (p_a / (1.0 + p_b * (1.0 - x).max(1e-6).powf(p_c)) + p_d * (1.0 - x) + p_e))
            .exp()
    };
    val.clamp(0.0, 1e4)
}

#[inline]
fn charlie_v(n_dot_v: f64, n_dot_l: f64, r: f64) -> f64 {
    let denom = 4.0 * (n_dot_l + n_dot_v - n_dot_l * n_dot_v).max(1e-4);
    let vis = 1.0 / (1.0 + charlie_lambda(n_dot_v.clamp(1e-4, 1.0), r) + charlie_lambda(n_dot_l.clamp(1e-4, 1.0), r));
    (vis / denom).min(10.0)
}

#[inline]
fn fresnel_dielectric_exact(cos_theta_i: f64, eta_i_over_t: f64) -> f64 {
    if !cos_theta_i.is_finite() || !eta_i_over_t.is_finite() || eta_i_over_t <= 0.0 {
        return 0.0;
    }
    let cos_i = cos_theta_i.clamp(0.0, 1.0);
    let sin2_t = eta_i_over_t * eta_i_over_t * (1.0 - cos_i * cos_i);
    if sin2_t >= 1.0 {
        return 1.0;
    }
    let cos_t = (1.0 - sin2_t).sqrt();
    let r_par = (cos_i - eta_i_over_t * cos_t) / (cos_i + eta_i_over_t * cos_t).max(1e-12);
    let r_perp = (eta_i_over_t * cos_i - cos_t) / (eta_i_over_t * cos_i + cos_t).max(1e-12);
    let f = 0.5 * (r_par * r_par + r_perp * r_perp);
    if f.is_finite() {
        f.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

#[inline]
fn refract_snell(wi: Vec3, n: Vec3, eta_i_over_t: f64) -> Option<Vec3> {
    let cos_i = wi.dot(n).clamp(0.0, 1.0);
    let sin2_t = eta_i_over_t * eta_i_over_t * (1.0 - cos_i * cos_i);
    if sin2_t >= 1.0 {
        return None;
    }
    let cos_t = (1.0 - sin2_t).sqrt();
    (n * (eta_i_over_t * cos_i - cos_t) - wi * eta_i_over_t).normalize_checked()
}

#[inline]
fn clamp_rgb_unit(c: Vec3) -> Vec3 {
    let ch = |v: f64| if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 };
    Vec3::new(ch(c.x), ch(c.y), ch(c.z))
}

#[inline]
fn clamp_transmission_prob(t: f64) -> f64 {
    if t.is_finite() {
        t.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

#[inline]
fn safe_ior(ior: f64) -> f64 {
    if ior.is_finite() { ior.max(1.0) } else { 1.0 }
}

/// Computes the physical Beer-Lambert absorption coefficient `sigma_a = -ln(T)` per unit
/// distance from a dielectric base transmittance color, consistent with `src/cpu_rt.rs`.
/// Non-finite channels are treated as unit transmittance (`sigma_a = 0.0`).
#[inline]
#[must_use]
pub fn dielectric_sigma_a_from_color(base_color: Vec3) -> Vec3 {
    let ch = |c: f64| {
        if c.is_finite() {
            (-c.clamp(1e-3, 1.0).ln()).max(0.0)
        } else {
            0.0
        }
    };
    Vec3::new(ch(base_color.x), ch(base_color.y), ch(base_color.z))
}

/// Evaluates physical Beer-Lambert medium transmittance `exp(-sigma_a * dist)` with safe
/// clamping for `sigma_a >= 0`, `dist >= 0`, and finite RGB bounds in `[0.0, 1.0]`.
#[inline]
#[must_use]
pub fn beer_lambert_transmittance(sigma_a: Vec3, dist: f64) -> Vec3 {
    let d = if dist.is_finite() {
        dist.clamp(0.0, 1e4)
    } else {
        0.0
    };
    let ch = |s: f64| {
        if s.is_nan() {
            return 1.0;
        }
        if s.is_infinite() {
            return if s.is_sign_positive() && d > 0.0 {
                0.0
            } else {
                1.0
            };
        }
        let t = (-s.max(0.0) * d).exp();
        if t.is_finite() {
            t.clamp(0.0, 1.0)
        } else {
            0.0
        }
    };
    Vec3::new(ch(sigma_a.x), ch(sigma_a.y), ch(sigma_a.z))
}

#[derive(Clone, Copy)]
struct MediumEntry {
    mat_id: u32,
    sigma_a: Vec3,
    dist: f64,
}

/// Fixed-capacity stack tracking entered solid dielectric media so Beer-Lambert absorption
/// is only applied after a matching front-face entry (never on unmatched back-face hits).
struct MediumStack {
    entries: [MediumEntry; 4],
    len: usize,
}

impl MediumStack {
    #[inline]
    fn new() -> Self {
        Self {
            entries: [MediumEntry {
                mat_id: 0,
                sigma_a: Vec3::ZERO,
                dist: 0.0,
            }; 4],
            len: 0,
        }
    }

    #[inline]
    fn push(&mut self, mat_id: u32, sigma_a: Vec3) {
        if let Some(slot) = self.entries[..self.len]
            .iter_mut()
            .find(|e| e.mat_id == mat_id)
        {
            slot.sigma_a = sigma_a;
            return;
        }
        if self.len < self.entries.len() {
            self.entries[self.len] = MediumEntry {
                mat_id,
                sigma_a,
                dist: 0.0,
            };
            self.len += 1;
        }
    }

    #[inline]
    fn find(&self, mat_id: u32) -> Option<usize> {
        self.entries[..self.len]
            .iter()
            .rposition(|e| e.mat_id == mat_id)
    }

    #[inline]
    fn remove(&mut self, idx: usize) {
        for i in (idx + 1)..self.len {
            self.entries[i - 1] = self.entries[i];
        }
        self.len = self.len.saturating_sub(1);
    }

    #[inline]
    fn add_dist(&mut self, d: f64) {
        if self.len > 0 && d.is_finite() && d > 0.0 {
            self.entries[self.len - 1].dist += d;
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct EvalSurfaceParams {
    pub pbr: PbrMaterial,
    pub shading_normal: Vec3,
    pub sheen: f64,
    pub sheen_color: Vec3,
    pub sheen_roughness: f64,
    pub coat_weight: f64,
    pub coat_roughness: f64,
    pub coat_ior: f64,
    pub sss_weight: f64,
}

#[inline]
fn resolve_surface(scene: &StudioScene, mat: &RichMaterial, hit: &RichHit) -> EvalSurfaceParams {
    let u = hit.uv[0];
    let v = hit.uv[1];

    let base_color = if let Some(tid) = mat.albedo_tex {
        let tex_rgb = scene.textures[tid].sample_rgb_f64(u, v);
        tex_rgb.hadamard(mat.base.base_color)
    } else {
        mat.base.base_color
    };
    let roughness = if let Some(tid) = mat.roughness_tex {
        (f64::from(scene.textures[tid].sample_scalar(u, v)) * mat.base.roughness).clamp(0.02, 1.0)
    } else {
        mat.base.roughness
    };
    let sss_weight = if let Some(tid) = mat.sss_tex {
        (f64::from(scene.textures[tid].sample_scalar(u, v)) * mat.sss_weight).clamp(0.0, 1.0)
    } else {
        mat.sss_weight
    };
    let shading_normal = if let Some(tid) = mat.normal_tex {
        let s = scene.textures[tid].sample_bilinear(u, v, scene.textures[tid].default_wrap);
        let mn = decode_tangent_normal(s);
        let tangent = if hit.front_face {
            hit.tangent
        } else {
            [-hit.tangent[0], -hit.tangent[1], -hit.tangent[2], hit.tangent[3]]
        };
        perturb_normal_tangent_space(hit.shading_normal, tangent, mn, mat.normal_strength)
    } else {
        hit.shading_normal
    };

    let pbr = PbrMaterial {
        base_color: clamp_rgb_unit(base_color),
        metallic: mat.base.metallic,
        roughness,
        specular_weight: mat.base.specular_weight,
        emission: mat.base.emission,
    };

    EvalSurfaceParams {
        pbr,
        shading_normal,
        sheen: mat.sheen,
        sheen_color: mat.sheen_color,
        sheen_roughness: mat.sheen_roughness,
        coat_weight: mat.coat_weight,
        coat_roughness: mat.coat_roughness,
        coat_ior: mat.coat_ior,
        sss_weight,
    }
}

/// Evaluates `RichMaterial` BRDF (PBR + Charlie sheen + dielectric clearcoat) in world space.
#[must_use]
pub fn eval_rich_brdf(surf: &EvalSurfaceParams, wo: Vec3, wi: Vec3) -> Vec3 {
    let (t, b) = onb_frisvad(surf.shading_normal);
    let wo_l = Vec3::new(wo.dot(t), wo.dot(b), wo.dot(surf.shading_normal));
    let wi_l = Vec3::new(wi.dot(t), wi.dot(b), wi.dot(surf.shading_normal));
    eval_rich_brdf_local(surf, wo_l, wi_l)
}

#[inline]
fn eval_rich_brdf_local(surf: &EvalSurfaceParams, wo_l: Vec3, wi_l: Vec3) -> Vec3 {
    if wo_l.z <= 1e-9 || wi_l.z <= 1e-9 {
        return Vec3::ZERO;
    }

    let mut base = eval_bsdf_local(&surf.pbr, wo_l, wi_l);
    let need_h = surf.sheen > 0.0 || surf.coat_weight > 0.0;
    let h_opt = if need_h {
        (wo_l + wi_l).normalize_checked()
    } else {
        None
    };

    if surf.sheen > 0.0
        && let Some(h) = h_opt
    {
        let n_dot_h = h.z.max(0.0);
        let d = charlie_d(surf.sheen_roughness, n_dot_h);
        let v = charlie_v(wo_l.z, wi_l.z, surf.sheen_roughness);
        let sheen_f = surf.sheen_color * (surf.sheen * d * v);
        // Energy-conserving base attenuation for sheen
        let atten = (1.0 - 0.5 * surf.sheen * surf.sheen_color.max_component()).clamp(0.1, 1.0);
        base = base * atten + sheen_f;
    }

    if surf.coat_weight > 0.0
        && let Some(h) = h_opt
    {
        let n_dot_h = h.z.max(0.0);
        let v_dot_h = wo_l.dot(h).max(0.0);
        let f0_c = ((surf.coat_ior - 1.0) / (surf.coat_ior + 1.0)).powi(2);
        let fc = f_schlick(v_dot_h, Vec3::splat(f0_c)).x;
        let alpha_c = surf.coat_roughness.clamp(0.02, 1.0).powi(2);
        let dc = d_ggx(n_dot_h, alpha_c);
        let vc = v_smith_ggx_correlated(wo_l.z, wi_l.z, alpha_c);
        let coat_spec = Vec3::splat(surf.coat_weight * fc * dc * vc);
        base = base * (1.0 - surf.coat_weight * fc) + coat_spec;
    }

    base
}

#[inline]
#[must_use]
fn pdf_rich_brdf_local(surf: &EvalSurfaceParams, wo_l: Vec3, wi_l: Vec3) -> f64 {
    let p_base = pdf_bsdf_local(&surf.pbr, wo_l, wi_l);
    if surf.coat_weight <= 0.0 {
        return p_base;
    }
    let p_coat_mix = (0.5 * surf.coat_weight).clamp(0.0, 0.5);
    if wo_l.z <= 1e-9 || wi_l.z <= 1e-9 {
        return 0.0;
    }
    let pdf_coat = if let Some(h) = (wo_l + wi_l).normalize_checked() {
        let v_dot_h = wo_l.dot(h);
        if v_dot_h > 1e-12 {
            let alpha_c = surf.coat_roughness.clamp(0.02, 1.0).powi(2);
            d_ggx(h.z.max(0.0), alpha_c) * h.z.max(0.0) / (4.0 * v_dot_h)
        } else {
            0.0
        }
    } else {
        0.0
    };
    (1.0 - p_coat_mix) * p_base + p_coat_mix * pdf_coat
}

#[must_use]
fn pdf_rich_brdf(surf: &EvalSurfaceParams, wo: Vec3, wi: Vec3) -> f64 {
    let (t, b) = onb_frisvad(surf.shading_normal);
    let wo_l = Vec3::new(wo.dot(t), wo.dot(b), wo.dot(surf.shading_normal));
    let wi_l = Vec3::new(wi.dot(t), wi.dot(b), wi.dot(surf.shading_normal));
    pdf_rich_brdf_local(surf, wo_l, wi_l)
}

#[inline]
#[must_use]
fn eval_and_pdf_rich_brdf(surf: &EvalSurfaceParams, wo: Vec3, wi: Vec3) -> (Vec3, f64) {
    let (t, b) = onb_frisvad(surf.shading_normal);
    let wo_l = Vec3::new(wo.dot(t), wo.dot(b), wo.dot(surf.shading_normal));
    let wi_l = Vec3::new(wi.dot(t), wi.dot(b), wi.dot(surf.shading_normal));
    (
        eval_rich_brdf_local(surf, wo_l, wi_l),
        pdf_rich_brdf_local(surf, wo_l, wi_l),
    )
}

/// Evaluates shadow transmittance along a ray toward a light, allowing dielectric
/// transmissive surfaces (e.g. `EyeCornea`) and cutout alpha to pass light cleanly.
fn trace_shadow_transmittance(
    scene: &StudioScene,
    all_opaque: bool,
    mut origin: Vec3,
    dir: Vec3,
    mut remaining_dist: f64,
    mut exclude_hair_seg: Option<u32>,
) -> Vec3 {
    if all_opaque {
        let Some(ray) = Ray::new(origin, dir, 1e-5, remaining_dist) else {
            return Vec3::ZERO;
        };
        return if scene.bvh.any_hit_opaque(&ray) {
            Vec3::ZERO
        } else {
            Vec3::ONE
        };
    }
    let mut trans = Vec3::ONE;
    let mut med_stack = MediumStack::new();
    for _ in 0..8 {
        let Some(ray) = Ray::new(origin, dir, 1e-5, remaining_dist) else {
            break;
        };
        let Some(hit) = scene.bvh.intersect_excluding_hair(&ray, exclude_hair_seg) else {
            return trans;
        };
        med_stack.add_dist(hit.t);
        exclude_hair_seg = None;
        let mat = &scene.materials[hit.material_id as usize];
        if let RichHitKind::Hair { seg_idx, .. } = hit.kind {
            let hp = mat.hair_params.unwrap_or_default();
            let sigma_a = sigma_a_from_melanin(hp.melanin, hp.pheomelanin);
            // Forward TT fiber transmittance across a single strand diameter (~0.55 * (1-F)^2 * exp(-2*sigma_a))
            let fiber_t = Vec3::new(
                (-2.0 * sigma_a.x).exp(),
                (-2.0 * sigma_a.y).exp(),
                (-2.0 * sigma_a.z).exp(),
            ) * 0.55;
            trans = trans.hadamard(fiber_t);
            if trans.max_component() <= 1e-3 {
                return Vec3::ZERO;
            }
            exclude_hair_seg = Some(seg_idx);
            origin = hit.pos + dir * 2e-5;
            med_stack.add_dist(2e-5);
            remaining_dist = (remaining_dist - hit.t - 2e-5).max(0.0);
            if remaining_dist <= 1e-5 {
                return trans;
            }
            continue;
        }
        if let Some(tid) = mat.alpha_tex {
            let a = f64::from(scene.textures[tid].sample_alpha(hit.uv[0], hit.uv[1]));
            if a < mat.alpha_cutoff {
                origin = hit.pos + dir * 2e-5;
                med_stack.add_dist(2e-5);
                remaining_dist = (remaining_dist - hit.t - 2e-5).max(0.0);
                if remaining_dist <= 1e-5 {
                    return trans;
                }
                continue;
            }
        }
        let trans_prob = clamp_transmission_prob(mat.transmission);
        if trans_prob > 0.0 {
            let cos_i = hit.geom_normal.dot(-dir).abs();
            let ior = safe_ior(mat.ior);
            let eta = if hit.front_face { 1.0 / ior } else { ior };
            let f_r = fresnel_dielectric_exact(cos_i, eta);
            let fresnel_trans = (1.0 - f_r).clamp(0.0, 1.0);
            // Solid dielectrics match cpu_rt.rs: only Fresnel on entry, and Beer-Lambert
            // absorption on exit when there was a matching entry into this material.
            let step_trans = if hit.front_face {
                let raw_tint = if let Some(tid) = mat.albedo_tex {
                    scene.textures[tid]
                        .sample_rgb_f64(hit.uv[0], hit.uv[1])
                        .hadamard(mat.base.base_color)
                } else {
                    mat.base.base_color
                };
                let sigma_a = dielectric_sigma_a_from_color(clamp_rgb_unit(raw_tint));
                med_stack.push(hit.material_id, sigma_a);
                Vec3::ONE
            } else if let Some(idx) = med_stack.find(hit.material_id) {
                let entry = med_stack.entries[idx];
                let atten = beer_lambert_transmittance(entry.sigma_a, entry.dist);
                med_stack.remove(idx);
                atten
            } else {
                Vec3::ONE
            };
            let weight = (trans_prob * fresnel_trans).clamp(0.0, 1.0);
            trans = clamp_rgb_unit(trans.hadamard(step_trans) * weight);
            if !trans.is_finite() || trans.max_component() <= 1e-4 {
                return Vec3::ZERO;
            }
            origin = hit.pos + dir * 2e-5;
            med_stack.add_dist(2e-5);
            remaining_dist = (remaining_dist - hit.t - 2e-5).max(0.0);
            if remaining_dist <= 1e-5 {
                return trans;
            }
            continue;
        }
        return Vec3::ZERO;
    }
    Vec3::ZERO
}

#[derive(Clone, Copy)]
struct StudioCameraBasis {
    eye: Vec3,
    forward: Vec3,
    right: Vec3,
    up: Vec3,
    half_w: f64,
    half_h: f64,
    w: f64,
    h: f64,
}

impl StudioCameraBasis {
    fn new(cam: &Camera, w: u32, h: u32) -> Self {
        let forward = (cam.look_at - cam.eye)
            .normalize_checked()
            .unwrap_or(Vec3::new(0.0, 0.0, -1.0));
        let right = forward
            .cross(cam.up)
            .normalize_checked()
            .unwrap_or(Vec3::new(1.0, 0.0, 0.0));
        let up = right.cross(forward);
        let aspect = f64::from(w) / f64::from(h);
        let half_h = (cam.fov_y_deg.to_radians() * 0.5).tan();
        let half_w = aspect * half_h;
        Self {
            eye: cam.eye,
            forward,
            right,
            up,
            half_w,
            half_h,
            w: f64::from(w),
            h: f64::from(h),
        }
    }

    #[inline(always)]
    fn ray(&self, x: u32, y: u32, jx: f64, jy: f64) -> (Ray, f64) {
        let screen_y_norm = (f64::from(y) + jy) / self.h;
        let ndc_x = ((f64::from(x) + jx) / self.w) * 2.0 - 1.0;
        let ndc_y = 1.0 - screen_y_norm * 2.0;
        let dir = (self.forward
            + self.right * (ndc_x * self.half_w)
            + self.up * (ndc_y * self.half_h))
            .normalize_checked()
            .unwrap_or(self.forward);
        (
            Ray {
                origin: self.eye,
                dir,
                t_min: 1e-5,
                t_max: 1e9,
            },
            screen_y_norm,
        )
    }
}

#[derive(Clone, Copy)]
struct StudioRenderCtx {
    cam: StudioCameraBasis,
    char_aabb: Aabb,
    all_opaque: bool,
}

impl StudioRenderCtx {
    fn new(scene: &StudioScene, full_width: u32, full_height: u32) -> Self {
        let all_opaque = scene.bvh.hair_segments().is_empty()
            && scene
                .materials
                .iter()
                .all(|m| m.alpha_tex.is_none() && clamp_transmission_prob(m.transmission) == 0.0);
        Self {
            cam: StudioCameraBasis::new(&scene.camera, full_width, full_height),
            char_aabb: scene.effective_character_aabb(),
            all_opaque,
        }
    }
}

fn intersect_lights(lights: &[AreaLightQuad], ray: &Ray, t_max: f64) -> Option<(usize, f64, Vec3, Vec3)> {
    let mut best_t = t_max;
    let mut best = None;
    for (idx, light) in lights.iter().enumerate() {
        if let Some((t, p, n)) = light.intersect(ray, best_t) {
            best_t = t;
            best = Some((idx, t, p, n));
        }
    }
    best
}

fn trace_studio_path(
    scene: &StudioScene,
    ctx: &StudioRenderCtx,
    mut ray: Ray,
    screen_y_norm: f64,
    params: &TileRenderParams,
    rng: &mut Rng,
    env_map: Option<&EnvironmentMap>,
) -> (Vec3, Vec3, Vec3) {
    let char_aabb = ctx.char_aabb;
    let inv_dir0 = Vec3::new(1.0 / ray.dir.x, 1.0 / ray.dir.y, 1.0 / ray.dir.z);
    let hits_char_aabb = char_aabb.hit(ray.origin, inv_dir0, ray.t_min, ray.t_max).is_some();

    if !hits_char_aabb {
        if scene.lights_visible_to_camera
            && let Some((l_idx, _, _, _)) = intersect_lights(&scene.lights, &ray, ray.t_max)
        {
            return (scene.lights[l_idx].emission, Vec3::ZERO, Vec3::ZERO);
        }
        let bg = if let Some(dome) = env_map {
            dome.eval(ray.dir)
        } else {
            scene.backdrop.eval_primary(screen_y_norm)
        };
        return (bg, Vec3::ZERO, Vec3::ZERO);
    }

    let mut accum = Vec3::ZERO;
    let mut throughput = Vec3::ONE;
    let mut primary_albedo = Vec3::ZERO;
    let mut primary_normal = Vec3::ZERO;
    let mut recorded_primary = false;
    let mut prev_bsdf_pdf = 0.0_f64;
    let mut prev_specular_delta = false;
    let mut exclude_hair_seg: Option<u32> = None;
    let mut surface_depth = 0_u32;
    let mut hair_bounces = 0_u32;
    let mut med_stack = MediumStack::new();

    for depth in 0..(params.max_depth.saturating_add(6)) {
        let bvh_hit = scene.bvh.intersect_excluding_hair(&ray, exclude_hair_seg);
        exclude_hair_seg = None;
        let t_geom = bvh_hit.as_ref().map_or(ray.t_max, |h| h.t);
        let light_hit = if depth > 0 || scene.lights_visible_to_camera {
            intersect_lights(&scene.lights, &ray, t_geom)
        } else {
            None
        };

        if let Some((l_idx, _lt, l_pos, l_norm)) = light_hit {
            let light = &scene.lights[l_idx];
            if depth == 0 || prev_specular_delta || scene.lights.is_empty() {
                accum += throughput.hadamard(light.emission);
            } else {
                let dist2 = (l_pos - ray.origin).length_sq();
                let cos_l = l_norm.dot(-ray.dir).abs().max(1e-9);
                let pdf_light = dist2 / (cos_l * light.area * (scene.lights.len() as f64));
                let w_mis = power_heuristic(prev_bsdf_pdf, pdf_light);
                accum += throughput.hadamard(light.emission) * w_mis;
            }
            break;
        }

        let Some(hit) = bvh_hit else {
            let env = if let Some(dome) = env_map {
                let rad = dome.eval(ray.dir);
                if depth == 0 || prev_specular_delta {
                    rad
                } else {
                    let pdf_env = dome.pdf(ray.dir);
                    let w_mis = power_heuristic(prev_bsdf_pdf, pdf_env);
                    rad * w_mis
                }
            } else if depth == 0 {
                scene.backdrop.eval_primary(screen_y_norm)
            } else {
                scene.backdrop.eval_env(ray.dir)
            };
            accum += throughput.hadamard(env);
            break;
        };

        let mat = &scene.materials[hit.material_id as usize];
        med_stack.add_dist(hit.t);

        // Cutout alpha test (e.g. eyelash cards)
        if let Some(tid) = mat.alpha_tex {
            let alpha = f64::from(scene.textures[tid].sample_alpha(hit.uv[0], hit.uv[1]));
            if alpha < mat.alpha_cutoff && rng.next_f64() > alpha {
                ray = Ray {
                    origin: hit.pos + ray.dir * 2e-5,
                    dir: ray.dir,
                    t_min: 1e-5,
                    t_max: 1e9,
                };
                med_stack.add_dist(2e-5);
                continue;
            }
        }

        let wo = -ray.dir;

        // Hair strand segment branch
        if let RichHitKind::Hair { seg_idx, .. } = hit.kind {
            let hp = mat.hair_params.unwrap_or_default();
            if !recorded_primary {
                primary_albedo = Vec3::new(0.75, 0.65, 0.52);
                primary_normal = hit.geom_normal;
                recorded_primary = true;
            }
            if mat.base.emission.max_component() > 0.0 {
                accum += throughput.hadamard(mat.base.emission);
                break;
            }
            // NEE on area lights for hair (excluding self seg_idx so TT transmission is never self-blocked)
            if !scene.lights.is_empty() {
                let n_lights = scene.lights.len();
                let l_idx = (rng.next_u64() as usize) % n_lights;
                let light = &scene.lights[l_idx];
                let (l_pos, l_norm) = light.sample_point(rng.next_f64(), rng.next_f64());
                let to_l = l_pos - hit.pos;
                let dist = to_l.length();
                if dist > 1e-6 {
                    let wi = to_l / dist;
                    let cos_l = l_norm.dot(-wi);
                    if cos_l > 1e-9 || (light.two_sided && cos_l.abs() > 1e-9) {
                        let shadow_trans = trace_shadow_transmittance(
                            scene,
                            ctx.all_opaque,
                            hit.pos + wi * 2e-5,
                            wi,
                            dist - 4e-5,
                            Some(seg_idx),
                        );
                        if shadow_trans.max_component() > 0.0 {
                            let pdf_light = (dist * dist)
                                / (cos_l.abs() * light.area * (n_lights as f64));
                            let pdf_bsdf = pdf_hair_bsdf(&hp, hit.hair_tangent, wo, wi);
                            let w_mis = power_heuristic(pdf_light, pdf_bsdf);
                            let s_val = eval_hair_bsdf(&hp, hit.hair_tangent, wo, wi);
                            let contrib = throughput
                                .hadamard(s_val)
                                .hadamard(shadow_trans)
                                .hadamard(light.emission)
                                * (w_mis / pdf_light);
                            if contrib.is_finite() {
                                accum += contrib;
                            }
                        }
                    }
                }
            }

            let Some(hs) = sample_hair_bsdf(
                &hp,
                hit.hair_tangent,
                wo,
                [
                    rng.next_f64(),
                    rng.next_f64(),
                    rng.next_f64(),
                    rng.next_f64(),
                    rng.next_f64(),
                ],
            ) else {
                break;
            };
            throughput = throughput.hadamard(hs.weight);
            prev_bsdf_pdf = hs.pdf;
            prev_specular_delta = false;
            if !throughput.is_finite() || throughput.max_component() <= 1e-6 {
                break;
            }
            if hair_bounces >= 6 && surface_depth >= params.max_depth {
                break;
            }
            hair_bounces += 1;
            if hair_bounces >= 5 {
                let p_surv = throughput.max_component().clamp(0.05, 0.95);
                if rng.next_f64() > p_surv {
                    break;
                }
                throughput /= p_surv;
            }
            exclude_hair_seg = Some(seg_idx);
            ray = Ray {
                origin: hit.pos + hs.wi_world * 3e-5,
                dir: hs.wi_world,
                t_min: 1e-5,
                t_max: 1e9,
            };
            med_stack.add_dist(3e-5);
            continue;
        }

        // Triangle surface branch
        if surface_depth >= params.max_depth {
            break;
        }
        surface_depth += 1;
        let surf = resolve_surface(scene, mat, &hit);
        if !recorded_primary {
            primary_albedo = surf.pbr.base_color;
            primary_normal = surf.shading_normal;
            recorded_primary = true;
        }

        if surf.pbr.emission.max_component() > 0.0 {
            accum += throughput.hadamard(surf.pbr.emission);
            break;
        }

        // Dielectric transmission / refraction branch (e.g. EyeCornea ior = 1.376)
        let trans_prob = clamp_transmission_prob(mat.transmission);
        if trans_prob > 0.0 && rng.next_f64() < trans_prob {
            let ior = safe_ior(mat.ior);
            let eta = if hit.front_face { 1.0 / ior } else { ior };
            let alpha_r = surf.pbr.effective_alpha();
            let h_vec = if alpha_r <= 0.03 {
                surf.shading_normal
            } else {
                local_to_world(sample_ggx_half(alpha_r, rng.next_f64(), rng.next_f64()), surf.shading_normal)
            };
            let cos_i = wo.dot(h_vec).clamp(0.0, 1.0);
            let f_r = fresnel_dielectric_exact(cos_i, eta);
            // Exact Fresnel importance sampling keeps every reflection/refraction sample
            // energy-conserving (weight 1.0) and avoids grazing/TIR fireflies.
            let p_reflect = f_r.clamp(0.0, 1.0);
            // Apply Beer-Lambert absorption only when exiting or reflecting inside a
            // solid dielectric that this path actually entered on a prior front-face hit.
            let med_idx = if hit.front_face {
                None
            } else {
                med_stack.find(hit.material_id)
            };
            let internal_atten = med_idx.map_or(Vec3::ONE, |idx| {
                let entry = med_stack.entries[idx];
                beer_lambert_transmittance(entry.sigma_a, entry.dist)
            });
            if rng.next_f64() < p_reflect {
                let wi = (h_vec * (2.0 * wo.dot(h_vec)) - wo)
                    .normalize_checked()
                    .unwrap_or(surf.shading_normal);
                if wi.dot(hit.geom_normal) <= 0.0 {
                    break;
                }
                throughput = throughput.hadamard(internal_atten);
                if let Some(idx) = med_idx {
                    med_stack.entries[idx].dist = 0.0;
                }
                prev_specular_delta = alpha_r <= 0.05;
                prev_bsdf_pdf = 1.0;
                ray = Ray {
                    origin: hit.pos + hit.geom_normal * 2e-5,
                    dir: wi,
                    t_min: 1e-5,
                    t_max: 1e9,
                };
                med_stack.add_dist(2e-5);
            } else if let Some(wt) = refract_snell(wo, h_vec, eta) {
                if wt.dot(hit.geom_normal) >= 0.0 {
                    break;
                }
                // Match cpu_rt.rs: no surface base_color multiply on entry for solid
                // dielectrics; volume attenuation happens via Beer-Lambert on exit.
                throughput = throughput.hadamard(internal_atten);
                if hit.front_face {
                    let sigma_a = dielectric_sigma_a_from_color(surf.pbr.base_color);
                    med_stack.push(hit.material_id, sigma_a);
                } else if let Some(idx) = med_idx {
                    med_stack.remove(idx);
                }
                prev_specular_delta = alpha_r <= 0.05;
                prev_bsdf_pdf = 1.0;
                ray = Ray {
                    origin: hit.pos - hit.geom_normal * 2e-5,
                    dir: wt,
                    t_min: 1e-5,
                    t_max: 1e9,
                };
                med_stack.add_dist(2e-5);
            } else {
                // Total internal reflection fallback
                let wi = (h_vec * (2.0 * wo.dot(h_vec)) - wo)
                    .normalize_checked()
                    .unwrap_or(surf.shading_normal);
                throughput = throughput.hadamard(internal_atten);
                if let Some(idx) = med_idx {
                    med_stack.entries[idx].dist = 0.0;
                }
                prev_specular_delta = true;
                ray = Ray {
                    origin: hit.pos + hit.geom_normal * 2e-5,
                    dir: wi,
                    t_min: 1e-5,
                    t_max: 1e9,
                };
                med_stack.add_dist(2e-5);
            }
            if !throughput.is_finite() || throughput.max_component() <= 1e-6 {
                break;
            }
            continue;
        }

        // Subsurface scattering branch (skin / lips, isolated by sss_group_id)
        if hit.sss_group_id > 0
            && surf.sss_weight > 0.0
            && mat.sss_radius_m.max_component() > 1e-5
            && hit.front_face
        {
            // Epidermal specular + clearcoat Fresnel reflection at entry point
            let f0_spec = Vec3::splat(((mat.ior - 1.0) / (mat.ior + 1.0)).powi(2));
            let n_dot_v = surf.shading_normal.dot(wo).clamp(0.0, 1.0);
            let f_entry = f_schlick(n_dot_v, f0_spec);

            // Direct NEE for specular + diffuse blend at entry
            if !scene.lights.is_empty() {
                let n_lights = scene.lights.len();
                let l_idx = (rng.next_u64() as usize) % n_lights;
                let light = &scene.lights[l_idx];
                let (l_pos, l_norm) = light.sample_point(rng.next_f64(), rng.next_f64());
                let to_l = l_pos - hit.pos;
                let dist = to_l.length();
                if dist > 1e-6 {
                    let wi = to_l / dist;
                    let cos_s = surf.shading_normal.dot(wi);
                    let cos_l = l_norm.dot(-wi);
                    if cos_s > 0.0 && (cos_l > 1e-9 || (light.two_sided && cos_l.abs() > 1e-9)) {
                        let shadow_trans = trace_shadow_transmittance(
                            scene,
                            ctx.all_opaque,
                            hit.pos + hit.geom_normal * 2e-5,
                            wi,
                            dist - 4e-5,
                            None,
                        );
                        if shadow_trans.max_component() > 0.0 {
                            let pdf_light = (dist * dist)
                                / (cos_l.abs() * light.area * (n_lights as f64));
                            let pdf_bsdf = pdf_rich_brdf(&surf, wo, wi);
                            let w_mis = power_heuristic(pdf_light, pdf_bsdf);
                            // Specular + non-SSS diffuse fraction at entry
                            let mut spec_only = surf;
                            spec_only.pbr.base_color = surf.pbr.base_color * (1.0 - surf.sss_weight);
                            let f = eval_rich_brdf(&spec_only, wo, wi);
                            let contrib = throughput
                                .hadamard(f)
                                .hadamard(shadow_trans)
                                .hadamard(light.emission)
                                * (cos_s * w_mis / pdf_light);
                            if contrib.is_finite() {
                                accum += contrib;
                            }
                        }
                    }
                }
            }

            // Decide whether path reflects off epidermis specular or transmits into SSS random walk
            let p_spec = (f_entry.max_component() * mat.base.specular_weight).clamp(0.05, 0.5);
            if rng.next_f64() < p_spec {
                let alpha_r = surf.pbr.effective_alpha();
                let h_local = sample_ggx_half(alpha_r, rng.next_f64(), rng.next_f64());
                let h_w = local_to_world(h_local, surf.shading_normal);
                let wi = (h_w * (2.0 * wo.dot(h_w)) - wo)
                    .normalize_checked()
                    .unwrap_or(surf.shading_normal);
                if wi.dot(hit.geom_normal) <= 0.0 {
                    break;
                }
                let pdf_s = pdf_rich_brdf(&surf, wo, wi).max(1e-6);
                let mut spec_only = surf;
                spec_only.pbr.base_color = Vec3::ZERO;
                let f = eval_rich_brdf(&spec_only, wo, wi);
                throughput = throughput.hadamard(f) * (surf.shading_normal.dot(wi).max(0.0) / (p_spec * pdf_s));
                prev_bsdf_pdf = pdf_s;
                prev_specular_delta = false;
                ray = Ray {
                    origin: hit.pos + hit.geom_normal * 2e-5,
                    dir: wi,
                    t_min: 1e-5,
                    t_max: 1e9,
                };
                continue;
            }

            // Random-walk SSS inside isolated `sss_group_id`
            let sss_prob = (1.0 - p_spec).max(1e-4);
            let diffuse_trans = (Vec3::ONE - f_entry).max(Vec3::ZERO);
            if rng.next_f64() < surf.sss_weight {
                let sss_exit = random_walk_sss(
                    scene.bvh.as_ref_or_self(),
                    &hit,
                    &SssParams {
                        albedo: surf.pbr.base_color,
                        radius_m: mat.sss_radius_m,
                        sss_group_id: hit.sss_group_id,
                        max_steps: params.sss_max_steps,
                    },
                    rng,
                );
                let exit_tp = throughput
                    .hadamard(diffuse_trans)
                    .hadamard(sss_exit.throughput)
                    / sss_prob;
                if !exit_tp.is_finite() || exit_tp.max_component() <= 1e-6 {
                    break;
                }

                // Direct NEE at SSS exit point
                if !scene.lights.is_empty() {
                    let n_lights = scene.lights.len();
                    let l_idx = (rng.next_u64() as usize) % n_lights;
                    let light = &scene.lights[l_idx];
                    let (l_pos, l_norm) = light.sample_point(rng.next_f64(), rng.next_f64());
                    let to_l = l_pos - sss_exit.pos;
                    let dist = to_l.length();
                    if dist > 1e-6 {
                        let wi = to_l / dist;
                        let cos_s = sss_exit.normal.dot(wi);
                        let cos_l = l_norm.dot(-wi);
                        if cos_s > 0.0 && (cos_l > 1e-9 || (light.two_sided && cos_l.abs() > 1e-9)) {
                            let shadow_trans = trace_shadow_transmittance(
                                scene,
                                ctx.all_opaque,
                                sss_exit.pos + sss_exit.geom_normal * 2e-5,
                                wi,
                                dist - 4e-5,
                                None,
                            );
                            if shadow_trans.max_component() > 0.0 {
                                let pdf_light = (dist * dist)
                                    / (cos_l.abs() * light.area * (n_lights as f64));
                                let pdf_diff = cos_s / PI;
                                let w_mis = power_heuristic(pdf_light, pdf_diff);
                                let contrib = exit_tp
                                    .hadamard(shadow_trans)
                                    .hadamard(light.emission)
                                    * (cos_s * w_mis / (PI * pdf_light));
                                if contrib.is_finite() {
                                    accum += contrib;
                                }
                            }
                        }
                    }
                }

                // Indirect continuation from SSS exit
                let local_wi = sample_cosine_hemisphere(rng.next_f64(), rng.next_f64());
                let wi = local_to_world(local_wi, sss_exit.normal);
                if wi.dot(sss_exit.geom_normal) <= 0.0 {
                    break;
                }
                throughput = exit_tp;
                prev_bsdf_pdf = local_wi.z / PI;
                prev_specular_delta = false;
                ray = Ray {
                    origin: sss_exit.pos + sss_exit.geom_normal * 2e-5,
                    dir: wi,
                    t_min: 1e-5,
                    t_max: 1e9,
                };
                continue;
            } else {
                // Non-SSS diffuse continuation (when sss_weight < 1.0)
                let local_wi = sample_cosine_hemisphere(rng.next_f64(), rng.next_f64());
                let wi = local_to_world(local_wi, surf.shading_normal);
                if wi.dot(hit.geom_normal) <= 0.0 {
                    break;
                }
                throughput = throughput.hadamard(diffuse_trans).hadamard(surf.pbr.base_color) / sss_prob;
                prev_bsdf_pdf = local_wi.z / PI;
                prev_specular_delta = false;
                if !throughput.is_finite() || throughput.max_component() <= 1e-6 {
                    break;
                }
                ray = Ray {
                    origin: hit.pos + hit.geom_normal * 2e-5,
                    dir: wi,
                    t_min: 1e-5,
                    t_max: 1e9,
                };
                continue;
            }
        }

        // Standard opaque PBR + Charlie sheen + Clearcoat NEE
        if !scene.lights.is_empty() {
            let n_lights = scene.lights.len();
            let l_idx = (rng.next_u64() as usize) % n_lights;
            let light = &scene.lights[l_idx];
            let (l_pos, l_norm) = light.sample_point(rng.next_f64(), rng.next_f64());
            let to_l = l_pos - hit.pos;
            let dist = to_l.length();
            if dist > 1e-6 {
                let wi = to_l / dist;
                let cos_s = surf.shading_normal.dot(wi);
                let cos_l = l_norm.dot(-wi);
                if cos_s > 0.0 && (cos_l > 1e-9 || (light.two_sided && cos_l.abs() > 1e-9)) {
                    let shadow_trans = trace_shadow_transmittance(
                        scene,
                        ctx.all_opaque,
                        hit.pos + hit.geom_normal * 2e-5,
                        wi,
                        dist - 4e-5,
                        None,
                    );
                    if shadow_trans.max_component() > 0.0 {
                        let pdf_light = (dist * dist)
                            / (cos_l.abs() * light.area * (n_lights as f64));
                        let (f, pdf_bsdf) = eval_and_pdf_rich_brdf(&surf, wo, wi);
                        let w_mis = power_heuristic(pdf_light, pdf_bsdf);
                        let contrib = throughput
                            .hadamard(f)
                            .hadamard(shadow_trans)
                            .hadamard(light.emission)
                            * (cos_s * w_mis / pdf_light);
                        if contrib.is_finite() {
                            accum += contrib;
                        }
                    }
                }
            }
        }

        // Importance-sampled Environment HDRI / Dome Light NEE + MIS
        if let Some(dome) = env_map {
            let es = dome.sample(rng.next_f64(), rng.next_f64());
            let cos_s = surf.shading_normal.dot(es.dir);
            if es.pdf > 1e-12 && cos_s > 0.0 && es.dir.dot(hit.geom_normal) > 0.0 {
                let shadow_trans = trace_shadow_transmittance(
                    scene,
                    ctx.all_opaque,
                    hit.pos + hit.geom_normal * 2e-5,
                    es.dir,
                    1e9,
                    None,
                );
                if shadow_trans.max_component() > 0.0 {
                    let (f, pdf_bsdf) = eval_and_pdf_rich_brdf(&surf, wo, es.dir);
                    let w_mis = power_heuristic(es.pdf, pdf_bsdf);
                    let contrib = throughput
                        .hadamard(f)
                        .hadamard(shadow_trans)
                        .hadamard(es.radiance)
                        * (cos_s * w_mis / es.pdf);
                    if contrib.is_finite() {
                        accum += contrib;
                    }
                }
            }
        }

        // Sample next direction from mixture of base PBR and clearcoat
        let p_coat_mix = (0.5 * surf.coat_weight).clamp(0.0, 0.5);
        let wi_world = if p_coat_mix > 0.0 && rng.next_f64() < p_coat_mix {
            let alpha_c = surf.coat_roughness.clamp(0.02, 1.0).powi(2);
            let h_c = local_to_world(
                sample_ggx_half(alpha_c, rng.next_f64(), rng.next_f64()),
                surf.shading_normal,
            );
            (h_c * (2.0 * wo.dot(h_c)) - wo).normalize_checked()
        } else {
            sample_bsdf(
                &surf.pbr,
                surf.shading_normal,
                wo,
                rng.next_f64(),
                rng.next_f64(),
                rng.next_f64(),
            )
            .map(|s| s.wi_world)
        };

        let Some(wi) = wi_world else {
            break;
        };
        let cos_i = surf.shading_normal.dot(wi);
        if cos_i <= 1e-9 || wi.dot(hit.geom_normal) <= 0.0 {
            break;
        }
        let (f, pdf) = eval_and_pdf_rich_brdf(&surf, wo, wi);
        if pdf <= 1e-12 || !pdf.is_finite() {
            break;
        }
        let weight = f * (cos_i / pdf);
        throughput = throughput.hadamard(weight);
        prev_bsdf_pdf = pdf;
        prev_specular_delta = false;
        if !throughput.is_finite() || throughput.max_component() <= 1e-6 {
            break;
        }
        if depth >= 3 {
            let p_surv = throughput.max_component().clamp(0.05, 0.95);
            if rng.next_f64() > p_surv {
                break;
            }
            throughput /= p_surv;
        }
        ray = Ray {
            origin: hit.pos + hit.geom_normal * 2e-5,
            dir: wi,
            t_min: 1e-5,
            t_max: 1e9,
        };
    }

    (accum, primary_albedo, primary_normal)
}

trait BvhBorrow {
    fn as_ref_or_self(&self) -> &StudioBvh;
}
impl BvhBorrow for StudioBvh {
    #[inline]
    fn as_ref_or_self(&self) -> &StudioBvh {
        self
    }
}

const KERNEL_F32: [f32; 5] = [1.0 / 16.0, 1.0 / 4.0, 3.0 / 8.0, 1.0 / 4.0, 1.0 / 16.0];

/// 3-pass (`step = 1, 2, 4`) joint-bilateral à-trous denoiser operating in `f32`
/// on a padded tile buffer (e.g., `256x256` interior + `16 px` halo).
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn denoise_atrous_f32(
    width: usize,
    height: usize,
    radiance: &[[f32; 3]],
    albedo: &[[f32; 3]],
    normal: &[[f32; 3]],
    sigma_color: f32,
    sigma_normal: f32,
    sigma_albedo: f32,
) -> Vec<[f32; 3]> {
    if width == 0 || height == 0 {
        return radiance.to_vec();
    }
    let mut cur = radiance.to_vec();
    let mut next = vec![[0.0_f32; 3]; cur.len()];
    let inv_sc2 = 1.0_f32 / (sigma_color * sigma_color).max(1e-8);
    let inv_sn2 = 1.0_f32 / (sigma_normal * sigma_normal).max(1e-8);
    let inv_sa2 = 1.0_f32 / (sigma_albedo * sigma_albedo).max(1e-8);

    threads::Pool::shared().run(|| {
        for pass in 0..3 {
            let step = 1_isize << pass;
            let phi_c = inv_sc2 / ((1_u32 << pass) as f32);
            let cur_ref: &[[f32; 3]] = &cur;
            next.par_chunks_mut(width).enumerate().for_each(|(y, out_row)| {
                let mut sy_idx = [0_usize; 5];
                for (ky, slot) in sy_idx.iter_mut().enumerate() {
                    let dy = (ky as isize - 2) * step;
                    *slot = ((y as isize) + dy).clamp(0, (height as isize) - 1) as usize * width;
                }
                let row_off = y * width;
                for (x, out_px) in out_row.iter_mut().enumerate() {
                    let idx = row_off + x;
                    let c0 = cur_ref[idx];
                    let n0 = normal[idx];
                    let a0 = albedo[idx];
                    let mut sum = [0.0_f32; 3];
                    let mut wsum = 0.0_f32;

                    let mut sx_idx = [0_usize; 5];
                    for (kx, slot) in sx_idx.iter_mut().enumerate() {
                        let dx = (kx as isize - 2) * step;
                        *slot = ((x as isize) + dx).clamp(0, (width as isize) - 1) as usize;
                    }

                    for (ky, &wy) in KERNEL_F32.iter().enumerate() {
                        let sy_off = sy_idx[ky];
                        for (kx, &wx) in KERNEL_F32.iter().enumerate() {
                            let sidx = sy_off + sx_idx[kx];
                            let cs = cur_ref[sidx];
                            let ns = normal[sidx];
                            let as_ = albedo[sidx];
                            let dc0 = cs[0] - c0[0];
                            let dc1 = cs[1] - c0[1];
                            let dc2 = cs[2] - c0[2];
                            let dc2_sum = dc0 * dc0 + dc1 * dc1 + dc2 * dc2;
                            let dn0 = ns[0] - n0[0];
                            let dn1 = ns[1] - n0[1];
                            let dn2 = ns[2] - n0[2];
                            let dn2_sum = dn0 * dn0 + dn1 * dn1 + dn2 * dn2;
                            let da0 = as_[0] - a0[0];
                            let da1 = as_[1] - a0[1];
                            let da2 = as_[2] - a0[2];
                            let da2_sum = da0 * da0 + da1 * da1 + da2 * da2;

                            let expo = -(dc2_sum * phi_c + dn2_sum * inv_sn2 + da2_sum * inv_sa2);
                            let weight = (wx * wy) * expo.exp();
                            sum[0] += cs[0] * weight;
                            sum[1] += cs[1] * weight;
                            sum[2] += cs[2] * weight;
                            wsum += weight;
                        }
                    }
                    *out_px = if wsum > 1e-12 {
                        let inv = 1.0 / wsum;
                        [sum[0] * inv, sum[1] * inv, sum[2] * inv]
                    } else {
                        c0
                    };
                }
            });
            std::mem::swap(&mut cur, &mut next);
        }
    });
    cur
}

fn render_pixel_global(
    scene: &StudioScene,
    ctx: &StudioRenderCtx,
    params: &TileRenderParams,
    gx: u32,
    gy: u32,
    lens: Option<&ThinLensCamera>,
    env_map: Option<&EnvironmentMap>,
) -> ([f32; 3], [f32; 3], [f32; 3], u32) {
    let max_spp = params.spp.max(1);
    let min_spp = params.min_spp.clamp(1, max_spp);
    let mut sum_rad = Vec3::ZERO;
    let mut sum_alb = Vec3::ZERO;
    let mut sum_nrm = Vec3::ZERO;
    let mut m2_lum = 0.0_f64;
    let mut mean_lum = 0.0_f64;
    let mut used = 0_u32;

    for s in 0..max_spp {
        let mut rng = Rng::from_seed(seed_for_pixel(params.seed, gx, gy, s));
        let (ray, sy_norm) = if let Some(cam) = lens {
            let jx = rng.next_f64();
            let jy = rng.next_f64();
            let sy = (f64::from(gy) + jy) / f64::from(params.full_height.max(1));
            let lu1 = rng.next_f64();
            let lu2 = rng.next_f64();
            (
                cam.generate_ray(gx, gy, params.full_width, params.full_height, jx, jy, lu1, lu2),
                sy,
            )
        } else {
            let jx = rng.next_f64();
            let jy = rng.next_f64();
            ctx.cam.ray(gx, gy, jx, jy)
        };
        let (r, a, n) = trace_studio_path(scene, ctx, ray, sy_norm, params, &mut rng, env_map);
        sum_rad += r;
        sum_alb += a;
        sum_nrm += n;
        used += 1;

        let lum = r.luminance();
        let delta = lum - mean_lum;
        mean_lum += delta / f64::from(used);
        m2_lum += delta * (lum - mean_lum);

        if params.variance_threshold > 0.0 && used >= min_spp && used >= 4 {
            let var = m2_lum / f64::from(used - 1);
            let se2 = var / f64::from(used);
            if se2 <= params.variance_threshold * params.variance_threshold * (mean_lum * mean_lum).max(1e-4) {
                break;
            }
        }
    }

    let inv = 1.0 / f64::from(used);
    let rad = sum_rad * inv;
    let alb = sum_alb * inv;
    let nrm = sum_nrm.normalize_checked().unwrap_or(Vec3::ZERO);
    (
        [rad.x as f32, rad.y as f32, rad.z as f32],
        [alb.x as f32, alb.y as f32, alb.z as f32],
        [nrm.x as f32, nrm.y as f32, nrm.z as f32],
        used,
    )
}

fn render_tile_impl(
    scene: &StudioScene,
    params: TileRenderParams,
    single_threaded: bool,
    lens: Option<&ThinLensCamera>,
    env_map: Option<&EnvironmentMap>,
) -> TileOutput {
    let tw = params.tile_w.min(params.full_width.saturating_sub(params.tile_x));
    let th = params.tile_h.min(params.full_height.saturating_sub(params.tile_y));
    let halo = if params.denoise { params.halo_px } else { 0 };

    let px0 = params.tile_x.saturating_sub(halo);
    let py0 = params.tile_y.saturating_sub(halo);
    let px1 = (params.tile_x + tw + halo).min(params.full_width);
    let py1 = (params.tile_y + th + halo).min(params.full_height);
    let pw = (px1 - px0) as usize;
    let ph = (py1 - py0) as usize;
    let plen = pw * ph;

    let mut pad_rad = vec![[0.0_f32; 3]; plen];
    let mut pad_alb = vec![[0.0_f32; 3]; plen];
    let mut pad_nrm = vec![[0.0_f32; 3]; plen];
    let mut pad_cnt = vec![0_u32; plen];
    let ctx = StudioRenderCtx::new(scene, params.full_width, params.full_height);

    if single_threaded || params.num_threads == 1 || ph <= 1 {
        for ly in 0..ph {
            let gy = py0 + (ly as u32);
            let row_off = ly * pw;
            for lx in 0..pw {
                let gx = px0 + (lx as u32);
                let (r, a, n, c) = render_pixel_global(scene, &ctx, &params, gx, gy, lens, env_map);
                pad_rad[row_off + lx] = r;
                pad_alb[row_off + lx] = a;
                pad_nrm[row_off + lx] = n;
                pad_cnt[row_off + lx] = c;
            }
        }
    } else if params.num_threads == 0 {
        threads::Pool::shared().run(|| {
            pad_rad
                .par_chunks_mut(pw)
                .zip(pad_alb.par_chunks_mut(pw))
                .zip(pad_nrm.par_chunks_mut(pw))
                .zip(pad_cnt.par_chunks_mut(pw))
                .enumerate()
                .for_each(|(ly, (((rc, ac), nc), cc))| {
                    let gy = py0 + (ly as u32);
                    for lx in 0..pw {
                        let gx = px0 + (lx as u32);
                        let (r, a, n, c) =
                            render_pixel_global(scene, &ctx, &params, gx, gy, lens, env_map);
                        rc[lx] = r;
                        ac[lx] = a;
                        nc[lx] = n;
                        cc[lx] = c;
                    }
                });
        });
    } else {
        let threads = params.num_threads.clamp(1, ph);
        let rows_per_chunk = ph.div_ceil(threads);

        threads::scope(|scope| {
            let mut r_chunks = pad_rad.chunks_mut(rows_per_chunk * pw);
            let mut a_chunks = pad_alb.chunks_mut(rows_per_chunk * pw);
            let mut n_chunks = pad_nrm.chunks_mut(rows_per_chunk * pw);
            let mut c_chunks = pad_cnt.chunks_mut(rows_per_chunk * pw);
            let mut y_start = 0_usize;

            while let (Some(rc), Some(ac), Some(nc), Some(cc)) =
                (r_chunks.next(), a_chunks.next(), n_chunks.next(), c_chunks.next())
            {
                let chunk_rows = rc.len() / pw;
                let base_y = y_start;
                y_start += chunk_rows;
                let p_copy = params;
                scope.spawn(move || {
                    for ry in 0..chunk_rows {
                        let gy = py0 + ((base_y + ry) as u32);
                        let off = ry * pw;
                        for lx in 0..pw {
                            let gx = px0 + (lx as u32);
                            let (r, a, n, c) =
                                render_pixel_global(scene, &ctx, &p_copy, gx, gy, lens, env_map);
                            rc[off + lx] = r;
                            ac[off + lx] = a;
                            nc[off + lx] = n;
                            cc[off + lx] = c;
                        }
                    }
                });
            }
        });
    }

    let denoised = if params.denoise {
        denoise_atrous_f32(
            pw,
            ph,
            &pad_rad,
            &pad_alb,
            &pad_nrm,
            params.sigma_color,
            params.sigma_normal,
            params.sigma_albedo,
        )
    } else {
        pad_rad
    };

    // Crop strictly to interior [tile_x..tile_x + tw, tile_y..tile_y + th]
    let out_len = (tw as usize) * (th as usize);
    let mut out_rad = Vec::with_capacity(out_len);
    let mut out_alb = Vec::with_capacity(out_len);
    let mut out_nrm = Vec::with_capacity(out_len);
    let mut out_cnt = Vec::with_capacity(out_len);
    let ox = (params.tile_x - px0) as usize;
    let oy = (params.tile_y - py0) as usize;
    let tw_u = tw as usize;
    let th_u = th as usize;

    for ly in 0..th_u {
        let row = (oy + ly) * pw + ox;
        out_rad.extend_from_slice(&denoised[row..row + tw_u]);
        out_alb.extend_from_slice(&pad_alb[row..row + tw_u]);
        out_nrm.extend_from_slice(&pad_nrm[row..row + tw_u]);
        out_cnt.extend_from_slice(&pad_cnt[row..row + tw_u]);
    }

    TileOutput {
        tile_x: params.tile_x,
        tile_y: params.tile_y,
        tile_w: tw,
        tile_h: th,
        radiance: out_rad,
        albedo: out_alb,
        normal: out_nrm,
        sample_counts: out_cnt,
    }
}

/// Multi-threaded halo-overlapped tile renderer,
/// producing bit-identical output to `render_tile_st`.
#[must_use]
pub fn render_tile_mt(scene: &StudioScene, params: TileRenderParams) -> TileOutput {
    render_tile_impl(scene, params, false, None, None)
}

/// Single-threaded reference tile renderer for determinism/bit-equivalence checks.
#[must_use]
pub fn render_tile_st(scene: &StudioScene, params: TileRenderParams) -> TileOutput {
    render_tile_impl(scene, params, true, None, None)
}

/// Multi-threaded tile renderer with optional physical [`ThinLensCamera`] (DoF bokeh)
/// and importance-sampled [`EnvironmentMap`] dome lighting.
#[must_use]
pub fn render_tile_dcc(
    scene: &StudioScene,
    params: TileRenderParams,
    lens: Option<&ThinLensCamera>,
    env_map: Option<&EnvironmentMap>,
) -> TileOutput {
    render_tile_impl(scene, params, false, lens, env_map)
}

/// Denoises a full linear HDR `RGBA32F` beauty framebuffer with optional albedo/normal AOVs
/// using `mediaio::denoise::JointATrousDenoiser`, returning `(denoised_rgba32f, wall_ms)`.
pub fn denoise_hdr_joint_atrous(
    width: u32,
    height: u32,
    beauty_rgba32f: &[[f32; 4]],
    albedo_rgba32f: Option<&[[f32; 4]]>,
    normal_rgba32f: Option<&[[f32; 4]]>,
    config: Option<JointATrousConfig>,
) -> Result<(Vec<[f32; 4]>, f64), String> {
    let px = (width as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| "denoiser image dimensions overflow".to_string())?;
    if beauty_rgba32f.len() != px {
        return Err(format!(
            "beauty buffer length {} != expected {px} ({width}x{height})",
            beauty_rgba32f.len()
        ));
    }
    let flatten = |buf: &[[f32; 4]]| -> Vec<f32> {
        let mut out = Vec::with_capacity(buf.len() * 4);
        for p in buf {
            out.extend_from_slice(p);
        }
        out
    };
    let beauty_flat = flatten(beauty_rgba32f);
    let albedo_flat = albedo_rgba32f.map(flatten);
    let normal_flat = normal_rgba32f.map(flatten);

    let input = DenoiseInput {
        width,
        height,
        beauty_rgba32f: &beauty_flat,
        albedo: albedo_flat.as_deref().map(AovBuffer::rgba32f),
        normal: normal_flat.as_deref().map(AovBuffer::rgba32f),
        temporal_variance: None,
        prev_denoised_rgba32f: None,
    };
    let denoiser = JointATrousDenoiser::new(config.unwrap_or_default());
    let t0 = std::time::Instant::now();
    let out = denoiser
        .denoise(&input)
        .map_err(|e| format!("JointATrousDenoiser failed: {e}"))?;
    let denoise_ms = t0.elapsed().as_secs_f64() * 1e3;

    let mut rgba = Vec::with_capacity(px);
    for c in out.rgba32f.as_chunks::<4>().0 {
        rgba.push(*c);
    }
    Ok((rgba, denoise_ms))
}

/// Evaluates two display sRGB `RGBA8` images using `mediaio::visual_eval::evaluate`.
pub fn evaluate_rgba8_pair(
    width: u32,
    height: u32,
    reference_rgba8: &[u8],
    candidate_rgba8: &[u8],
) -> Result<VisualMetrics, String> {
    let ref_img = EvalImage::from_srgb_u8(width, height, 4, reference_rgba8)
        .map_err(|e| format!("invalid reference EvalImage: {e}"))?;
    let cand_img = EvalImage::from_srgb_u8(width, height, 4, candidate_rgba8)
        .map_err(|e| format!("invalid candidate EvalImage: {e}"))?;
    eval_visual_images(&ref_img, &cand_img).map_err(|e| format!("visual_eval failed: {e}"))
}
