//! OCIO-compatible scene/display/view/look transform processor and `.cube` 3D LUT evaluator.
//!
//! Provides deterministic view transforms (`Identity`, `KhronosPbrNeutral`, `AgXLook`) plus
//! `.cube` 3D LUT parsing with strict size/domain checks and trilinear interpolation.

use std::fmt;

use crate::hash::sha256_hex;
use crate::linear::{linear_to_srgb_f64, srgb_to_linear_f64};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkingSpace {
    LinearSrgb,
    AcesCg,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewTransform {
    IdentityDisplaySrgb,
    KhronosPbrNeutral,
    AgxPunchy,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Lut3D {
    pub size: usize,
    pub domain_min: [f64; 3],
    pub domain_max: [f64; 3],
    pub data: Vec<[f64; 3]>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OcioError {
    InvalidLut(String),
    MissingViewOrConfig(String),
}

impl fmt::Display for OcioError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidLut(m) => write!(f, "OCIO invalid LUT: {m}"),
            Self::MissingViewOrConfig(m) => write!(f, "OCIO config/view error: {m}"),
        }
    }
}

impl std::error::Error for OcioError {}

impl Lut3D {
    /// Parses a `.cube` 3D LUT text file safely (bounding `LUT_3D_SIZE <= 65` before alloc).
    pub fn parse_cube(text: &str) -> Result<Self, OcioError> {
        let mut size: Option<usize> = None;
        let mut domain_min = [0.0_f64, 0.0, 0.0];
        let mut domain_max = [1.0_f64, 1.0, 1.0];
        let mut data = Vec::new();

        for raw in text.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with("TITLE") {
                continue;
            }
            if let Some(rest) = line.strip_prefix("LUT_3D_SIZE") {
                let n: usize = rest
                    .trim()
                    .parse()
                    .map_err(|_| OcioError::InvalidLut("invalid LUT_3D_SIZE".into()))?;
                if !(2..=65).contains(&n) {
                    return Err(OcioError::InvalidLut(format!(
                        "LUT_3D_SIZE {n} outside 2..=65"
                    )));
                }
                size = Some(n);
                data.reserve(n * n * n);
                continue;
            }
            if let Some(rest) = line.strip_prefix("DOMAIN_MIN") {
                domain_min = parse_triple(rest)?;
                continue;
            }
            if let Some(rest) = line.strip_prefix("DOMAIN_MAX") {
                domain_max = parse_triple(rest)?;
                continue;
            }
            let triple = parse_triple(line)?;
            data.push(triple);
        }

        let sz = size.ok_or_else(|| OcioError::InvalidLut("missing LUT_3D_SIZE".into()))?;
        if data.len() != sz * sz * sz {
            return Err(OcioError::InvalidLut(format!(
                "LUT entry count {} != {}^{}",
                data.len(),
                sz,
                3
            )));
        }
        for c in 0..3 {
            if domain_max[c] <= domain_min[c] {
                return Err(OcioError::InvalidLut(
                    "DOMAIN_MAX must exceed DOMAIN_MIN".into(),
                ));
            }
        }
        Ok(Self {
            size: sz,
            domain_min,
            domain_max,
            data,
        })
    }

    /// Trilinearly interpolates an RGB sample cleanly across `[domain_min, domain_max]`.
    #[must_use]
    pub fn sample_trilinear(&self, rgb: [f64; 3]) -> [f64; 3] {
        let s = (self.size - 1) as f64;
        let mut coords = [0.0_f64; 3];
        for c in 0..3 {
            let t = ((rgb[c] - self.domain_min[c]) / (self.domain_max[c] - self.domain_min[c]))
                .clamp(0.0, 1.0);
            coords[c] = t * s;
        }
        let x0 = (coords[0].floor() as usize).min(self.size - 2);
        let y0 = (coords[1].floor() as usize).min(self.size - 2);
        let z0 = (coords[2].floor() as usize).min(self.size - 2);
        let fx = coords[0] - (x0 as f64);
        let fy = coords[1] - (y0 as f64);
        let fz = coords[2] - (z0 as f64);

        let idx = |x: usize, y: usize, z: usize| -> [f64; 3] {
            self.data[(z * self.size + y) * self.size + x]
        };
        let mut out = [0.0_f64; 3];
        for (c, out_c) in out.iter_mut().enumerate() {
            let c000 = idx(x0, y0, z0)[c];
            let c100 = idx(x0 + 1, y0, z0)[c];
            let c010 = idx(x0, y0 + 1, z0)[c];
            let c110 = idx(x0 + 1, y0 + 1, z0)[c];
            let c001 = idx(x0, y0, z0 + 1)[c];
            let c101 = idx(x0 + 1, y0, z0 + 1)[c];
            let c011 = idx(x0, y0 + 1, z0 + 1)[c];
            let c111 = idx(x0 + 1, y0 + 1, z0 + 1)[c];

            let c00 = c000 + (c100 - c000) * fx;
            let c10 = c010 + (c110 - c010) * fx;
            let c01 = c001 + (c101 - c001) * fx;
            let c11 = c011 + (c111 - c011) * fx;
            let c0 = c00 + (c10 - c00) * fy;
            let c1 = c01 + (c11 - c01) * fy;
            *out_c = c0 + (c1 - c0) * fz;
        }
        out
    }
}

fn parse_triple(s: &str) -> Result<[f64; 3], OcioError> {
    let mut parts = s.split_whitespace();
    let (Some(p0), Some(p1), Some(p2), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(OcioError::InvalidLut(format!(
            "expected 3 floats, got `{s}`"
        )));
    };
    let mut vals = [0.0_f64; 3];
    for (i, p) in [p0, p1, p2].into_iter().enumerate() {
        let v: f64 = p
            .parse()
            .map_err(|_| OcioError::InvalidLut(format!("bad float `{p}`")))?;
        if !v.is_finite() {
            return Err(OcioError::InvalidLut("non-finite value in LUT".into()));
        }
        vals[i] = v;
    }
    Ok(vals)
}

#[derive(Debug, Clone, PartialEq)]
pub struct OcioViewConfig {
    pub config_id: String,
    pub working_space: WorkingSpace,
    pub view: ViewTransform,
    pub exposure_stops: f64,
    pub look_lut: Option<Lut3D>,
}

impl OcioViewConfig {
    #[must_use]
    pub fn config_hash(&self) -> String {
        let desc = format!(
            "cfg={} ws={:?} view={:?} exp={:.6} lut={}",
            self.config_id,
            self.working_space,
            self.view,
            self.exposure_stops,
            self.look_lut.as_ref().map_or(0, |l| l.size),
        );
        sha256_hex(desc.as_bytes())
    }
}

// ACEScg AP1 -> Linear sRGB matrix (Bradford D60 -> D65 integrated).
const ACESCG_TO_LIN_SRGB: [[f64; 3]; 3] = [
    [1.70505099, -0.62179212, -0.08325887],
    [-0.13025642, 1.14080474, -0.01054832],
    [-0.02400336, -0.12896898, 1.15297234],
];

/// Exact Khronos PBR Neutral tone-mapping operator (scene-referred linear RGB -> [0, 1] linear display).
#[must_use]
pub fn khronos_pbr_neutral_tonemap(rgb: [f64; 3]) -> [f64; 3] {
    let start_compression = 0.8 - 0.04;
    let desaturation = 0.15;

    let mut c = [rgb[0].max(0.0), rgb[1].max(0.0), rgb[2].max(0.0)];
    let x = c[0].min(c[1]).min(c[2]);
    let offset = if x < 0.08 { x - 6.25 * x * x } else { 0.04 };
    for ch in &mut c {
        *ch -= offset;
    }
    let peak = c[0].max(c[1]).max(c[2]);
    if peak < start_compression {
        return c;
    }
    let d = 1.0 - start_compression;
    let new_peak = 1.0 - (d * d) / (peak + d - start_compression);
    for ch in &mut c {
        *ch *= new_peak / peak;
    }
    let g = 1.0 - 1.0 / (desaturation * (peak - new_peak) + 1.0);
    for ch in &mut c {
        *ch = *ch * (1.0 - g) + new_peak * g;
    }
    c
}

/// Applies OCIO scene exposure, working->sRGB matrix, optional `.cube` look LUT, view transform,
/// and sRGB display encoding once.
#[must_use]
pub fn apply_ocio_view(scene_rgb: [f64; 3], cfg: &OcioViewConfig) -> [f64; 3] {
    let scale = 2.0_f64.powf(cfg.exposure_stops);
    let mut rgb = [
        scene_rgb[0] * scale,
        scene_rgb[1] * scale,
        scene_rgb[2] * scale,
    ];

    if cfg.working_space == WorkingSpace::AcesCg {
        rgb = [
            ACESCG_TO_LIN_SRGB[0][0] * rgb[0]
                + ACESCG_TO_LIN_SRGB[0][1] * rgb[1]
                + ACESCG_TO_LIN_SRGB[0][2] * rgb[2],
            ACESCG_TO_LIN_SRGB[1][0] * rgb[0]
                + ACESCG_TO_LIN_SRGB[1][1] * rgb[1]
                + ACESCG_TO_LIN_SRGB[1][2] * rgb[2],
            ACESCG_TO_LIN_SRGB[2][0] * rgb[0]
                + ACESCG_TO_LIN_SRGB[2][1] * rgb[1]
                + ACESCG_TO_LIN_SRGB[2][2] * rgb[2],
        ];
    }

    let toned = match cfg.view {
        ViewTransform::IdentityDisplaySrgb => [
            rgb[0].clamp(0.0, 1.0),
            rgb[1].clamp(0.0, 1.0),
            rgb[2].clamp(0.0, 1.0),
        ],
        ViewTransform::KhronosPbrNeutral => khronos_pbr_neutral_tonemap(rgb),
        ViewTransform::AgxPunchy => {
            // Smooth log-shoulder punchy contrast curve.
            let mut out = [0.0_f64; 3];
            for i in 0..3 {
                let x = rgb[i].max(0.0);
                let s = (x / (x + 0.18)).powf(1.22);
                out[i] = s.clamp(0.0, 1.0);
            }
            out
        }
    };

    let mut display_srgb = [
        linear_to_srgb_f64(toned[0].clamp(0.0, 1.0)),
        linear_to_srgb_f64(toned[1].clamp(0.0, 1.0)),
        linear_to_srgb_f64(toned[2].clamp(0.0, 1.0)),
    ];
    if let Some(lut) = &cfg.look_lut {
        display_srgb = lut.sample_trilinear(display_srgb);
    }
    display_srgb
}

/// Applies the inverse/forward check step to test non-idempotence on non-identity views.
#[must_use]
pub fn apply_ocio_view_twice_through_linear(scene_rgb: [f64; 3], cfg: &OcioViewConfig) -> [f64; 3] {
    let once = apply_ocio_view(scene_rgb, cfg);
    let back_lin = [
        srgb_to_linear_f64(once[0]),
        srgb_to_linear_f64(once[1]),
        srgb_to_linear_f64(once[2]),
    ];
    apply_ocio_view(back_lin, cfg)
}
