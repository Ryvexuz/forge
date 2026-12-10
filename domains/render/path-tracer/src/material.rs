//! Khronos glTF 2.0 metallic-roughness PBR BSDF with Helmholtz reciprocity and energy conservation.

use std::f64::consts::PI;
use std::fmt;

use crate::math::{Vec3, Vec3Ext};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PbrMaterial {
    pub base_color: Vec3,
    pub metallic: f64,
    pub roughness: f64,
    pub specular_weight: f64,
    pub emission: Vec3,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MaterialError {
    NonFiniteParameter,
    OutOfRangeParameter(&'static str),
}

impl fmt::Display for MaterialError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonFiniteParameter => write!(f, "material parameter is NaN or Inf"),
            Self::OutOfRangeParameter(name) => write!(f, "material parameter `{name}` out of range"),
        }
    }
}

impl std::error::Error for MaterialError {}

impl PbrMaterial {
    pub fn new(
        base_color: Vec3,
        metallic: f64,
        roughness: f64,
        specular_weight: f64,
        emission: Vec3,
    ) -> Result<Self, MaterialError> {
        if !base_color.is_finite()
            || !emission.is_finite()
            || !metallic.is_finite()
            || !roughness.is_finite()
            || !specular_weight.is_finite()
        {
            return Err(MaterialError::NonFiniteParameter);
        }
        if base_color.min_component() < 0.0 || base_color.max_component() > 1.0 {
            return Err(MaterialError::OutOfRangeParameter("base_color"));
        }
        if !(0.0..=1.0).contains(&metallic) {
            return Err(MaterialError::OutOfRangeParameter("metallic"));
        }
        if !(0.0..=1.0).contains(&roughness) {
            return Err(MaterialError::OutOfRangeParameter("roughness"));
        }
        if !(0.0..=1.0).contains(&specular_weight) {
            return Err(MaterialError::OutOfRangeParameter("specular_weight"));
        }
        if emission.min_component() < 0.0 {
            return Err(MaterialError::OutOfRangeParameter("emission"));
        }
        Ok(Self {
            base_color,
            metallic,
            roughness,
            specular_weight,
            emission,
        })
    }

    #[must_use]
    pub fn effective_alpha(&self) -> f64 {
        let r = self.roughness.clamp(0.02, 1.0);
        r * r
    }

    #[must_use]
    pub fn specular_prob(&self) -> f64 {
        if self.specular_weight <= 0.0 && self.metallic <= 0.0 {
            0.0
        } else if self.metallic >= 1.0 - 1e-9 {
            1.0
        } else {
            0.5
        }
    }
}

#[inline]
#[must_use]
pub fn f_schlick(cos_theta: f64, f0: Vec3) -> Vec3 {
    let m = (1.0 - cos_theta).clamp(0.0, 1.0);
    let m2 = m * m;
    let m5 = m2 * m2 * m;
    f0 + (Vec3::ONE - f0) * m5
}

#[inline]
#[must_use]
pub fn d_ggx(n_dot_h: f64, alpha: f64) -> f64 {
    if n_dot_h <= 0.0 {
        return 0.0;
    }
    let a2 = alpha * alpha;
    let denom = n_dot_h * n_dot_h * (a2 - 1.0) + 1.0;
    a2 / (PI * denom * denom)
}

#[inline]
#[must_use]
pub fn v_smith_ggx_correlated(n_dot_v: f64, n_dot_l: f64, alpha: f64) -> f64 {
    if n_dot_v <= 0.0 || n_dot_l <= 0.0 {
        return 0.0;
    }
    let a2 = alpha * alpha;
    let ggx_v = n_dot_l * (n_dot_v * n_dot_v * (1.0 - a2) + a2).sqrt();
    let ggx_l = n_dot_v * (n_dot_l * n_dot_l * (1.0 - a2) + a2).sqrt();
    let denom = ggx_v + ggx_l;
    if denom <= 1e-30 { 0.0 } else { 0.5 / denom }
}

/// Evaluates BSDF `f_r(wo, wi)` in local coordinates (`n = +Z`), strictly symmetric in `wo` and `wi`.
#[must_use]
pub fn eval_bsdf_local(mat: &PbrMaterial, wo: Vec3, wi: Vec3) -> Vec3 {
    if wo.z <= 1e-9 || wi.z <= 1e-9 {
        return Vec3::ZERO;
    }
    if mat.specular_weight <= 0.0 && mat.metallic <= 0.0 {
        return mat.base_color / PI;
    }
    let Some(h) = (wo + wi).normalize_checked() else {
        return Vec3::ZERO;
    };
    let n_dot_h = h.z.max(0.0);
    let v_dot_h = wo.dot(h).max(0.0);
    let f0 = Vec3::splat(0.04 * mat.specular_weight).lerp(mat.base_color, mat.metallic);
    let f = f_schlick(v_dot_h, f0);
    let alpha = mat.effective_alpha();
    let d = d_ggx(n_dot_h, alpha);
    let v = v_smith_ggx_correlated(wo.z, wi.z, alpha);
    let f_spec = f * (d * v);

    let k_diff = mat.base_color * (1.0 - mat.metallic);
    // Per-channel (1 - F(VdotH)) matches glTF 2.0 Appendix B and maintains exact Helmholtz reciprocity (wo.h == wi.h).
    let f_diff = (Vec3::ONE - f).max(Vec3::ZERO).hadamard(k_diff) / PI;
    f_diff + f_spec
}
