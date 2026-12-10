//! Equirectangular HDRI / `UsdLux` DomeLight 2D-CDF importance sampling
//! with `sin(theta)` solid-angle Jacobian weighting and MIS evaluation.

use std::f64::consts::PI;
use std::fs;
use std::path::Path;

use gpu::compute_rt::{GpuHdriEnvMap, RtEnvironment};
use mediaio::exr::{ExrSamples, decode_exr};
use mediaio::limits::DecodeLimits;
use scene::usd_backend::{UsdLightKind, UsdLightSpec};

use crate::math::{Vec3, Vec3Ext};

/// Result of importance-sampling a direction from [`EnvironmentMap`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EnvSample {
    pub dir: Vec3,
    pub radiance: Vec3,
    pub pdf: f64,
}

/// Equirectangular HDRI environment dome with exact piecewise-constant 2D CDF importance sampling.
#[derive(Debug, Clone)]
pub struct EnvironmentMap {
    width: u32,
    height: u32,
    texels: Vec<[f32; 3]>,
    marginal_cdf: Vec<f64>,
    conditional_cdfs: Vec<f64>,
    row_weights: Vec<f64>,
    total_weight: f64,
    radiance_scale: Vec3,
}

impl EnvironmentMap {
    /// Builds an importance-sampled equirectangular dome from row-major linear RGB `texels`.
    ///
    /// Row `0` maps to `+Y` (`theta = 0`), row `height - 1` maps to `-Y` (`theta = pi`),
    /// and column `u in [0, 1)` maps to `phi = 2 * pi * u` (`x = sin(theta) cos(phi), z = sin(theta) sin(phi)`).
    pub fn from_equirectangular_rgb(
        width: u32,
        height: u32,
        texels: Vec<[f32; 3]>,
        radiance_scale: Vec3,
    ) -> Result<Self, String> {
        if width == 0 || height == 0 {
            return Err("environment map width and height must be > 0".into());
        }
        let expected = (width as usize)
            .checked_mul(height as usize)
            .ok_or_else(|| "environment map dimensions overflow".to_string())?;
        if texels.len() != expected {
            return Err(format!(
                "environment map texel count {} != {width}x{height} ({expected})",
                texels.len()
            ));
        }

        let w = width as usize;
        let h = height as usize;
        let mut marginal_cdf = vec![0.0_f64; h + 1];
        let mut conditional_cdfs = vec![0.0_f64; h * (w + 1)];
        let mut row_weights = vec![0.0_f64; h];

        let mut total_weight = 0.0_f64;
        for y in 0..h {
            let theta = ((y as f64) + 0.5) / (h as f64) * PI;
            let sin_theta = theta.sin().max(1e-8);
            let cond_off = y * (w + 1);
            let mut row_sum = 0.0_f64;

            for x in 0..w {
                let rgb = texels[y * w + x];
                let rad = Vec3::new(
                    f64::from(rgb[0]).max(0.0) * radiance_scale.x.max(0.0),
                    f64::from(rgb[1]).max(0.0) * radiance_scale.y.max(0.0),
                    f64::from(rgb[2]).max(0.0) * radiance_scale.z.max(0.0),
                );
                let lum = if rad.is_finite() {
                    rad.luminance().max(0.0)
                } else {
                    0.0
                };
                let weight = lum * sin_theta;
                row_sum += weight;
                conditional_cdfs[cond_off + x + 1] = row_sum;
            }

            row_weights[y] = row_sum;
            total_weight += row_sum;
            marginal_cdf[y + 1] = total_weight;

            if row_sum > 0.0 {
                let inv_row = 1.0 / row_sum;
                for x in 1..=w {
                    conditional_cdfs[cond_off + x] *= inv_row;
                }
                conditional_cdfs[cond_off + w] = 1.0;
            } else {
                // Uniform fallback along zero-luminance rows
                for x in 1..=w {
                    conditional_cdfs[cond_off + x] = (x as f64) / (w as f64);
                }
            }
        }

        if total_weight > 0.0 {
            let inv_tot = 1.0 / total_weight;
            for item in marginal_cdf.iter_mut().take(h + 1).skip(1) {
                *item *= inv_tot;
            }
            marginal_cdf[h] = 1.0;
        } else {
            for (y, item) in marginal_cdf.iter_mut().enumerate().take(h + 1).skip(1) {
                *item = (y as f64) / (h as f64);
            }
        }

        Ok(Self {
            width,
            height,
            texels,
            marginal_cdf,
            conditional_cdfs,
            row_weights,
            total_weight,
            radiance_scale,
        })
    }

    /// Decodes an OpenEXR equirectangular HDRI via `mediaio::exr::decode_exr`.
    pub fn from_exr_bytes(
        bytes: &[u8],
        radiance_scale: Vec3,
        limits: &DecodeLimits,
    ) -> Result<Self, String> {
        let exr = decode_exr(bytes, limits).map_err(|e| format!("EXR decode failed: {e}"))?;
        let layer = exr
            .layers
            .first()
            .ok_or_else(|| "EXR contains zero layers".to_string())?;
        let w = layer.width;
        let h = layer.height;
        let n = (w as usize) * (h as usize);

        let extract_ch = |name: &str| -> Option<Vec<f32>> {
            let ch = layer.channels.iter().find(|c| c.name == name)?;
            Some(match &ch.samples {
                ExrSamples::F32Bits(bits) => bits.iter().copied().map(f32::from_bits).collect(),
                ExrSamples::F16Bits(bits) => bits.iter().copied().map(f16_bits_to_f32).collect(),
                ExrSamples::U32(vals) => vals.iter().map(|&v| v as f32).collect(),
            })
        };

        let r = extract_ch("R").or_else(|| extract_ch("Y"));
        let g = extract_ch("G").or_else(|| r.clone());
        let b = extract_ch("B").or_else(|| r.clone());
        let (Some(r), Some(g), Some(b)) = (r, g, b) else {
            return Err("EXR HDRI missing R/G/B (or Y) channels".into());
        };
        if r.len() != n || g.len() != n || b.len() != n {
            return Err("EXR HDRI channel buffer length mismatch".into());
        }

        let mut texels = Vec::with_capacity(n);
        for i in 0..n {
            let rv = if r[i].is_finite() { r[i].max(0.0) } else { 0.0 };
            let gv = if g[i].is_finite() { g[i].max(0.0) } else { 0.0 };
            let bv = if b[i].is_finite() { b[i].max(0.0) } else { 0.0 };
            texels.push([rv, gv, bv]);
        }
        Self::from_equirectangular_rgb(w, h, texels, radiance_scale)
    }

    /// Synthesizes a procedural sky + concentrated sun/softbox HDRI for importance sampling.
    #[must_use]
    pub fn from_procedural_sky(
        width: u32,
        height: u32,
        zenith: Vec3,
        horizon: Vec3,
        sun_dir: Vec3,
        sun_radiance: Vec3,
        sun_half_angle_rad: f64,
    ) -> Self {
        let w = width.max(4) as usize;
        let h = height.max(2) as usize;
        let sun = sun_dir.normalize_checked().unwrap_or(Vec3::new(0.4, 0.85, 0.35));
        let cos_sun = sun_half_angle_rad.clamp(1e-3, 0.5).cos();
        let mut texels = Vec::with_capacity(w * h);

        for y in 0..h {
            let theta = ((y as f64) + 0.5) / (h as f64) * PI;
            let (sin_t, cos_t) = theta.sin_cos();
            for x in 0..w {
                let phi = ((x as f64) + 0.5) / (w as f64) * 2.0 * PI;
                let dir = Vec3::new(sin_t * phi.cos(), cos_t, sin_t * phi.sin());
                let mut rad = if dir.y >= 0.0 {
                    let t = dir.y.clamp(0.0, 1.0).powf(0.6);
                    horizon.lerp(zenith, t)
                } else {
                    horizon * 0.25
                };
                if dir.dot(sun) >= cos_sun {
                    rad += sun_radiance;
                }
                texels.push([rad.x as f32, rad.y as f32, rad.z as f32]);
            }
        }
        Self::from_equirectangular_rgb(w as u32, h as u32, texels, Vec3::ONE)
            .expect("valid procedural sky")
    }

    /// Builds an [`EnvironmentMap`] from a `UsdLux` `DomeLight` specification.
    ///
    /// If `texture_file` resolves to an existing `.exr` file on disk, decodes it via `mediaio::exr`;
    /// otherwise builds a smooth studio dome scaled by `spec.effective_radiance()`.
    #[must_use]
    pub fn from_usd_dome_light(spec: &UsdLightSpec, default_res: (u32, u32)) -> Self {
        let rad = spec.effective_radiance();
        let scale = Vec3::new(
            f64::from(rad[0]).max(0.0),
            f64::from(rad[1]).max(0.0),
            f64::from(rad[2]).max(0.0),
        );
        if let UsdLightKind::DomeLight {
            texture_file: Some(tex_ref),
            ..
        } = &spec.kind
        {
            let candidate = tex_ref
                .resolved_path
                .as_deref()
                .unwrap_or(&tex_ref.asset_path);
            let p = Path::new(candidate);
            if p.is_file()
                && let Ok(bytes) = fs::read(p)
                && let Ok(env) = Self::from_exr_bytes(&bytes, scale, &DecodeLimits::standard_4k())
            {
                return env;
            }
        }

        let (w, h) = (default_res.0.max(8), default_res.1.max(4));
        Self::from_procedural_sky(
            w,
            h,
            scale * 0.85,
            scale * 1.15,
            Vec3::new(0.45, 0.78, 0.42),
            Vec3::ZERO,
            0.05,
        )
    }

    #[must_use]
    pub const fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    #[inline]
    fn dir_to_pixel(&self, dir: Vec3) -> (usize, usize, f64) {
        let d = dir.normalize_checked().unwrap_or(Vec3::new(0.0, 1.0, 0.0));
        let cos_t = d.y.clamp(-1.0, 1.0);
        let theta = cos_t.acos();
        let sin_theta = theta.sin().max(1e-8);
        let mut phi = d.z.atan2(d.x);
        if phi < 0.0 {
            phi += 2.0 * PI;
        }
        let u = (phi / (2.0 * PI)).clamp(0.0, 0.999_999_9);
        let v = (theta / PI).clamp(0.0, 0.999_999_9);
        let x = ((u * f64::from(self.width)) as usize).min(self.width as usize - 1);
        let y = ((v * f64::from(self.height)) as usize).min(self.height as usize - 1);
        (x, y, sin_theta)
    }

    /// Evaluates the piecewise-constant equirectangular radiance at `dir` (consistent with [`Self::pdf`]).
    #[must_use]
    pub fn eval(&self, dir: Vec3) -> Vec3 {
        let (x, y, _) = self.dir_to_pixel(dir);
        let rgb = self.texels[y * (self.width as usize) + x];
        Vec3::new(
            f64::from(rgb[0]).max(0.0) * self.radiance_scale.x.max(0.0),
            f64::from(rgb[1]).max(0.0) * self.radiance_scale.y.max(0.0),
            f64::from(rgb[2]).max(0.0) * self.radiance_scale.z.max(0.0),
        )
    }

    /// Evaluates solid-angle PDF (`1 / sr`) for `dir` matching [`Self::sample`].
    #[must_use]
    pub fn pdf(&self, dir: Vec3) -> f64 {
        let (x, y, sin_theta) = self.dir_to_pixel(dir);
        if self.total_weight <= 0.0 {
            return 1.0 / (4.0 * PI);
        }
        let w = self.width as usize;
        let h = self.height as usize;
        let cond_off = y * (w + 1);
        let p_y = self.row_weights[y] / self.total_weight;
        let p_x = self.conditional_cdfs[cond_off + x + 1] - self.conditional_cdfs[cond_off + x];
        let p_cell = (p_y * p_x).max(0.0);
        let n_cells = (w * h) as f64;
        (p_cell * n_cells) / (2.0 * PI * PI * sin_theta.max(1e-8))
    }

    /// Importance-samples a world-space direction `(dir, radiance, pdf)` from the 2D marginal/conditional CDF.
    #[must_use]
    pub fn sample(&self, u1: f64, u2: f64) -> EnvSample {
        let w = self.width as usize;
        let h = self.height as usize;
        let r1 = u1.clamp(0.0, 0.999_999_999);
        let r2 = u2.clamp(0.0, 0.999_999_999);

        let y = sample_cdf(&self.marginal_cdf, r1).min(h - 1);
        let dy = {
            let lo = self.marginal_cdf[y];
            let hi = self.marginal_cdf[y + 1];
            let span = (hi - lo).max(1e-15);
            ((r1 - lo) / span).clamp(0.0, 1.0)
        };

        let cond_off = y * (w + 1);
        let cond_slice = &self.conditional_cdfs[cond_off..=cond_off + w];
        let x = sample_cdf(cond_slice, r2).min(w - 1);
        let dx = {
            let lo = cond_slice[x];
            let hi = cond_slice[x + 1];
            let span = (hi - lo).max(1e-15);
            ((r2 - lo) / span).clamp(0.0, 1.0)
        };

        let v = ((y as f64) + dy) / (h as f64);
        let u = ((x as f64) + dx) / (w as f64);
        let theta = (v * PI).clamp(1e-6, PI - 1e-6);
        let phi = u * 2.0 * PI;
        let (sin_t, cos_t) = theta.sin_cos();
        let dir = Vec3::new(sin_t * phi.cos(), cos_t, sin_t * phi.sin());

        let rgb = self.texels[y * w + x];
        let radiance = Vec3::new(
            f64::from(rgb[0]).max(0.0) * self.radiance_scale.x.max(0.0),
            f64::from(rgb[1]).max(0.0) * self.radiance_scale.y.max(0.0),
            f64::from(rgb[2]).max(0.0) * self.radiance_scale.z.max(0.0),
        );

        let pdf = if self.total_weight <= 0.0 {
            1.0 / (4.0 * PI)
        } else {
            let p_y = self.row_weights[y] / self.total_weight;
            let p_x = cond_slice[x + 1] - cond_slice[x];
            let p_cell = (p_y * p_x).max(0.0);
            let n_cells = (w * h) as f64;
            (p_cell * n_cells) / (2.0 * PI * PI * sin_t.max(1e-8))
        };

        EnvSample { dir, radiance, pdf }
    }

    /// Summarizes the dome radiance into a `gpu::compute_rt::RtEnvironment`.
    #[must_use]
    pub fn to_rt_environment(&self) -> RtEnvironment {
        let zenith = self.eval(Vec3::new(0.0, 1.0, 0.0));
        let h0 = self.eval(Vec3::new(1.0, 0.05, 0.0));
        let h1 = self.eval(Vec3::new(-1.0, 0.05, 0.0));
        let h2 = self.eval(Vec3::new(0.0, 0.05, 1.0));
        let h3 = self.eval(Vec3::new(0.0, 0.05, -1.0));
        let horizon = (h0 + h1 + h2 + h3) * 0.25;
        RtEnvironment {
            enabled: true,
            zenith: [zenith.x as f32, zenith.y as f32, zenith.z as f32],
            horizon: [horizon.x as f32, horizon.y as f32, horizon.z as f32],
            ..RtEnvironment::default()
        }
    }

    /// Converts this `EnvironmentMap` into a GPU 2D-CDF [`GpuHdriEnvMap`] for hardware/compute RT.
    pub fn to_gpu_hdri(&self) -> Result<GpuHdriEnvMap, String> {
        let pixels: Vec<[f32; 4]> = self
            .texels
            .iter()
            .map(|rgb| {
                [
                    (f64::from(rgb[0]).max(0.0) * self.radiance_scale.x.max(0.0)) as f32,
                    (f64::from(rgb[1]).max(0.0) * self.radiance_scale.y.max(0.0)) as f32,
                    (f64::from(rgb[2]).max(0.0) * self.radiance_scale.z.max(0.0)) as f32,
                    1.0,
                ]
            })
            .collect();
        GpuHdriEnvMap::new(self.width, self.height, pixels)
            .map_err(|e| format!("failed to build GpuHdriEnvMap: {e}"))
    }

    /// Generates a seamless neutral studio HDRI wrap dome with soft key/fill/rim lobes and uniform cyclorama horizon.
    #[must_use]
    pub fn studio_cyclorama_wrap(width: u32, height: u32, bg_linear: [f32; 3]) -> Self {
        let w = width.max(8);
        let h = height.max(4);
        let mut texels = Vec::with_capacity((w as usize) * (h as usize));
        let key_dir = Vec3::new(-0.46, 0.42, 0.78).normalize_checked().unwrap();
        let fill_dir = Vec3::new(0.60, 0.14, 0.78).normalize_checked().unwrap();
        let rim_dir = Vec3::new(0.06, 0.62, -0.78).normalize_checked().unwrap();
        for y in 0..h {
            let v = (f64::from(y) + 0.5) / f64::from(h);
            let theta = v * PI;
            let (sin_t, cos_t) = theta.sin_cos();
            for x in 0..w {
                let u = (f64::from(x) + 0.5) / f64::from(w);
                let phi = u * 2.0 * PI;
                let d = Vec3::new(sin_t * phi.cos(), cos_t, sin_t * phi.sin());
                let key = d.dot(key_dir).max(0.0).powf(10.0) * 1.45;
                let fill = d.dot(fill_dir).max(0.0).powf(6.0) * 0.55;
                let rim = d.dot(rim_dir).max(0.0).powf(12.0) * 0.85;
                // Keep camera-facing negative-Z background dome strictly smooth & seamless around bg_linear
                let lobe_mask = (1.0 - ((-d.z).max(0.0)).powf(2.0) * 0.85).clamp(0.15, 1.0);
                texels.push([
                    bg_linear[0] + ((key * 1.02 + fill * 0.96 + rim * 1.03) * lobe_mask) as f32,
                    bg_linear[1] + ((key * 1.00 + fill * 0.99 + rim * 1.01) * lobe_mask) as f32,
                    bg_linear[2] + ((key * 0.97 + fill * 1.02 + rim * 0.98) * lobe_mask) as f32,
                ]);
            }
        }
        Self::from_equirectangular_rgb(w, h, texels, Vec3::ONE)
            .expect("studio_cyclorama_wrap valid")
    }
}

fn sample_cdf(cdf: &[f64], u: f64) -> usize {
    let mut lo = 0_usize;
    let mut hi = cdf.len().saturating_sub(2);
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        if cdf[mid] <= u {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    lo
}

fn f16_bits_to_f32(bits: u16) -> f32 {
    let sign = u32::from((bits >> 15) & 1) << 31;
    let exp = u32::from((bits >> 10) & 0x1f);
    let mant = u32::from(bits & 0x03ff);
    let out_bits = if exp == 0 {
        if mant == 0 {
            sign
        } else {
            let mut e = 127_u32 - 14;
            let mut m = mant;
            while (m & 0x0400) == 0 {
                m <<= 1;
                e -= 1;
            }
            sign | (e << 23) | ((m & 0x03ff) << 13)
        }
    } else if exp == 0x1f {
        sign | 0x7f80_0000 | (mant << 13)
    } else {
        sign | ((exp + (127 - 15)) << 23) | (mant << 13)
    };
    f32::from_bits(out_bits)
}
