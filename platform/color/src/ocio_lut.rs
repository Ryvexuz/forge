//! Shared HDR `RGBA32F` OpenColorIO 2.6.0 CPU transform helpers and deterministic 3D LUT baking.
//!
//! Backed by [`OcioStaticCpuProcessor`] so downstream `render`, `compositor`, `nle`,
//! `desktop-studio`, and `game` crates share identical ACES 2.0 display transforms on CPU and GPU.

use std::fmt::Write as _;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use threads::Pool;
use threads::prelude::*;

use crate::boundary::{BoundaryError, MAX_BUFFER_PIXELS, MAX_IMAGE_HEIGHT, MAX_IMAGE_WIDTH};
use crate::linear::srgb_u8_to_linear_f32_table;
use crate::ocio::{Lut3D, WorkingSpace};
use crate::ocio_native::{
    BUILTIN_STUDIO_CONFIG_V5, OcioConfig, OcioNativeError, OcioStaticCpuProcessor,
    TransformDirection, ocio_colorspace_name,
};

pub const DEFAULT_ACES_DISPLAY: &str = "sRGB - Display";
pub const DEFAULT_ACES_VIEW_SDR_REC709: &str = "ACES 2.0 - SDR 100 nits (Rec.709)";
pub const DEFAULT_ACES_VIEW_P3_D65: &str = "ACES 2.0 - SDR 100 nits (P3 D65)";

pub const MIN_BAKED_LUT3D_SIZE: u32 = 2;
pub const MAX_BAKED_LUT3D_SIZE: u32 = 129;

/// Input domain mapping for a baked 3D LUT.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LutDomain {
    /// Uniform linear lattice across `[min[c], max[c]]` per channel.
    Linear { min: [f32; 3], max: [f32; 3] },
    /// Smooth perceptual log2 shaper across `[0.0, max_linear]` per channel:
    /// `u(x) = (log2(max(x, 0) + epsilon) - log2(epsilon)) / (log2(max_linear + epsilon) - log2(epsilon))`.
    /// Maps `0.0 -> 0.0` and `max_linear -> 1.0` smoothly without a C1 discontinuity.
    Log2Shaper { epsilon: f32, max_linear: f32 },
}

impl LutDomain {
    /// Standard `[0.0, 1.0]^3` linear domain.
    #[must_use]
    pub const fn unit_linear() -> Self {
        Self::Linear {
            min: [0.0, 0.0, 0.0],
            max: [1.0, 1.0, 1.0],
        }
    }

    /// Default HDR scene-referred log2 shaper domain covering `[0.0, 16.0]` linear light
    /// (`epsilon = 1 / 256`, ~12 stops) for ACES 2.0 display LUTs.
    #[must_use]
    pub const fn aces_hdr_default() -> Self {
        Self::Log2Shaper {
            epsilon: 1.0 / 256.0,
            max_linear: 16.0,
        }
    }

    pub fn validate(&self) -> Result<(), OcioNativeError> {
        match *self {
            Self::Linear { min, max } => {
                for c in 0..3 {
                    if !min[c].is_finite() || !max[c].is_finite() || max[c] <= min[c] {
                        return Err(OcioNativeError::InvalidArgument(format!(
                            "invalid Linear LutDomain channel {c}: min={} max={}",
                            min[c], max[c]
                        )));
                    }
                }
            }
            Self::Log2Shaper {
                epsilon,
                max_linear,
            } => {
                if !epsilon.is_finite()
                    || !max_linear.is_finite()
                    || epsilon <= 0.0
                    || max_linear <= 0.0
                {
                    return Err(OcioNativeError::InvalidArgument(format!(
                        "invalid Log2Shaper LutDomain: epsilon={epsilon} max_linear={max_linear}"
                    )));
                }
            }
        }
        Ok(())
    }

    /// Maps a normalized LUT coordinate `u in [0, 1]` to a scene-linear channel value.
    #[inline]
    #[must_use]
    pub fn to_linear_channel(&self, u: f32) -> [f32; 3] {
        let uc = u.clamp(0.0, 1.0);
        match *self {
            Self::Linear { min, max } => [
                min[0] + (max[0] - min[0]) * uc,
                min[1] + (max[1] - min[1]) * uc,
                min[2] + (max[2] - min[2]) * uc,
            ],
            Self::Log2Shaper {
                epsilon,
                max_linear,
            } => {
                let ratio = (f64::from(max_linear) + f64::from(epsilon)) / f64::from(epsilon);
                let lin = (f64::from(epsilon) * (ratio.powf(f64::from(uc)) - 1.0)) as f32;
                [lin, lin, lin]
            }
        }
    }

    /// Maps an input RGB triple to normalized `[0, 1]^3` LUT coordinates.
    #[inline]
    #[must_use]
    pub fn to_normalized(&self, rgb: [f32; 3]) -> [f32; 3] {
        match *self {
            Self::Linear { min, max } => [
                ((rgb[0] - min[0]) / (max[0] - min[0])).clamp(0.0, 1.0),
                ((rgb[1] - min[1]) / (max[1] - min[1])).clamp(0.0, 1.0),
                ((rgb[2] - min[2]) / (max[2] - min[2])).clamp(0.0, 1.0),
            ],
            Self::Log2Shaper {
                epsilon,
                max_linear,
            } => {
                let log_eps = epsilon.log2();
                let inv_span = 1.0 / ((max_linear + epsilon).log2() - log_eps);
                let map_ch = |x: f32| -> f32 {
                    let v = x.max(0.0);
                    (((v + epsilon).log2() - log_eps) * inv_span).clamp(0.0, 1.0)
                };
                [map_ch(rgb[0]), map_ch(rgb[1]), map_ch(rgb[2])]
            }
        }
    }
}

/// Deterministic `RGBA32F` 3D LUT baked from an OpenColorIO 2.6.0 [`OcioStaticCpuProcessor`].
///
/// Entries are ordered `(b * size + g) * size + r` (matching `.cube` and GPU 3D-LUT buffers),
/// with `alpha = 1.0`.
#[derive(Debug, Clone, PartialEq)]
pub struct BakedLut3D {
    pub size: u32,
    pub domain: LutDomain,
    pub data: Vec<[f32; 4]>,
}

impl BakedLut3D {
    /// Trilinearly interpolates an input RGB triple using this LUT's domain mapping.
    #[must_use]
    pub fn sample_trilinear(&self, rgb: [f32; 3]) -> [f32; 3] {
        let u = self.domain.to_normalized(rgb);
        let n = self.size as usize;
        let scale = (n - 1) as f32;
        let cx = u[0] * scale;
        let cy = u[1] * scale;
        let cz = u[2] * scale;

        let x0 = (cx.floor() as usize).min(n - 2);
        let y0 = (cy.floor() as usize).min(n - 2);
        let z0 = (cz.floor() as usize).min(n - 2);
        let fx = cx - (x0 as f32);
        let fy = cy - (y0 as f32);
        let fz = cz - (z0 as f32);

        let at = |x: usize, y: usize, z: usize| -> [f32; 4] { self.data[(z * n + y) * n + x] };

        let c000 = at(x0, y0, z0);
        let c100 = at(x0 + 1, y0, z0);
        let c010 = at(x0, y0 + 1, z0);
        let c110 = at(x0 + 1, y0 + 1, z0);
        let c001 = at(x0, y0, z0 + 1);
        let c101 = at(x0 + 1, y0, z0 + 1);
        let c011 = at(x0, y0 + 1, z0 + 1);
        let c111 = at(x0 + 1, y0 + 1, z0 + 1);

        let mut out = [0.0_f32; 3];
        for ch in 0..3 {
            let c00 = c000[ch] + (c100[ch] - c000[ch]) * fx;
            let c10 = c010[ch] + (c110[ch] - c010[ch]) * fx;
            let c01 = c001[ch] + (c101[ch] - c001[ch]) * fx;
            let c11 = c011[ch] + (c111[ch] - c011[ch]) * fx;
            let c0 = c00 + (c10 - c00) * fy;
            let c1 = c01 + (c11 - c01) * fy;
            out[ch] = c0 + (c1 - c0) * fz;
        }
        out
    }

    /// Tetrahedrally interpolates an input RGB triple (6-tetrahedra cube decomposition).
    /// Reduces diagonal crosstalk on color-space boundaries relative to trilinear interpolation.
    #[must_use]
    pub fn sample_tetrahedral(&self, rgb: [f32; 3]) -> [f32; 3] {
        let u = self.domain.to_normalized(rgb);
        let n = self.size as usize;
        let scale = (n - 1) as f32;
        let cx = u[0] * scale;
        let cy = u[1] * scale;
        let cz = u[2] * scale;

        let x0 = (cx.floor() as usize).min(n - 2);
        let y0 = (cy.floor() as usize).min(n - 2);
        let z0 = (cz.floor() as usize).min(n - 2);
        let fx = cx - (x0 as f32);
        let fy = cy - (y0 as f32);
        let fz = cz - (z0 as f32);

        let at = |x: usize, y: usize, z: usize| -> [f32; 4] { self.data[(z * n + y) * n + x] };

        let c000 = at(x0, y0, z0);
        let c111 = at(x0 + 1, y0 + 1, z0 + 1);
        let (c_a, c_b, w0, w1, w2, w3) = if fx >= fy {
            if fy >= fz {
                (
                    at(x0 + 1, y0, z0),
                    at(x0 + 1, y0 + 1, z0),
                    1.0 - fx,
                    fx - fy,
                    fy - fz,
                    fz,
                )
            } else if fx >= fz {
                (
                    at(x0 + 1, y0, z0),
                    at(x0 + 1, y0, z0 + 1),
                    1.0 - fx,
                    fx - fz,
                    fz - fy,
                    fy,
                )
            } else {
                (
                    at(x0, y0, z0 + 1),
                    at(x0 + 1, y0, z0 + 1),
                    1.0 - fz,
                    fz - fx,
                    fx - fy,
                    fy,
                )
            }
        } else if fz > fy {
            (
                at(x0, y0, z0 + 1),
                at(x0, y0 + 1, z0 + 1),
                1.0 - fz,
                fz - fy,
                fy - fx,
                fx,
            )
        } else if fz > fx {
            (
                at(x0, y0 + 1, z0),
                at(x0, y0 + 1, z0 + 1),
                1.0 - fy,
                fy - fz,
                fz - fx,
                fx,
            )
        } else {
            (
                at(x0, y0 + 1, z0),
                at(x0 + 1, y0 + 1, z0),
                1.0 - fy,
                fy - fx,
                fx - fz,
                fz,
            )
        };

        [
            w0 * c000[0] + w1 * c_a[0] + w2 * c_b[0] + w3 * c111[0],
            w0 * c000[1] + w1 * c_a[1] + w2 * c_b[1] + w3 * c111[1],
            w0 * c000[2] + w1 * c_a[2] + w2 * c_b[2] + w3 * c111[2],
        ]
    }

    /// Applies the 3D LUT in-place across an `RGBA32F` buffer, preserving linear alpha.
    pub fn apply_rgba_f32(&self, pixels: &mut [[f32; 4]]) {
        let n = self.size as usize;
        let scale = (n - 1) as f32;
        let max_idx = n - 2;
        let data = &self.data;

        let apply_chunk = |chunk: &mut [[f32; 4]]| match self.domain {
            LutDomain::Linear { min, max } => {
                let d0 = max[0] - min[0];
                let d1 = max[1] - min[1];
                let d2 = max[2] - min[2];
                for px in chunk {
                    let u0 = ((px[0] - min[0]) / d0).clamp(0.0, 1.0);
                    let u1 = ((px[1] - min[1]) / d1).clamp(0.0, 1.0);
                    let u2 = ((px[2] - min[2]) / d2).clamp(0.0, 1.0);
                    let rgb = trilinear_at_normalized(data, n, max_idx, scale, [u0, u1, u2]);
                    px[0] = rgb[0];
                    px[1] = rgb[1];
                    px[2] = rgb[2];
                }
            }
            LutDomain::Log2Shaper {
                epsilon,
                max_linear,
            } => {
                let log_eps = epsilon.log2();
                let inv_span = 1.0 / ((max_linear + epsilon).log2() - log_eps);
                for px in chunk {
                    let u0 =
                        (((px[0].max(0.0) + epsilon).log2() - log_eps) * inv_span).clamp(0.0, 1.0);
                    let u1 =
                        (((px[1].max(0.0) + epsilon).log2() - log_eps) * inv_span).clamp(0.0, 1.0);
                    let u2 =
                        (((px[2].max(0.0) + epsilon).log2() - log_eps) * inv_span).clamp(0.0, 1.0);
                    let rgb = trilinear_at_normalized(data, n, max_idx, scale, [u0, u1, u2]);
                    px[0] = rgb[0];
                    px[1] = rgb[1];
                    px[2] = rgb[2];
                }
            }
        };

        if pixels.len() >= 16_384 {
            Pool::shared().run(|| {
                pixels.par_chunks_mut(4096).for_each(apply_chunk);
            });
        } else {
            apply_chunk(pixels);
        }
    }

    /// Returns the packed `[f32; 4]` entries ready for GPU `bytemuck::cast_slice` upload.
    #[must_use]
    pub fn entries_rgba_f32(&self) -> &[[f32; 4]] {
        &self.data
    }

    /// Converts a [`LutDomain::Linear`] baked LUT into a [`Lut3D`] (`size <= 65`).
    pub fn to_lut3d(&self) -> Result<Lut3D, OcioNativeError> {
        let LutDomain::Linear { min, max } = self.domain else {
            return Err(OcioNativeError::InvalidArgument(
                "Lut3D (.cube) export requires LutDomain::Linear".to_string(),
            ));
        };
        if self.size > 65 {
            return Err(OcioNativeError::InvalidArgument(format!(
                "Lut3D requires size <= 65, got {}",
                self.size
            )));
        }
        Ok(Lut3D {
            size: self.size as usize,
            domain_min: [f64::from(min[0]), f64::from(min[1]), f64::from(min[2])],
            domain_max: [f64::from(max[0]), f64::from(max[1]), f64::from(max[2])],
            data: self
                .data
                .iter()
                .map(|p| [f64::from(p[0]), f64::from(p[1]), f64::from(p[2])])
                .collect(),
        })
    }

    /// Formats a [`LutDomain::Linear`] baked LUT as a `.cube` 3D LUT string.
    pub fn to_cube_string(&self, title: &str) -> Result<String, OcioNativeError> {
        let lut = self.to_lut3d()?;
        let mut out = String::with_capacity(self.data.len() * 32 + 128);
        let safe_title: String = title.chars().filter(|c| !c.is_control()).collect();
        let _ = writeln!(out, "TITLE \"{safe_title}\"");
        let _ = writeln!(out, "LUT_3D_SIZE {}", lut.size);
        let _ = writeln!(
            out,
            "DOMAIN_MIN {:.6} {:.6} {:.6}",
            lut.domain_min[0], lut.domain_min[1], lut.domain_min[2]
        );
        let _ = writeln!(
            out,
            "DOMAIN_MAX {:.6} {:.6} {:.6}",
            lut.domain_max[0], lut.domain_max[1], lut.domain_max[2]
        );
        for rgb in &lut.data {
            let _ = writeln!(out, "{:.7} {:.7} {:.7}", rgb[0], rgb[1], rgb[2]);
        }
        Ok(out)
    }
}

/// Builds a thread-safe [`OcioStaticCpuProcessor`] for any built-in OCIO 2.6.0 Display/View transform.
pub fn create_display_view_processor(
    config_uri: &str,
    src_colorspace: &str,
    display: &str,
    view: &str,
    direction: TransformDirection,
) -> Result<OcioStaticCpuProcessor, OcioNativeError> {
    let cfg = OcioConfig::from_builtin(config_uri)?;
    cfg.processor_display_view(src_colorspace, display, view, direction)?
        .default_cpu_processor()?
        .into_static()
}

/// Builds a thread-safe [`OcioStaticCpuProcessor`] for ACES 2.0 SDR Rec.709 display output
/// (`sRGB - Display` / `ACES 2.0 - SDR 100 nits (Rec.709)`).
pub fn create_aces_srgb_display_processor(
    working_space: WorkingSpace,
) -> Result<OcioStaticCpuProcessor, OcioNativeError> {
    create_display_view_processor(
        BUILTIN_STUDIO_CONFIG_V5,
        ocio_colorspace_name(working_space),
        DEFAULT_ACES_DISPLAY,
        DEFAULT_ACES_VIEW_SDR_REC709,
        TransformDirection::Forward,
    )
}

/// Builds a thread-safe [`OcioStaticCpuProcessor`] for a color space conversion in the built-in studio config.
pub fn create_colorspace_processor(
    src_colorspace: &str,
    dst_colorspace: &str,
) -> Result<OcioStaticCpuProcessor, OcioNativeError> {
    let cfg = OcioConfig::from_builtin(BUILTIN_STUDIO_CONFIG_V5)?;
    cfg.processor_colorspace(src_colorspace, dst_colorspace)?
        .default_cpu_processor()?
        .into_static()
}

/// Deterministically bakes a `size^3` 3D LUT from an [`OcioStaticCpuProcessor`].
pub fn bake_lut3d(
    size: u32,
    domain: LutDomain,
    processor: &OcioStaticCpuProcessor,
) -> Result<BakedLut3D, OcioNativeError> {
    if !(MIN_BAKED_LUT3D_SIZE..=MAX_BAKED_LUT3D_SIZE).contains(&size) {
        return Err(OcioNativeError::InvalidArgument(format!(
            "bake_lut3d size {size} outside {MIN_BAKED_LUT3D_SIZE}..={MAX_BAKED_LUT3D_SIZE}"
        )));
    }
    domain.validate()?;

    let s = size as usize;
    let total = s * s * s;
    let inv = 1.0_f32 / ((size - 1) as f32);
    let mut data = Vec::with_capacity(total);
    for b in 0..s {
        let ub = (b as f32) * inv;
        let lin_b = domain.to_linear_channel(ub)[2];
        for g in 0..s {
            let ug = (g as f32) * inv;
            let lin_g = domain.to_linear_channel(ug)[1];
            for r in 0..s {
                let ur = (r as f32) * inv;
                let lin_r = domain.to_linear_channel(ur)[0];
                data.push([lin_r, lin_g, lin_b, 1.0]);
            }
        }
    }

    processor.apply_rgba_f32_slice(&mut data)?;
    for px in &mut data {
        px[3] = 1.0;
    }

    Ok(BakedLut3D { size, domain, data })
}

/// Convenience helper: bakes an ACES 2.0 SDR Rec.709 display 3D LUT for `working_space`.
pub fn bake_aces_srgb_lut3d(
    size: u32,
    working_space: WorkingSpace,
    domain: LutDomain,
) -> Result<BakedLut3D, OcioNativeError> {
    let proc = create_aces_srgb_display_processor(working_space)?;
    bake_lut3d(size, domain, &proc)
}

/// Quantizes display-referred `RGBA32F` pixels (`[0, 1]`) to `RGBA8` `[u8; 4]` pixels.
#[must_use]
pub fn rgba32f_to_rgba8_clamped(pixels: &[[f32; 4]]) -> Vec<[u8; 4]> {
    let to_u8 = |v: f32| -> u8 {
        if v.is_finite() {
            (v.clamp(0.0, 1.0) * 255.0).round() as u8
        } else {
            0
        }
    };
    pixels
        .iter()
        .map(|p| [to_u8(p[0]), to_u8(p[1]), to_u8(p[2]), to_u8(p[3])])
        .collect()
}

/// Quantizes display-referred `RGBA32F` pixels (`[0, 1]`) to tight `RGBA8` bytes.
#[must_use]
pub fn rgba32f_to_rgba8_bytes(pixels: &[[f32; 4]]) -> Vec<u8> {
    let to_u8 = |v: f32| -> u8 {
        if v.is_finite() {
            (v.clamp(0.0, 1.0) * 255.0).round() as u8
        } else {
            0
        }
    };
    let mut out = Vec::with_capacity(pixels.len() * 4);
    for p in pixels {
        out.push(to_u8(p[0]));
        out.push(to_u8(p[1]));
        out.push(to_u8(p[2]));
        out.push(to_u8(p[3]));
    }
    out
}

/// Decodes tight `RGBA8` sRGB bytes into linear-light `RGBA32F` (`[Linear Rec.709 (sRGB)]`, linear alpha).
pub fn srgb_rgba8_to_linear_rgba32f(rgba8: &[u8]) -> Result<Vec<[f32; 4]>, OcioNativeError> {
    if !rgba8.len().is_multiple_of(4) {
        return Err(OcioNativeError::InvalidArgument(format!(
            "RGBA8 byte length {} is not a multiple of 4",
            rgba8.len()
        )));
    }
    let px_count = rgba8.len() / 4;
    if px_count > MAX_BUFFER_PIXELS {
        return Err(BoundaryError::InvalidDimensions(format!(
            "RGBA8 pixel count {px_count} exceeds {MAX_BUFFER_PIXELS}"
        ))
        .into());
    }
    let srgb_lut = srgb_u8_to_linear_f32_table();
    let alpha_lut: [f32; 256] = std::array::from_fn(|i| (i as f32) / 255.0);
    let src_chunks = rgba8.as_chunks::<4>().0;
    let mut out = vec![[0.0_f32; 4]; px_count];
    if px_count >= 65_536 {
        Pool::shared().run(|| {
            out.par_chunks_mut(16_384)
                .zip(src_chunks.par_chunks(16_384))
                .for_each(|(dst_blk, src_blk)| {
                    for (dst, chunk) in dst_blk.iter_mut().zip(src_blk) {
                        *dst = [
                            srgb_lut[usize::from(chunk[0])],
                            srgb_lut[usize::from(chunk[1])],
                            srgb_lut[usize::from(chunk[2])],
                            alpha_lut[usize::from(chunk[3])],
                        ];
                    }
                });
        });
    } else {
        for (dst, chunk) in out.iter_mut().zip(src_chunks) {
            *dst = [
                srgb_lut[usize::from(chunk[0])],
                srgb_lut[usize::from(chunk[1])],
                srgb_lut[usize::from(chunk[2])],
                alpha_lut[usize::from(chunk[3])],
            ];
        }
    }
    Ok(out)
}

#[inline]
fn trilinear_at_normalized(
    data: &[[f32; 4]],
    n: usize,
    max_idx: usize,
    scale: f32,
    u: [f32; 3],
) -> [f32; 3] {
    let cx = u[0] * scale;
    let cy = u[1] * scale;
    let cz = u[2] * scale;

    let x0 = (cx.floor() as usize).min(max_idx);
    let y0 = (cy.floor() as usize).min(max_idx);
    let z0 = (cz.floor() as usize).min(max_idx);
    let fx = cx - (x0 as f32);
    let fy = cy - (y0 as f32);
    let fz = cz - (z0 as f32);

    let row00 = (z0 * n + y0) * n + x0;
    let row10 = row00 + n;
    let row01 = row00 + n * n;
    let row11 = row01 + n;

    let c000 = data[row00];
    let c100 = data[row00 + 1];
    let c010 = data[row10];
    let c110 = data[row10 + 1];
    let c001 = data[row01];
    let c101 = data[row01 + 1];
    let c011 = data[row11];
    let c111 = data[row11 + 1];

    let mut out = [0.0_f32; 3];
    for ch in 0..3 {
        let c00 = c000[ch] + (c100[ch] - c000[ch]) * fx;
        let c10 = c010[ch] + (c110[ch] - c010[ch]) * fx;
        let c01 = c001[ch] + (c101[ch] - c001[ch]) * fx;
        let c11 = c011[ch] + (c111[ch] - c011[ch]) * fx;
        let c0 = c00 + (c10 - c00) * fy;
        let c1 = c01 + (c11 - c01) * fy;
        out[ch] = c0 + (c1 - c0) * fz;
    }
    out
}

impl OcioStaticCpuProcessor {
    /// Applies this static OCIO CPU processor to an arbitrary-length `RGBA32F` slice
    /// (`1..=MAX_BUFFER_PIXELS`), automatically chunking across bounded scanline widths.
    pub fn apply_rgba_f32_slice(&self, pixels: &mut [[f32; 4]]) -> Result<(), OcioNativeError> {
        let len = pixels.len();
        if len == 0 || len > MAX_BUFFER_PIXELS {
            return Err(BoundaryError::InvalidDimensions(format!(
                "pixel slice length {len} out of bounds (1..={MAX_BUFFER_PIXELS})"
            ))
            .into());
        }
        if len <= MAX_IMAGE_WIDTH as usize {
            return self.apply_rgba_f32(len as u32, 1, pixels);
        }
        let tile_w = 4096_usize;
        let full_rows = len / tile_w;
        let main_elems = full_rows * tile_w;
        if full_rows > 0 {
            self.apply_rgba_f32(tile_w as u32, full_rows as u32, &mut pixels[..main_elems])?;
        }
        let rem = len - main_elems;
        if rem > 0 {
            self.apply_rgba_f32(rem as u32, 1, &mut pixels[main_elems..])?;
        }
        Ok(())
    }

    /// Applies this static OCIO CPU processor across a 2D `RGBA32F` image using multiple threads
    /// for large buffers (`>= 16384` pixels and `height >= 4`).
    pub fn apply_rgba_f32_parallel(
        &self,
        width: u32,
        height: u32,
        pixels: &mut [[f32; 4]],
    ) -> Result<(), OcioNativeError> {
        if width == 0 || height == 0 || width > MAX_IMAGE_WIDTH || height > MAX_IMAGE_HEIGHT {
            return Err(BoundaryError::InvalidDimensions(format!(
                "{width}x{height} out of bounds (1..={MAX_IMAGE_WIDTH})"
            ))
            .into());
        }
        let expected = (width as usize)
            .checked_mul(height as usize)
            .ok_or_else(|| BoundaryError::InvalidDimensions("width * height overflow".into()))?;
        if expected > MAX_BUFFER_PIXELS || expected != pixels.len() {
            return Err(BoundaryError::InvalidDimensions(format!(
                "pixel count {expected} != supplied {} (or exceeds {MAX_BUFFER_PIXELS})",
                pixels.len()
            ))
            .into());
        }
        if expected < 16_384 || height < 4 {
            return self.apply_rgba_f32(width, height, pixels);
        }

        let threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(2, 8)
            .min(height as usize);
        let rows_per_chunk = (height as usize).div_ceil(threads);

        let chunks = pixels.chunks_mut(rows_per_chunk * width as usize);
        let done = Pool::shared().map(chunks.collect(), |chunk| {
            let rows = (chunk.len() / width as usize) as u32;
            let apply = AssertUnwindSafe(|| self.apply_rgba_f32(width, rows, chunk));
            catch_unwind(apply).unwrap_or_else(|_| {
                Err(OcioNativeError::Internal(
                    "OCIO parallel worker thread panicked".to_string(),
                ))
            })
        });
        done.into_iter().collect()
    }

    /// Non-mutating helper returning a transformed copy of `src` (`RGBA32F`).
    pub fn transform_rgba_f32(
        &self,
        width: u32,
        height: u32,
        src: &[[f32; 4]],
    ) -> Result<Vec<[f32; 4]>, OcioNativeError> {
        let mut out = src.to_vec();
        self.apply_rgba_f32_parallel(width, height, &mut out)?;
        Ok(out)
    }

    /// Bakes a deterministic `size^3` 3D LUT from this static CPU processor.
    pub fn bake_lut3d(&self, size: u32, domain: LutDomain) -> Result<BakedLut3D, OcioNativeError> {
        bake_lut3d(size, domain, self)
    }
}

/// Shared `Arc<OcioStaticCpuProcessor>` + cached [`BakedLut3D`] bundle for downstream apps.
#[derive(Debug, Clone)]
pub struct SharedAcesDisplayContext {
    pub working_space: WorkingSpace,
    pub cpu_processor: Arc<OcioStaticCpuProcessor>,
    pub baked_lut: BakedLut3D,
}

impl SharedAcesDisplayContext {
    /// Initializes an ACES 2.0 SDR Rec.709 CPU processor and bakes a matching `lut_size^3` 3D LUT.
    pub fn new_srgb(
        working_space: WorkingSpace,
        lut_size: u32,
        domain: LutDomain,
    ) -> Result<Self, OcioNativeError> {
        let cpu = create_aces_srgb_display_processor(working_space)?;
        let baked_lut = bake_lut3d(lut_size, domain, &cpu)?;
        Ok(Self {
            working_space,
            cpu_processor: Arc::new(cpu),
            baked_lut,
        })
    }
}
