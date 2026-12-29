//! Linear ASC-CDL / Lift-Gamma-Gain color wheels grading, 3D LUT evaluation, and OCIO transform helpers.

use color::ocio::Lut3D as ColorLut3D;
use color::ocio_lut::BakedLut3D;
use color::{ColorPipeline, ColorPipelineSpec};
use threads::Pool;
use threads::prelude::*;

use crate::image::{ImageError, ImageRgba, validate_pixels};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColorWheelsGrade {
    pub lift: [f32; 3],
    pub gamma: [f32; 3],
    pub gain: [f32; 3],
    pub saturation: f32,
    pub exposure_stops: f32,
}

impl Default for ColorWheelsGrade {
    fn default() -> Self {
        Self {
            lift: [0.0, 0.0, 0.0],
            gamma: [1.0, 1.0, 1.0],
            gain: [1.0, 1.0, 1.0],
            saturation: 1.0,
            exposure_stops: 0.0,
        }
    }
}

#[inline]
#[must_use]
pub fn grade_pixel_scalar(rgb: [f32; 3], g: &ColorWheelsGrade) -> [f32; 3] {
    let exp_mul = 2.0_f32.powf(g.exposure_stops);
    let mut c = [0.0_f32; 3];
    for ch in 0..3 {
        let base = ((rgb[ch] * exp_mul * g.gain[ch]) + g.lift[ch]).clamp(0.0, 100.0);
        let p = 1.0 / g.gamma[ch].max(1e-4);
        c[ch] = base.powf(p).clamp(0.0, 1.0);
    }
    let luma = 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
    for val in &mut c {
        *val = (luma + (*val - luma) * g.saturation).clamp(0.0, 1.0);
    }
    c
}

#[inline]
fn grade_pixel_precomputed(
    rgb: [f32; 3],
    exp_mul: f32,
    gain: [f32; 3],
    lift: [f32; 3],
    inv_gamma: [f32; 3],
    saturation: f32,
) -> [f32; 3] {
    let mut c = [0.0_f32; 3];
    for ch in 0..3 {
        let base = ((rgb[ch] * exp_mul * gain[ch]) + lift[ch]).clamp(0.0, 100.0);
        let p = inv_gamma[ch];
        c[ch] = if p == 1.0 {
            base.clamp(0.0, 1.0)
        } else {
            base.powf(p).clamp(0.0, 1.0)
        };
    }
    let luma = 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
    for val in &mut c {
        *val = (luma + (*val - luma) * saturation).clamp(0.0, 1.0);
    }
    c
}

#[must_use]
pub fn apply_color_grade(img: &ImageRgba, grade: &ColorWheelsGrade) -> ImageRgba {
    apply_color_grade_slice(img.width, img.height, &img.pixels, grade)
}

pub(crate) fn apply_color_grade_slice(
    width: usize,
    height: usize,
    src_pixels: &[[f32; 4]],
    grade: &ColorWheelsGrade,
) -> ImageRgba {
    let exp_mul = 2.0_f32.powf(grade.exposure_stops);
    let inv_gamma = [
        1.0 / grade.gamma[0].max(1e-4),
        1.0 / grade.gamma[1].max(1e-4),
        1.0 / grade.gamma[2].max(1e-4),
    ];
    let gain = grade.gain;
    let lift = grade.lift;
    let sat = grade.saturation;
    let mut pixels = vec![[0.0_f32; 4]; src_pixels.len()];
    if src_pixels.len() >= 16_384 {
        Pool::shared().run(|| {
            pixels
                .par_chunks_mut(4096)
                .zip(src_pixels.par_chunks(4096))
                .for_each(|(dst, src)| {
                    for (d, &p) in dst.iter_mut().zip(src) {
                        let rgb = grade_pixel_precomputed(
                            [p[0], p[1], p[2]],
                            exp_mul,
                            gain,
                            lift,
                            inv_gamma,
                            sat,
                        );
                        *d = [rgb[0], rgb[1], rgb[2], p[3]];
                    }
                });
        });
    } else {
        for (d, &p) in pixels.iter_mut().zip(src_pixels) {
            let rgb =
                grade_pixel_precomputed([p[0], p[1], p[2]], exp_mul, gain, lift, inv_gamma, sat);
            *d = [rgb[0], rgb[1], rgb[2], p[3]];
        }
    }
    ImageRgba {
        width,
        height,
        pixels,
    }
}

/// 3D LUT interpolation mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Lut3DInterpolation {
    #[default]
    Trilinear,
    Tetrahedral,
}

/// 3D LUT source backed by either a `.cube` [`color::ocio::Lut3D`] or an OCIO-baked
/// [`color::ocio_lut::BakedLut3D`] (supporting HDR `Log2Shaper` or linear domains).
#[derive(Debug, Clone, PartialEq)]
pub enum Lut3DSource {
    Cube(ColorLut3D),
    Baked(BakedLut3D),
}

impl Lut3DSource {
    /// Parses a `.cube` 3D LUT string into a [`Lut3DSource::Cube`].
    pub fn from_cube_str(text: &str) -> Result<Self, ImageError> {
        ColorLut3D::parse_cube(text)
            .map(Self::Cube)
            .map_err(|_| ImageError::InvalidValue)
    }

    /// Validates LUT lattice size, domain bounds, and finite sample data.
    pub fn validate(&self) -> Result<(), ImageError> {
        match self {
            Self::Cube(lut) => {
                if !(2..=65).contains(&lut.size) {
                    return Err(ImageError::InvalidValue);
                }
                let expected = lut
                    .size
                    .checked_mul(lut.size)
                    .and_then(|n| n.checked_mul(lut.size))
                    .ok_or(ImageError::InvalidValue)?;
                if lut.data.len() != expected {
                    return Err(ImageError::InvalidValue);
                }
                for c in 0..3 {
                    if !lut.domain_min[c].is_finite()
                        || !lut.domain_max[c].is_finite()
                        || lut.domain_max[c] <= lut.domain_min[c]
                    {
                        return Err(ImageError::InvalidValue);
                    }
                }
                if lut.data.iter().any(|p| !p.iter().all(|v| v.is_finite())) {
                    return Err(ImageError::InvalidValue);
                }
                Ok(())
            }
            Self::Baked(lut) => {
                let s = lut.size as usize;
                if !(2..=129).contains(&s) {
                    return Err(ImageError::InvalidValue);
                }
                let expected = s
                    .checked_mul(s)
                    .and_then(|n| n.checked_mul(s))
                    .ok_or(ImageError::InvalidValue)?;
                if lut.data.len() != expected {
                    return Err(ImageError::InvalidValue);
                }
                lut.domain
                    .validate()
                    .map_err(|_| ImageError::InvalidValue)?;
                if lut.data.iter().any(|p| !p.iter().all(|v| v.is_finite())) {
                    return Err(ImageError::InvalidValue);
                }
                Ok(())
            }
        }
    }

    #[must_use]
    pub fn sample(&self, rgb: [f32; 3], interpolation: Lut3DInterpolation) -> [f32; 3] {
        match self {
            Self::Cube(lut) => match interpolation {
                Lut3DInterpolation::Trilinear => {
                    let out = lut.sample_trilinear([
                        f64::from(rgb[0]),
                        f64::from(rgb[1]),
                        f64::from(rgb[2]),
                    ]);
                    [out[0] as f32, out[1] as f32, out[2] as f32]
                }
                Lut3DInterpolation::Tetrahedral => sample_cube_tetrahedral(lut, rgb),
            },
            Self::Baked(lut) => match interpolation {
                Lut3DInterpolation::Trilinear => lut.sample_trilinear(rgb),
                Lut3DInterpolation::Tetrahedral => lut.sample_tetrahedral(rgb),
            },
        }
    }

    /// Converts this 3D LUT source into a unified [`ColorPipelineSpec`].
    #[must_use]
    pub fn to_color_pipeline_spec(&self, interpolation: Lut3DInterpolation) -> ColorPipelineSpec {
        match self {
            Self::Cube(lut) => ColorPipelineSpec::cube_lut3d(lut.clone()),
            Self::Baked(lut) => ColorPipelineSpec::baked_lut3d(
                lut.clone(),
                interpolation == Lut3DInterpolation::Tetrahedral,
            ),
        }
    }
}

fn sample_cube_tetrahedral(lut: &ColorLut3D, rgb: [f32; 3]) -> [f32; 3] {
    let n = lut.size;
    let scale = (n - 1) as f64;
    let mut coords = [0.0_f64; 3];
    for c in 0..3 {
        let t = ((f64::from(rgb[c]) - lut.domain_min[c]) / (lut.domain_max[c] - lut.domain_min[c]))
            .clamp(0.0, 1.0);
        coords[c] = t * scale;
    }
    let x0 = (coords[0].floor() as usize).min(n - 2);
    let y0 = (coords[1].floor() as usize).min(n - 2);
    let z0 = (coords[2].floor() as usize).min(n - 2);
    let fx = coords[0] - (x0 as f64);
    let fy = coords[1] - (y0 as f64);
    let fz = coords[2] - (z0 as f64);

    let at = |x: usize, y: usize, z: usize| -> [f64; 3] { lut.data[(z * n + y) * n + x] };
    let c000 = at(x0, y0, z0);
    let c111 = at(x0 + 1, y0 + 1, z0 + 1);
    let (ca, cb, w0, w1, w2, w3) = if fx >= fy {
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
        (w0 * c000[0] + w1 * ca[0] + w2 * cb[0] + w3 * c111[0]) as f32,
        (w0 * c000[1] + w1 * ca[1] + w2 * cb[1] + w3 * c111[1]) as f32,
        (w0 * c000[2] + w1 * ca[2] + w2 * cb[2] + w3 * c111[2]) as f32,
    ]
}

/// Applies a 3D LUT across an [`ImageRgba`], preserving linear alpha and finite HDR values.
pub fn apply_lut3d(
    img: &ImageRgba,
    lut: &Lut3DSource,
    interpolation: Lut3DInterpolation,
) -> Result<ImageRgba, ImageError> {
    apply_lut3d_slice(img.width, img.height, &img.pixels, lut, interpolation)
}

pub(crate) fn apply_lut3d_slice(
    width: usize,
    height: usize,
    src_pixels: &[[f32; 4]],
    lut: &Lut3DSource,
    interpolation: Lut3DInterpolation,
) -> Result<ImageRgba, ImageError> {
    validate_pixels(width, height, src_pixels)?;
    lut.validate()?;
    let pixels = src_pixels
        .iter()
        .map(|&p| {
            let rgb = lut.sample([p[0], p[1], p[2]], interpolation);
            [rgb[0], rgb[1], rgb[2], p[3]]
        })
        .collect();
    let out = ImageRgba {
        width,
        height,
        pixels,
    };
    out.validate()?;
    Ok(out)
}

/// Applies a compiled [`ColorPipeline`] (`ocio_native` or pure-Rust) to an [`ImageRgba`],
/// preserving linear alpha.
pub fn apply_color_pipeline(
    img: &ImageRgba,
    pipeline: &ColorPipeline,
) -> Result<ImageRgba, ImageError> {
    apply_color_pipeline_slice(img.width, img.height, &img.pixels, pipeline)
}

pub(crate) fn apply_color_pipeline_slice(
    width: usize,
    height: usize,
    src_pixels: &[[f32; 4]],
    pipeline: &ColorPipeline,
) -> Result<ImageRgba, ImageError> {
    validate_pixels(width, height, src_pixels)?;
    let w = u32::try_from(width).map_err(|_| ImageError::InvalidDimensions)?;
    let h = u32::try_from(height).map_err(|_| ImageError::InvalidDimensions)?;
    let pixels = pipeline
        .transform_rgba_f32(w, h, src_pixels)
        .map_err(|e| ImageError::Color(e.to_string()))?;
    let out = ImageRgba {
        width,
        height,
        pixels,
    };
    out.validate()?;
    Ok(out)
}

/// Compiles `spec` into a [`ColorPipeline`] and applies it to `img`, preserving linear alpha.
pub fn apply_ocio_transform(
    img: &ImageRgba,
    spec: &ColorPipelineSpec,
) -> Result<ImageRgba, ImageError> {
    apply_ocio_transform_slice(img.width, img.height, &img.pixels, spec)
}

pub(crate) fn apply_ocio_transform_slice(
    width: usize,
    height: usize,
    src_pixels: &[[f32; 4]],
    spec: &ColorPipelineSpec,
) -> Result<ImageRgba, ImageError> {
    let pipeline = spec.build().map_err(|e| ImageError::Color(e.to_string()))?;
    apply_color_pipeline_slice(width, height, src_pixels, &pipeline)
}
