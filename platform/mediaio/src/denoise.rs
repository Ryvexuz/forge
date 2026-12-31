//! Shared feature-guided HDR denoiser and dynamic Intel Open Image Denoise (OIDN) loader (Section 9).
//!
//! Provides:
//! - [`ImageDenoiser`] trait operating on linear HDR `RGBA32F` beauty images with optional
//!   albedo + normal AOVs and temporal variance / history buffers.
//! - [`JointATrousDenoiser`]: pure-Rust multi-pass feature-guided Joint À-Trous + temporal
//!   variance-guided denoiser preserving sharp albedo textures, normal creases, and fine strands.
//! - [`OidnDenoiser`]: dynamic C-ABI loader over `foundation::dynlib::DynLib` for Apache-2.0
//!   Intel Open Image Denoise (`v2.5.1` verified manifest in [`OIDN_VERIFIED_MANIFEST`]).

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use foundation::dynlib::DynLib;
use foundation::native::{NativeLib, NativeLocator};

/// Verified upstream `RenderKit/oidn` release metadata (Apache-2.0, zero GPL).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OidnManifestInfo {
    pub version: &'static str,
    pub license: &'static str,
    pub url: &'static str,
    pub sha256: &'static str,
    pub compressed_bytes: u64,
    pub extracted_bytes: u64,
    pub notes: &'static str,
}

/// Verified metadata for `RenderKit/oidn` v2.5.1 Windows x64 binary bundle.
///
/// Weights for CPU and CUDA/HIP/SYCL are embedded directly inside `OpenImageDenoise_core.dll`
/// (~50.6 MB). Compressed archive is 54.00 MB (< 150 MB), extracted tree is 79.26 MB (34 files),
/// Apache-2.0 with permissive third-party notices (oneTBB Apache-2.0, CUTLASS BSD-3-Clause,
/// PyTorch BSD-3-Clause, pytorch-msssim MIT, Catch2 BSL-1.0, LLVM Apache-2.0-with-LLVM-exception).
pub const OIDN_VERIFIED_MANIFEST: OidnManifestInfo = OidnManifestInfo {
    version: "2.5.1",
    license: "Apache-2.0",
    url: "https://github.com/RenderKit/oidn/releases/download/v2.5.1/oidn-2.5.1.x64.windows.zip",
    sha256: "F11F91BC072A5E3A564515724CB72AB8FCFBC445C84A84C197FF9B16CC01396F",
    compressed_bytes: 56_619_412,
    extracted_bytes: 83_107_719,
    notes: "Includes OpenImageDenoise_core.dll (embedded weights) + CPU, CUDA, HIP, SYCL devices",
};

/// Errors produced by image denoising backends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DenoiseError {
    InvalidInput(String),
    MissingDirectory { path: PathBuf, reason: String },
    LibraryLoad { path: PathBuf, detail: String },
    MissingSymbol { symbol: &'static str, detail: String },
    BackendFailure { code: i32, detail: String },
}

impl fmt::Display for DenoiseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(msg) => write!(f, "denoise invalid input: {msg}"),
            Self::MissingDirectory { path, reason } => {
                write!(f, "OIDN directory missing/invalid at {}: {reason}", path.display())
            }
            Self::LibraryLoad { path, detail } => {
                write!(f, "failed to load OIDN library at {}: {detail}", path.display())
            }
            Self::MissingSymbol { symbol, detail } => {
                write!(f, "missing OIDN symbol `{symbol}`: {detail}")
            }
            Self::BackendFailure { code, detail } => {
                write!(f, "denoiser backend error ({code}): {detail}")
            }
        }
    }
}

impl std::error::Error for DenoiseError {}

/// Stride-aware view over an auxiliary AOV buffer (`RGB32F` or `RGBA32F`).
#[derive(Debug, Clone, Copy)]
pub struct AovBuffer<'a> {
    pub data: &'a [f32],
    /// Number of `f32` elements per pixel (`3` for RGB32F, `4` for RGBA32F).
    pub channels: usize,
}

impl<'a> AovBuffer<'a> {
    /// Wraps a tightly packed `RGB32F` AOV slice (`width * height * 3`).
    #[must_use]
    pub const fn rgb32f(data: &'a [f32]) -> Self {
        Self { data, channels: 3 }
    }

    /// Wraps a tightly packed `RGBA32F` AOV slice (`width * height * 4`).
    #[must_use]
    pub const fn rgba32f(data: &'a [f32]) -> Self {
        Self { data, channels: 4 }
    }

    #[inline]
    fn read_rgb(&self, pixel_idx: usize) -> [f32; 3] {
        let base = pixel_idx * self.channels;
        [self.data[base], self.data[base + 1], self.data[base + 2]]
    }

    fn validate(&self, label: &str, pixels: usize) -> Result<(), DenoiseError> {
        if self.channels != 3 && self.channels != 4 {
            return Err(DenoiseError::InvalidInput(format!(
                "{label} AOV must have 3 or 4 channels, got {}",
                self.channels
            )));
        }
        let expected = pixels
            .checked_mul(self.channels)
            .ok_or_else(|| DenoiseError::InvalidInput(format!("{label} AOV length overflow")))?;
        if self.data.len() != expected {
            return Err(DenoiseError::InvalidInput(format!(
                "{label} AOV len {} != expected {expected}",
                self.data.len()
            )));
        }
        Ok(())
    }
}

/// Input buffers passed to an [`ImageDenoiser`].
#[derive(Debug, Clone, Copy)]
pub struct DenoiseInput<'a> {
    pub width: u32,
    pub height: u32,
    /// Linear HDR `RGBA32F` beauty buffer (`width * height * 4` floats).
    pub beauty_rgba32f: &'a [f32],
    /// Optional linear albedo AOV (`RGB32F` or `RGBA32F`).
    pub albedo: Option<AovBuffer<'a>>,
    /// Optional unit normal AOV (`RGB32F` or `RGBA32F`).
    pub normal: Option<AovBuffer<'a>>,
    /// Optional per-pixel scalar variance estimate (`width * height` floats).
    pub temporal_variance: Option<&'a [f32]>,
    /// Optional previous-frame denoised `RGBA32F` buffer for temporal accumulation.
    pub prev_denoised_rgba32f: Option<&'a [f32]>,
}

impl<'a> DenoiseInput<'a> {
    /// Creates a minimal `DenoiseInput` with no auxiliary buffers.
    #[must_use]
    pub const fn beauty_only(width: u32, height: u32, beauty_rgba32f: &'a [f32]) -> Self {
        Self {
            width,
            height,
            beauty_rgba32f,
            albedo: None,
            normal: None,
            temporal_variance: None,
            prev_denoised_rgba32f: None,
        }
    }

    /// Validates all buffer dimensions and lengths before processing.
    pub fn validate(&self) -> Result<usize, DenoiseError> {
        if self.width == 0 || self.height == 0 {
            return Err(DenoiseError::InvalidInput(
                "denoiser image dimensions must be > 0".into(),
            ));
        }
        let pixels = (self.width as usize)
            .checked_mul(self.height as usize)
            .ok_or_else(|| DenoiseError::InvalidInput("pixel count overflow".into()))?;
        let rgba_len = pixels
            .checked_mul(4)
            .ok_or_else(|| DenoiseError::InvalidInput("RGBA buffer length overflow".into()))?;
        if self.beauty_rgba32f.len() != rgba_len {
            return Err(DenoiseError::InvalidInput(format!(
                "beauty_rgba32f len {} != expected {rgba_len}",
                self.beauty_rgba32f.len()
            )));
        }
        if let Some(alb) = &self.albedo {
            alb.validate("albedo", pixels)?;
        }
        if let Some(nrm) = &self.normal {
            nrm.validate("normal", pixels)?;
        }
        if let Some(var) = self.temporal_variance
            && var.len() != pixels
        {
            return Err(DenoiseError::InvalidInput(format!(
                "temporal_variance len {} != expected {pixels}",
                var.len()
            )));
        }
        if let Some(prev) = self.prev_denoised_rgba32f
            && prev.len() != rgba_len
        {
            return Err(DenoiseError::InvalidInput(format!(
                "prev_denoised_rgba32f len {} != expected {rgba_len}",
                prev.len()
            )));
        }
        Ok(pixels)
    }
}

/// Output produced by [`ImageDenoiser::denoise`].
#[derive(Debug, Clone, PartialEq)]
pub struct DenoiseOutput {
    pub width: u32,
    pub height: u32,
    /// Denoised linear HDR `RGBA32F` buffer (`width * height * 4` floats).
    pub rgba32f: Vec<f32>,
    /// Updated per-pixel variance buffer (`width * height` floats) suitable for next frame.
    pub variance: Vec<f32>,
}

/// Common trait implemented by all pure-Rust and native HDR denoisers.
pub trait ImageDenoiser: Send + Sync {
    fn name(&self) -> &'static str;
    fn denoise(&self, input: &DenoiseInput<'_>) -> Result<DenoiseOutput, DenoiseError>;
}

// ============================================================================
// Pure-Rust Feature-Guided Joint À-Trous + Temporal Variance-Guided Denoiser
// ============================================================================

/// Configuration parameters for [`JointATrousDenoiser`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct JointATrousConfig {
    /// Number of À-Trous wavelet passes (`1..=6`, default `5`, step sizes `1, 2, 4, 8, 16`).
    pub iterations: usize,
    /// Luminance / color edge-stopping sensitivity (`phi_color`, default `2.8`).
    pub phi_color: f32,
    /// Albedo edge-stopping sensitivity (`phi_albedo`, default `0.08`). Smaller preserves sharper textures.
    pub phi_albedo: f32,
    /// Normal cosine power (`phi_normal`, default `96.0`). Higher preserves sharper normal edges.
    pub phi_normal: f32,
    /// Temporal history minimum blend factor (`alpha_min`, default `0.15`) when history is provided.
    pub temporal_alpha_min: f32,
    /// Enable 3x3 feature-aware firefly spike clamping before wavelet filtering.
    pub suppress_fireflies: bool,
    /// Enable irradiance demodulation by albedo on diffuse energy before filtering.
    pub demodulate_albedo: bool,
}

impl Default for JointATrousConfig {
    fn default() -> Self {
        Self {
            iterations: 5,
            phi_color: 2.8,
            phi_albedo: 0.08,
            phi_normal: 96.0,
            temporal_alpha_min: 0.15,
            suppress_fireflies: true,
            demodulate_albedo: false,
        }
    }
}

/// Pure-Rust multi-threaded Feature-Guided Joint À-Trous + Temporal Variance-Guided Denoiser.
///
/// Combines variance-guided temporal clamping/accumulation, 3x3 feature-aware firefly
/// suppression, and a 5-level $B_3$-spline À-Trous wavelet filter with joint luminance,
/// albedo, and normal edge-stopping weights.
#[derive(Debug, Clone)]
pub struct JointATrousDenoiser {
    pub config: JointATrousConfig,
}

impl Default for JointATrousDenoiser {
    fn default() -> Self {
        Self::new(JointATrousConfig::default())
    }
}

impl JointATrousDenoiser {
    #[must_use]
    pub const fn new(config: JointATrousConfig) -> Self {
        Self { config }
    }
}

#[inline]
fn luma_hdr(rgb: [f32; 3]) -> f32 {
    (0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2]).max(0.0)
}

#[inline]
fn safe_finite_rgb(r: f32, g: f32, b: f32) -> [f32; 3] {
    [
        if r.is_finite() { r.max(0.0) } else { 0.0 },
        if g.is_finite() { g.max(0.0) } else { 0.0 },
        if b.is_finite() { b.max(0.0) } else { 0.0 },
    ]
}

fn precompute_normals(input: &DenoiseInput<'_>, pixels: usize) -> Option<Vec<[f32; 3]>> {
    input.normal.map(|nrm| {
        let mut out = Vec::with_capacity(pixels);
        for i in 0..pixels {
            let v = nrm.read_rgb(i);
            let len2 = v[0] * v[0] + v[1] * v[1] + v[2] * v[2];
            if len2 > 1e-12 && len2.is_finite() {
                let inv = len2.sqrt().recip();
                out.push([v[0] * inv, v[1] * inv, v[2] * inv]);
            } else {
                out.push([0.0, 0.0, 0.0]);
            }
        }
        out
    })
}

fn precompute_albedos(input: &DenoiseInput<'_>, pixels: usize) -> Option<Vec<[f32; 3]>> {
    input.albedo.map(|alb| {
        let mut out = Vec::with_capacity(pixels);
        for i in 0..pixels {
            let v = alb.read_rgb(i);
            out.push([
                if v[0].is_finite() { v[0].max(0.0) } else { 0.0 },
                if v[1].is_finite() { v[1].max(0.0) } else { 0.0 },
                if v[2].is_finite() { v[2].max(0.0) } else { 0.0 },
            ]);
        }
        out
    })
}

impl ImageDenoiser for JointATrousDenoiser {
    fn name(&self) -> &'static str {
        "JointATrousDenoiser"
    }

    fn denoise(&self, input: &DenoiseInput<'_>) -> Result<DenoiseOutput, DenoiseError> {
        let pixels = input.validate()?;
        let w = input.width as usize;
        let h = input.height as usize;

        let normals = precompute_normals(input, pixels);
        let albedos = precompute_albedos(input, pixels);

        let mut curr = Vec::with_capacity(pixels);
        let mut alphas = Vec::with_capacity(pixels);
        for i in 0..pixels {
            let base = i * 4;
            let rgb = safe_finite_rgb(
                input.beauty_rgba32f[base],
                input.beauty_rgba32f[base + 1],
                input.beauty_rgba32f[base + 2],
            );
            let a = if input.beauty_rgba32f[base + 3].is_finite() {
                input.beauty_rgba32f[base + 3]
            } else {
                1.0
            };
            curr.push(rgb);
            alphas.push(a);
        }

        // Optional irradiance demodulation so sharp albedo textures stay crisp.
        const DEMOD_EPS: f32 = 0.025;
        if self.config.demodulate_albedo
            && let Some(alb) = &albedos
        {
            for i in 0..pixels {
                curr[i][0] /= alb[i][0].max(DEMOD_EPS);
                curr[i][1] /= alb[i][1].max(DEMOD_EPS);
                curr[i][2] /= alb[i][2].max(DEMOD_EPS);
            }
        }

        // Step 1: Feature-aware 3x3 firefly suppression + initial local variance estimation.
        let mut var = vec![0.0_f32; pixels];
        let mut prefiltered = curr.clone();
        let phi_a_sq = (self.config.phi_albedo.max(1e-4)).powi(2);

        for y in 0..h {
            for x in 0..w {
                let idx = y * w + x;
                let mut lumas = [0.0_f32; 9];
                let mut count = 0_usize;
                let mut sum_rgb = [0.0_f32; 3];
                let mut w_sum = 0.0_f32;

                for dy in -1_isize..=1 {
                    let ny = y as isize + dy;
                    if ny < 0 || ny >= h as isize {
                        continue;
                    }
                    for dx in -1_isize..=1 {
                        let nx = x as isize + dx;
                        if nx < 0 || nx >= w as isize {
                            continue;
                        }
                        let q = (ny as usize) * w + (nx as usize);
                        let mut fw = 1.0_f32;
                        if let Some(alb) = &albedos {
                            let da0 = alb[idx][0] - alb[q][0];
                            let da1 = alb[idx][1] - alb[q][1];
                            let da2 = alb[idx][2] - alb[q][2];
                            let d2 = da0 * da0 + da1 * da1 + da2 * da2;
                            fw *= (-d2 / phi_a_sq).exp();
                        }
                        if let Some(nrm) = &normals {
                            let dot = (nrm[idx][0] * nrm[q][0]
                                + nrm[idx][1] * nrm[q][1]
                                + nrm[idx][2] * nrm[q][2])
                                .max(0.0);
                            fw *= dot.powf(self.config.phi_normal * 0.5);
                        }
                        if fw > 0.05 || q == idx {
                            let l = luma_hdr(curr[q]);
                            lumas[count] = l;
                            count += 1;
                            if q != idx {
                                sum_rgb[0] += fw * curr[q][0];
                                sum_rgb[1] += fw * curr[q][1];
                                sum_rgb[2] += fw * curr[q][2];
                                w_sum += fw;
                            }
                        }
                    }
                }

                let mut mean_l = 0.0_f32;
                for &v in &lumas[..count] {
                    mean_l += v;
                }
                mean_l /= count.max(1) as f32;
                let mut var_l = 0.0_f32;
                for &v in &lumas[..count] {
                    let d = v - mean_l;
                    var_l += d * d;
                }
                var_l /= count.max(1) as f32;

                var[idx] = if let Some(ext_var) = input.temporal_variance {
                    ext_var[idx].max(0.0).max(var_l * 0.25)
                } else {
                    var_l
                };

                if self.config.suppress_fireflies && count >= 4 && w_sum > 1e-4 {
                    let slice = &mut lumas[..count];
                    slice.sort_by(f32::total_cmp);
                    let med = slice[count / 2];
                    let my_l = luma_hdr(curr[idx]);
                    let dev = (slice[count - 1] - slice[0]).max(0.01);
                    // Clamp extreme isolated spikes far above feature-compatible neighborhood.
                    let cap = med * 2.5 + dev * 0.75 + 0.15;
                    if my_l > cap && my_l > 1e-5 {
                        let scale = cap / my_l;
                        prefiltered[idx] = [
                            curr[idx][0] * scale,
                            curr[idx][1] * scale,
                            curr[idx][2] * scale,
                        ];
                    }
                }
            }
        }
        curr = prefiltered;

        // Step 2: Temporal variance-guided accumulation when previous denoised history is supplied.
        if let Some(prev) = input.prev_denoised_rgba32f {
            let alpha_min = self.config.temporal_alpha_min.clamp(0.05, 1.0);
            for y in 0..h {
                for x in 0..w {
                    let idx = y * w + x;
                    let mut mean = [0.0_f32; 3];
                    let mut m2 = [0.0_f32; 3];
                    let mut cnt = 0.0_f32;
                    for dy in -1_isize..=1 {
                        let ny = (y as isize + dy).clamp(0, (h - 1) as isize) as usize;
                        for dx in -1_isize..=1 {
                            let nx = (x as isize + dx).clamp(0, (w - 1) as isize) as usize;
                            let q = ny * w + nx;
                            let c = curr[q];
                            for ch in 0..3 {
                                mean[ch] += c[ch];
                                m2[ch] += c[ch] * c[ch];
                            }
                            cnt += 1.0;
                        }
                    }
                    let inv_c = 1.0 / cnt;
                    let pbase = idx * 4;
                    let mut prev_rgb = safe_finite_rgb(prev[pbase], prev[pbase + 1], prev[pbase + 2]);
                    if self.config.demodulate_albedo
                        && let Some(alb) = &albedos
                    {
                        prev_rgb[0] /= alb[idx][0].max(DEMOD_EPS);
                        prev_rgb[1] /= alb[idx][1].max(DEMOD_EPS);
                        prev_rgb[2] /= alb[idx][2].max(DEMOD_EPS);
                    }

                    // Variance-clipped history clamp prevents ghosting across lighting changes.
                    let gamma = 2.0_f32;
                    let mut clamp_dist = 0.0_f32;
                    for ch in 0..3 {
                        let mu = mean[ch] * inv_c;
                        let sd = (m2[ch] * inv_c - mu * mu).max(0.0).sqrt();
                        let clamped = prev_rgb[ch].clamp(mu - gamma * sd, mu + gamma * sd);
                        clamp_dist += (prev_rgb[ch] - clamped).abs();
                        prev_rgb[ch] = clamped;
                    }

                    // Trust history more when current variance is high and history agrees with neighborhood.
                    let curr_var = var[idx];
                    let prev_var = input
                        .temporal_variance
                        .map_or(curr_var * 0.25, |tv| tv[idx].max(0.0));
                    let disocc = (clamp_dist * 2.0).clamp(0.0, 1.0 - alpha_min);
                    let blend = (alpha_min + disocc).clamp(alpha_min, 1.0);
                    for ch in 0..3 {
                        curr[idx][ch] = prev_rgb[ch] * (1.0 - blend) + curr[idx][ch] * blend;
                    }
                    var[idx] = (blend * blend * curr_var + (1.0 - blend) * (1.0 - blend) * prev_var)
                        .max(curr_var * 0.35);
                }
            }
        }

        // Step 3: Multi-pass Feature-Guided Joint À-Trous Wavelet filter.
        const KERNEL_1D: [f32; 5] = [1.0 / 16.0, 1.0 / 4.0, 3.0 / 8.0, 1.0 / 4.0, 1.0 / 16.0];
        let iters = self.config.iterations.clamp(1, 6);
        let pool = threads::Pool::shared();

        let mut next_rgb = vec![[0.0_f32; 3]; pixels];
        let mut next_var = vec![0.0_f32; pixels];

        for level in 0..iters {
            let step = 1_isize << level;
            let phi_c = self.config.phi_color.max(1e-4);
            let phi_n = self.config.phi_normal.max(1.0);

            // Pre-compute 3x3 smoothed variance guide for stable edge-stopping.
            let mut gauss_var = vec![0.0_f32; pixels];
            for y in 0..h {
                for x in 0..w {
                    let mut sum_v = 0.0_f32;
                    let mut sum_w = 0.0_f32;
                    for dy in -1_isize..=1 {
                        let ny = (y as isize + dy).clamp(0, (h - 1) as isize) as usize;
                        for dx in -1_isize..=1 {
                            let nx = (x as isize + dx).clamp(0, (w - 1) as isize) as usize;
                            let gw = if dx == 0 && dy == 0 {
                                0.25
                            } else if dx == 0 || dy == 0 {
                                0.125
                            } else {
                                0.0625
                            };
                            sum_v += gw * var[ny * w + nx];
                            sum_w += gw;
                        }
                    }
                    gauss_var[y * w + x] = sum_v / sum_w;
                }
            }

            let curr_ref = &curr;
            let var_ref = &var;
            let gvar_ref = &gauss_var;
            let alb_ref = albedos.as_deref();
            let nrm_ref = normals.as_deref();

            let next_rgb_ptr = next_rgb.as_mut_ptr() as usize;
            let next_var_ptr = next_var.as_mut_ptr() as usize;

            pool.parallel_for(h, move |y| {
                // SAFETY: Each worker owns a distinct row `y` of `next_rgb` (`y < h`) and `parallel_for` joins before returning.
                let row_rgb = unsafe {
                    std::slice::from_raw_parts_mut((next_rgb_ptr as *mut [f32; 3]).add(y * w), w)
                };
                // SAFETY: Each worker owns a distinct row `y` of `next_var` (`y < h`) and `parallel_for` joins before returning.
                let row_var = unsafe {
                    std::slice::from_raw_parts_mut((next_var_ptr as *mut f32).add(y * w), w)
                };

                for x in 0..w {
                    let p = y * w + x;
                    let p_rgb = curr_ref[p];
                    let p_luma = luma_hdr(p_rgb);
                    let sigma_l = (gvar_ref[p].max(0.0)).sqrt();
                    let denom_l = (phi_c * sigma_l + 1e-4).max(1e-4);

                    let mut acc_rgb = [0.0_f32; 3];
                    let mut acc_var = 0.0_f32;
                    let mut sum_w = 0.0_f32;

                    for (ky_i, &ky) in KERNEL_1D.iter().enumerate() {
                        let oy = (ky_i as isize - 2) * step;
                        let qy = y as isize + oy;
                        if qy < 0 || qy >= h as isize {
                            continue;
                        }
                        let qy_u = qy as usize;
                        for (kx_i, &kx) in KERNEL_1D.iter().enumerate() {
                            let ox = (kx_i as isize - 2) * step;
                            let qx = x as isize + ox;
                            if qx < 0 || qx >= w as isize {
                                continue;
                            }
                            let q = qy_u * w + (qx as usize);
                            let h_w = kx * ky;

                            let mut w_edge = 1.0_f32;

                            // Luminance + mild chromatic edge-stopping
                            let q_rgb = curr_ref[q];
                            let q_luma = luma_hdr(q_rgb);
                            let dl = (p_luma - q_luma).abs() / denom_l;
                            let w_luma = (-dl).exp();
                            w_edge *= w_luma;

                            if let Some(alb) = alb_ref {
                                let da0 = alb[p][0] - alb[q][0];
                                let da1 = alb[p][1] - alb[q][1];
                                let da2 = alb[p][2] - alb[q][2];
                                let d2 = da0 * da0 + da1 * da1 + da2 * da2;
                                w_edge *= (-d2 / phi_a_sq).exp();
                            }

                            if let Some(nrm) = nrm_ref {
                                let np = nrm[p];
                                let nq = nrm[q];
                                let n_len = np[0] * np[0] + np[1] * np[1] + np[2] * np[2];
                                if n_len > 0.5 {
                                    let dot = (np[0] * nq[0] + np[1] * nq[1] + np[2] * nq[2])
                                        .clamp(0.0, 1.0);
                                    w_edge *= dot.powf(phi_n);
                                }
                            }

                            let w_tot = h_w * w_edge;
                            acc_rgb[0] += w_tot * q_rgb[0];
                            acc_rgb[1] += w_tot * q_rgb[1];
                            acc_rgb[2] += w_tot * q_rgb[2];
                            acc_var += w_tot * w_tot * var_ref[q];
                            sum_w += w_tot;
                        }
                    }

                    if sum_w > 1e-8 {
                        let inv_w = 1.0 / sum_w;
                        row_rgb[x] = [acc_rgb[0] * inv_w, acc_rgb[1] * inv_w, acc_rgb[2] * inv_w];
                        row_var[x] = acc_var * inv_w * inv_w;
                    } else {
                        row_rgb[x] = p_rgb;
                        row_var[x] = var_ref[p];
                    }
                }
            }).map_err(|idx| DenoiseError::BackendFailure {
                code: -1,
                detail: format!("JointATrous worker panicked at row {idx}"),
            })?;

            std::mem::swap(&mut curr, &mut next_rgb);
            std::mem::swap(&mut var, &mut next_var);
        }

        // Remodulate albedo if irradiance demodulation was enabled.
        if self.config.demodulate_albedo
            && let Some(alb) = &albedos
        {
            for i in 0..pixels {
                curr[i][0] *= alb[i][0].max(DEMOD_EPS);
                curr[i][1] *= alb[i][1].max(DEMOD_EPS);
                curr[i][2] *= alb[i][2].max(DEMOD_EPS);
            }
        }

        let mut rgba32f = Vec::with_capacity(pixels * 4);
        for i in 0..pixels {
            rgba32f.push(curr[i][0]);
            rgba32f.push(curr[i][1]);
            rgba32f.push(curr[i][2]);
            rgba32f.push(alphas[i]);
        }

        Ok(DenoiseOutput {
            width: input.width,
            height: input.height,
            rgba32f,
            variance: var,
        })
    }
}

// ============================================================================
// Dynamic Intel Open Image Denoise (OIDN) Loader via `foundation::dynlib::DynLib`
// ============================================================================

/// Preferred execution device for [`OidnDenoiser`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OidnDevicePreference {
    Auto,
    Cpu,
    Cuda,
}

/// Filter quality preset mapped to `OIDNQuality`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OidnQuality {
    Default,
    Fast,
    Balanced,
    High,
}

/// Configuration for [`OidnDenoiser`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OidnConfig {
    pub device: OidnDevicePreference,
    pub quality: OidnQuality,
    /// Hint to OIDN that auxiliary albedo/normal AOVs are noise-free (`"cleanAux"`).
    pub clean_aux: bool,
}

impl Default for OidnConfig {
    fn default() -> Self {
        Self {
            device: OidnDevicePreference::Auto,
            quality: OidnQuality::High,
            clean_aux: true,
        }
    }
}

#[allow(non_camel_case_types)]
mod oidn_ffi {
    use super::*;

    pub const OIDN_DEVICE_TYPE_DEFAULT: c_int = 0;
    pub const OIDN_DEVICE_TYPE_CPU: c_int = 1;
    pub const OIDN_DEVICE_TYPE_CUDA: c_int = 3;

    pub const OIDN_FORMAT_FLOAT3: c_int = 3;
    pub const OIDN_QUALITY_DEFAULT: c_int = 0;
    pub const OIDN_QUALITY_FAST: c_int = 4;
    pub const OIDN_QUALITY_BALANCED: c_int = 5;
    pub const OIDN_QUALITY_HIGH: c_int = 6;

    pub const OIDN_ERROR_NONE: c_int = 0;
}

struct OidnApi {
    get_num_physical_devices: unsafe extern "C" fn() -> c_int,
    get_physical_device_string: unsafe extern "C" fn(c_int, *const c_char) -> *const c_char,
    is_cpu_supported: unsafe extern "C" fn() -> bool,
    is_cuda_supported: unsafe extern "C" fn(c_int) -> bool,
    new_device: unsafe extern "C" fn(c_int) -> *mut c_void,
    commit_device: unsafe extern "C" fn(*mut c_void),
    release_device: unsafe extern "C" fn(*mut c_void),
    get_device_error: unsafe extern "C" fn(*mut c_void, *mut *const c_char) -> c_int,
    new_buffer: unsafe extern "C" fn(*mut c_void, usize) -> *mut c_void,
    write_buffer: unsafe extern "C" fn(*mut c_void, usize, usize, *const c_void),
    read_buffer: unsafe extern "C" fn(*mut c_void, usize, usize, *mut c_void),
    release_buffer: unsafe extern "C" fn(*mut c_void),
    new_filter: unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void,
    release_filter: unsafe extern "C" fn(*mut c_void),
    set_filter_image: unsafe extern "C" fn(
        *mut c_void,
        *const c_char,
        *mut c_void,
        c_int,
        usize,
        usize,
        usize,
        usize,
        usize,
    ),
    set_filter_bool: unsafe extern "C" fn(*mut c_void, *const c_char, bool),
    set_filter_int: unsafe extern "C" fn(*mut c_void, *const c_char, c_int),
    commit_filter: unsafe extern "C" fn(*mut c_void),
    execute_filter: unsafe extern "C" fn(*mut c_void),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct OidnFilterKey {
    width: u32,
    height: u32,
    has_albedo: bool,
    has_normal: bool,
    clean_aux: bool,
    quality: OidnQuality,
}

struct OidnCachedFilter {
    key: OidnFilterKey,
    pixels: usize,
    byte_size: usize,
    color_buf: OidnBufferGuard,
    out_buf: OidnBufferGuard,
    albedo_buf: Option<OidnBufferGuard>,
    normal_buf: Option<OidnBufferGuard>,
    filter: OidnFilterGuard,
    color_scratch: Vec<f32>,
    albedo_scratch: Vec<f32>,
    normal_scratch: Vec<f32>,
    out_scratch: Vec<f32>,
}

struct OidnDeviceHandle {
    ptr: *mut c_void,
    release: unsafe extern "C" fn(*mut c_void),
    // Must drop cached filter/buffers BEFORE `oidnReleaseDevice(ptr)`.
    cached: Option<OidnCachedFilter>,
}

// SAFETY: `OidnDenoiser` serializes access to its `OIDNDevice` via `Mutex`.
unsafe impl Send for OidnDeviceHandle {}

impl Drop for OidnDeviceHandle {
    fn drop(&mut self) {
        self.cached = None;
        if !self.ptr.is_null() {
            // SAFETY: Valid `OIDNDevice` created by `oidnNewDevice` and not yet released.
            unsafe { (self.release)(self.ptr) };
            self.ptr = std::ptr::null_mut();
        }
    }
}

struct OidnBufferGuard {
    ptr: *mut c_void,
    release: unsafe extern "C" fn(*mut c_void),
}

impl Drop for OidnBufferGuard {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: Valid `OIDNBuffer` created by `oidnNewBuffer`.
            unsafe { (self.release)(self.ptr) };
            self.ptr = std::ptr::null_mut();
        }
    }
}

struct OidnFilterGuard {
    ptr: *mut c_void,
    release: unsafe extern "C" fn(*mut c_void),
}

impl Drop for OidnFilterGuard {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: Valid `OIDNFilter` created by `oidnNewFilter`.
            unsafe { (self.release)(self.ptr) };
            self.ptr = std::ptr::null_mut();
        }
    }
}

/// Dynamically loaded Intel Open Image Denoise backend via `foundation::dynlib::DynLib`.
pub struct OidnDenoiser {
    // Keep the loaded OIDN module (and its TBB/CUDA runtimes) mapped for process lifetime so
    // `FreeLibrary` cannot unload active worker-pool code while background threads exist.
    _lib: &'static DynLib,
    api: OidnApi,
    device: Mutex<OidnDeviceHandle>,
    config: OidnConfig,
    bin_dir: PathBuf,
    device_description: String,
}

// SAFETY: `OidnDenoiser` owns a `DynLib` (`Send + Sync`) and protects `OIDNDevice` calls behind a `Mutex`.
unsafe impl Send for OidnDenoiser {}
// SAFETY: `OidnDenoiser` serializes all `OIDNDevice` access behind `Mutex`.
unsafe impl Sync for OidnDenoiser {}

#[cfg(windows)]
const OIDN_LIB_CANDIDATES: &[&str] = &["OpenImageDenoise.dll"];
#[cfg(target_os = "linux")]
const OIDN_LIB_CANDIDATES: &[&str] = &["libOpenImageDenoise.so.2", "libOpenImageDenoise.so"];
#[cfg(target_os = "macos")]
const OIDN_LIB_CANDIDATES: &[&str] = &["libOpenImageDenoise.2.dylib", "libOpenImageDenoise.dylib"];

#[cfg(windows)]
const OIDN_SUBDIR_CANDIDATES: &[&str] = &["", "bin", "lib"];
#[cfg(not(windows))]
const OIDN_SUBDIR_CANDIDATES: &[&str] = &["", "lib", "bin", "lib64"];

fn resolve_oidn_lib_in_dir(dir: &Path) -> Result<(PathBuf, &'static str), DenoiseError> {
    if dir.as_os_str().is_empty() || !dir.is_dir() {
        return Err(DenoiseError::MissingDirectory {
            path: dir.to_path_buf(),
            reason: "directory does not exist".into(),
        });
    }
    for sub in OIDN_SUBDIR_CANDIDATES {
        let candidate_dir = if sub.is_empty() {
            dir.to_path_buf()
        } else {
            dir.join(sub)
        };
        if !candidate_dir.is_dir() {
            continue;
        }
        for &lib_name in OIDN_LIB_CANDIDATES {
            if candidate_dir.join(lib_name).is_file() {
                return Ok((candidate_dir, lib_name));
            }
        }
    }
    Err(DenoiseError::MissingDirectory {
        path: dir.to_path_buf(),
        reason: format!(
            "missing OIDN shared library ({OIDN_LIB_CANDIDATES:?}) in {OIDN_SUBDIR_CANDIDATES:?}"
        ),
    })
}

fn load_symbol<T: Copy>(lib: &DynLib, name: &'static str) -> Result<T, DenoiseError> {
    // SAFETY: Caller specifies exact C-ABI signature matching `OpenImageDenoise/oidn.h`.
    unsafe { lib.symbol_str(name) }.map_err(|e| DenoiseError::MissingSymbol {
        symbol: name,
        detail: e.to_string(),
    })
}

fn cstr_ptr_to_string(ptr: *const c_char) -> String {
    if ptr.is_null() {
        return String::new();
    }
    // SAFETY: OIDN returns static/device-owned NUL-terminated UTF-8 strings.
    unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned()
}

impl OidnDenoiser {
    /// Discovers OIDN strictly via `foundation::native` (`FORGE_OIDN_DIR`, `FORGE_NATIVE_ROOT`, or `forge.toml`).
    pub fn discover(config: OidnConfig) -> Result<Self, DenoiseError> {
        let dir = foundation::native::resolve_from_manifest_or_cwd(
            NativeLib::Oidn,
            option_env!("CARGO_MANIFEST_DIR"),
        )
        .map_err(|e| DenoiseError::MissingDirectory {
            path: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            reason: e.to_string(),
        })?;
        Self::load_from_dir(&dir, config)
    }

    /// Loads `OpenImageDenoise` dynamically from `dir` (accepting `<root>` containing `lib/` or `bin/`, or the library directory directly).
    pub fn load_from_dir(dir: &Path, config: OidnConfig) -> Result<Self, DenoiseError> {
        let (bin_dir, lib_name) = resolve_oidn_lib_in_dir(dir)?;

        let lib = DynLib::open_in_dir(&bin_dir, lib_name).map_err(|e| {
            DenoiseError::LibraryLoad {
                path: bin_dir.join(lib_name),
                detail: e.to_string(),
            }
        })?;

        let api = OidnApi {
            get_num_physical_devices: load_symbol(&lib, "oidnGetNumPhysicalDevices")?,
            get_physical_device_string: load_symbol(&lib, "oidnGetPhysicalDeviceString")?,
            is_cpu_supported: load_symbol(&lib, "oidnIsCPUDeviceSupported")?,
            is_cuda_supported: load_symbol(&lib, "oidnIsCUDADeviceSupported")?,
            new_device: load_symbol(&lib, "oidnNewDevice")?,
            commit_device: load_symbol(&lib, "oidnCommitDevice")?,
            release_device: load_symbol(&lib, "oidnReleaseDevice")?,
            get_device_error: load_symbol(&lib, "oidnGetDeviceError")?,
            new_buffer: load_symbol(&lib, "oidnNewBuffer")?,
            write_buffer: load_symbol(&lib, "oidnWriteBuffer")?,
            read_buffer: load_symbol(&lib, "oidnReadBuffer")?,
            release_buffer: load_symbol(&lib, "oidnReleaseBuffer")?,
            new_filter: load_symbol(&lib, "oidnNewFilter")?,
            release_filter: load_symbol(&lib, "oidnReleaseFilter")?,
            set_filter_image: load_symbol(&lib, "oidnSetFilterImage")?,
            set_filter_bool: load_symbol(&lib, "oidnSetFilterBool")?,
            set_filter_int: load_symbol(&lib, "oidnSetFilterInt")?,
            commit_filter: load_symbol(&lib, "oidnCommitFilter")?,
            execute_filter: load_symbol(&lib, "oidnExecuteFilter")?,
        };

        let dev_type = match config.device {
            OidnDevicePreference::Auto => oidn_ffi::OIDN_DEVICE_TYPE_DEFAULT,
            OidnDevicePreference::Cpu => oidn_ffi::OIDN_DEVICE_TYPE_CPU,
            OidnDevicePreference::Cuda => oidn_ffi::OIDN_DEVICE_TYPE_CUDA,
        };

        // SAFETY: Query physical devices and create/commit the requested OIDNDevice.
        let (device_ptr, device_description) = unsafe {
            let n_phys = (api.get_num_physical_devices)();
            let cpu_ok = (api.is_cpu_supported)();
            let cuda_ok = (api.is_cuda_supported)(0);
            let mut desc_parts = Vec::new();
            let name_key = CString::new("name").unwrap();
            for id in 0..n_phys {
                let dname = cstr_ptr_to_string((api.get_physical_device_string)(id, name_key.as_ptr()));
                if !dname.is_empty() {
                    desc_parts.push(dname);
                }
            }

            let dev = (api.new_device)(dev_type);
            if dev.is_null() {
                let mut msg: *const c_char = std::ptr::null();
                let code = (api.get_device_error)(std::ptr::null_mut(), &mut msg);
                return Err(DenoiseError::BackendFailure {
                    code,
                    detail: format!(
                        "oidnNewDevice({dev_type}) failed (cpu_ok={cpu_ok}, cuda_ok={cuda_ok}): {}",
                        cstr_ptr_to_string(msg)
                    ),
                });
            }
            (api.commit_device)(dev);
            let mut msg: *const c_char = std::ptr::null();
            let code = (api.get_device_error)(dev, &mut msg);
            if code != oidn_ffi::OIDN_ERROR_NONE {
                (api.release_device)(dev);
                return Err(DenoiseError::BackendFailure {
                    code,
                    detail: cstr_ptr_to_string(msg),
                });
            }

            let summary = format!(
                "pref={:?} cpu={cpu_ok} cuda={cuda_ok} physical=[{}]",
                config.device,
                desc_parts.join(", ")
            );
            (dev, summary)
        };

        let release_device = api.release_device;
        Ok(Self {
            _lib: lib.leak(),
            api,
            device: Mutex::new(OidnDeviceHandle {
                ptr: device_ptr,
                release: release_device,
                cached: None,
            }),
            config,
            bin_dir,
            device_description,
        })
    }

    #[must_use]
    pub fn bin_dir(&self) -> &Path {
        &self.bin_dir
    }

    #[must_use]
    pub fn device_description(&self) -> &str {
        &self.device_description
    }

    fn check_device_error(&self, dev_ptr: *mut c_void) -> Result<(), DenoiseError> {
        let mut msg: *const c_char = std::ptr::null();
        // SAFETY: `dev_ptr` is a valid committed OIDNDevice.
        let code = unsafe { (self.api.get_device_error)(dev_ptr, &mut msg) };
        if code != oidn_ffi::OIDN_ERROR_NONE {
            return Err(DenoiseError::BackendFailure {
                code,
                detail: cstr_ptr_to_string(msg),
            });
        }
        Ok(())
    }
}

fn pack_rgb32f_from_rgba_into(rgba: &[f32], pixels: usize, out: &mut Vec<f32>) {
    out.clear();
    out.reserve(pixels * 3);
    for px in rgba.as_chunks::<4>().0 {
        out.push(if px[0].is_finite() { px[0].max(0.0) } else { 0.0 });
        out.push(if px[1].is_finite() { px[1].max(0.0) } else { 0.0 });
        out.push(if px[2].is_finite() { px[2].max(0.0) } else { 0.0 });
    }
}

fn pack_rgb32f_from_aov_into(aov: AovBuffer<'_>, pixels: usize, out: &mut Vec<f32>) {
    out.clear();
    out.reserve(pixels * 3);
    for i in 0..pixels {
        let rgb = aov.read_rgb(i);
        out.push(if rgb[0].is_finite() { rgb[0] } else { 0.0 });
        out.push(if rgb[1].is_finite() { rgb[1] } else { 0.0 });
        out.push(if rgb[2].is_finite() { rgb[2] } else { 0.0 });
    }
}

impl OidnDenoiser {
    /// Cleans one picture whose albedo and normals have no noise (`clean_aux`) or do, whatever
    /// [`OidnConfig::clean_aux`] says for the others.
    pub fn denoise_with_aux(
        &self,
        input: &DenoiseInput<'_>,
        clean_aux: bool,
    ) -> Result<DenoiseOutput, DenoiseError> {
        let pixels = input.validate()?;
        let w = input.width as usize;
        let h = input.height as usize;
        let byte_size = pixels * 3 * std::mem::size_of::<f32>();
        let key = OidnFilterKey {
            width: input.width,
            height: input.height,
            has_albedo: input.albedo.is_some(),
            has_normal: input.normal.is_some(),
            clean_aux,
            quality: self.config.quality,
        };

        let mut dev_guard = self.device.lock().map_err(|_| DenoiseError::BackendFailure {
            code: -1,
            detail: "OIDN device mutex poisoned".into(),
        })?;
        let dev = dev_guard.ptr;

        let need_rebuild = dev_guard.cached.as_ref().is_none_or(|c| c.key != key);
        if need_rebuild {
            dev_guard.cached = None;
            let alloc_buffer = || -> Result<OidnBufferGuard, DenoiseError> {
                // SAFETY: `dev` is committed and `byte_size > 0`.
                let buf_ptr = unsafe { (self.api.new_buffer)(dev, byte_size) };
                if buf_ptr.is_null() {
                    self.check_device_error(dev)?;
                    return Err(DenoiseError::BackendFailure {
                        code: -1,
                        detail: "oidnNewBuffer returned null".into(),
                    });
                }
                Ok(OidnBufferGuard {
                    ptr: buf_ptr,
                    release: self.api.release_buffer,
                })
            };

            let color_buf = alloc_buffer()?;
            let out_buf = alloc_buffer()?;
            let albedo_buf = if key.has_albedo {
                Some(alloc_buffer()?)
            } else {
                None
            };
            let normal_buf = if key.has_normal {
                Some(alloc_buffer()?)
            } else {
                None
            };

            let rt_name = CString::new("RT").unwrap();
            // SAFETY: `dev` is committed and `"RT"` is a valid filter type string.
            let filter_ptr = unsafe { (self.api.new_filter)(dev, rt_name.as_ptr()) };
            if filter_ptr.is_null() {
                self.check_device_error(dev)?;
                return Err(DenoiseError::BackendFailure {
                    code: -1,
                    detail: "oidnNewFilter(\"RT\") returned null".into(),
                });
            }
            let filter = OidnFilterGuard {
                ptr: filter_ptr,
                release: self.api.release_filter,
            };

            let c_color = CString::new("color").unwrap();
            let c_output = CString::new("output").unwrap();
            let c_albedo = CString::new("albedo").unwrap();
            let c_normal = CString::new("normal").unwrap();
            let c_hdr = CString::new("hdr").unwrap();
            let c_clean_aux = CString::new("cleanAux").unwrap();
            let c_quality = CString::new("quality").unwrap();

            let quality_val = match self.config.quality {
                OidnQuality::Default => oidn_ffi::OIDN_QUALITY_DEFAULT,
                OidnQuality::Fast => oidn_ffi::OIDN_QUALITY_FAST,
                OidnQuality::Balanced => oidn_ffi::OIDN_QUALITY_BALANCED,
                OidnQuality::High => oidn_ffi::OIDN_QUALITY_HIGH,
            };

            // SAFETY: All buffers are kept alive in `OidnCachedFilter` and match `w * h * 3 * f32`.
            unsafe {
                (self.api.set_filter_image)(
                    filter.ptr,
                    c_color.as_ptr(),
                    color_buf.ptr,
                    oidn_ffi::OIDN_FORMAT_FLOAT3,
                    w,
                    h,
                    0,
                    0,
                    0,
                );
                (self.api.set_filter_image)(
                    filter.ptr,
                    c_output.as_ptr(),
                    out_buf.ptr,
                    oidn_ffi::OIDN_FORMAT_FLOAT3,
                    w,
                    h,
                    0,
                    0,
                    0,
                );
                if let Some(ref alb) = albedo_buf {
                    (self.api.set_filter_image)(
                        filter.ptr,
                        c_albedo.as_ptr(),
                        alb.ptr,
                        oidn_ffi::OIDN_FORMAT_FLOAT3,
                        w,
                        h,
                        0,
                        0,
                        0,
                    );
                }
                if let Some(ref nrm) = normal_buf {
                    (self.api.set_filter_image)(
                        filter.ptr,
                        c_normal.as_ptr(),
                        nrm.ptr,
                        oidn_ffi::OIDN_FORMAT_FLOAT3,
                        w,
                        h,
                        0,
                        0,
                        0,
                    );
                }
                (self.api.set_filter_bool)(filter.ptr, c_hdr.as_ptr(), true);
                (self.api.set_filter_bool)(filter.ptr, c_clean_aux.as_ptr(), clean_aux);
                (self.api.set_filter_int)(filter.ptr, c_quality.as_ptr(), quality_val);
                (self.api.commit_filter)(filter.ptr);
            }
            self.check_device_error(dev)?;

            dev_guard.cached = Some(OidnCachedFilter {
                key,
                pixels,
                byte_size,
                color_buf,
                out_buf,
                albedo_buf,
                normal_buf,
                filter,
                color_scratch: Vec::with_capacity(pixels * 3),
                albedo_scratch: if key.has_albedo {
                    Vec::with_capacity(pixels * 3)
                } else {
                    Vec::new()
                },
                normal_scratch: if key.has_normal {
                    Vec::with_capacity(pixels * 3)
                } else {
                    Vec::new()
                },
                out_scratch: vec![0.0_f32; pixels * 3],
            });
        }

        let cached = dev_guard.cached.as_mut().expect("cached filter initialized");
        pack_rgb32f_from_rgba_into(input.beauty_rgba32f, cached.pixels, &mut cached.color_scratch);
        if let Some(alb_aov) = input.albedo {
            pack_rgb32f_from_aov_into(alb_aov, cached.pixels, &mut cached.albedo_scratch);
        }
        if let Some(nrm_aov) = input.normal {
            pack_rgb32f_from_aov_into(nrm_aov, cached.pixels, &mut cached.normal_scratch);
        }

        // SAFETY: Scratch slices have exact `cached.byte_size` bytes matching the OIDN device buffers.
        unsafe {
            (self.api.write_buffer)(
                cached.color_buf.ptr,
                0,
                cached.byte_size,
                cached.color_scratch.as_ptr().cast::<c_void>(),
            );
            if let Some(ref alb_buf) = cached.albedo_buf {
                (self.api.write_buffer)(
                    alb_buf.ptr,
                    0,
                    cached.byte_size,
                    cached.albedo_scratch.as_ptr().cast::<c_void>(),
                );
            }
            if let Some(ref nrm_buf) = cached.normal_buf {
                (self.api.write_buffer)(
                    nrm_buf.ptr,
                    0,
                    cached.byte_size,
                    cached.normal_scratch.as_ptr().cast::<c_void>(),
                );
            }
            (self.api.execute_filter)(cached.filter.ptr);
        }
        self.check_device_error(dev)?;

        // SAFETY: `out_scratch` has `cached.byte_size` writable bytes.
        unsafe {
            (self.api.read_buffer)(
                cached.out_buf.ptr,
                0,
                cached.byte_size,
                cached.out_scratch.as_mut_ptr().cast::<c_void>(),
            );
        }
        self.check_device_error(dev)?;

        let mut rgba32f = Vec::with_capacity(pixels * 4);
        for i in 0..pixels {
            rgba32f.push(cached.out_scratch[i * 3]);
            rgba32f.push(cached.out_scratch[i * 3 + 1]);
            rgba32f.push(cached.out_scratch[i * 3 + 2]);
            rgba32f.push(input.beauty_rgba32f[i * 4 + 3]);
        }

        let variance = input
            .temporal_variance
            .map(<[f32]>::to_vec)
            .unwrap_or_else(|| vec![0.0_f32; pixels]);

        Ok(DenoiseOutput {
            width: input.width,
            height: input.height,
            rgba32f,
            variance,
        })
    }
}

impl ImageDenoiser for OidnDenoiser {
    fn name(&self) -> &'static str {
        "OidnDenoiser"
    }

    fn denoise(&self, input: &DenoiseInput<'_>) -> Result<DenoiseOutput, DenoiseError> {
        self.denoise_with_aux(input, self.config.clean_aux)
    }
}

/// Parameters for albedo- and edge-guided high-frequency detail preservation over OIDN output.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DetailPreservingOidnConfig {
    /// Gain for restoring high-frequency albedo texture modulation smoothed by OIDN (`0.0..=1.0`).
    pub albedo_detail_gain: f32,
    /// Weight for edge-aware crispness blend at strong normal/albedo discontinuities (`0.0..=0.5`).
    pub edge_detail_weight: f32,
    /// Minimum albedo channel floor when estimating local irradiance (`>= 0.02`).
    pub min_albedo_floor: f32,
    /// Maximum allowed irradiance ratio `C / A` before clamping detail injection (protects specular/emissive).
    pub max_irradiance_ratio: f32,
}

impl Default for DetailPreservingOidnConfig {
    fn default() -> Self {
        Self {
            albedo_detail_gain: 0.75,
            edge_detail_weight: 0.0,
            min_albedo_floor: 0.04,
            max_irradiance_ratio: 3.5,
        }
    }
}

/// Restores sub-pixel micro-grain texture and crisp fine-feature contrast smoothed out by OIDN
/// using parallel same-normal irradiance demodulation (`E[C] / E[A]`) guided by clean albedo and
/// normal AOVs, without introducing shadow/geometry boundary halos or raw Monte Carlo noise.
pub fn restore_detail_over_oidn(
    width: u32,
    height: u32,
    noisy_rgba32f: &[f32],
    oidn_rgba32f: &mut [f32],
    albedo: Option<AovBuffer<'_>>,
    normal: Option<AovBuffer<'_>>,
    cfg: DetailPreservingOidnConfig,
) -> Result<(), DenoiseError> {
    let px = (width as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| DenoiseError::InvalidInput("image dimensions overflow".into()))?;
    if width == 0 || height == 0 || noisy_rgba32f.len() != px * 4 || oidn_rgba32f.len() != px * 4 {
        return Err(DenoiseError::InvalidInput(format!(
            "buffer length mismatch for {width}x{height} detail restoration"
        )));
    }
    let Some(albedo_buf) = albedo else {
        return Ok(());
    };

    let w = width as usize;
    let h = height as usize;
    let oidn_copy = oidn_rgba32f.to_vec();

    let gain = cfg.albedo_detail_gain.clamp(0.0, 1.0);
    let edge_w_max = cfg.edge_detail_weight.clamp(0.0, 0.5);
    let floor_a = cfg.min_albedo_floor.max(0.02);
    let max_irr = cfg.max_irradiance_ratio.max(1.0);

    let thread_count = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(1, 16)
        .min(h.max(1));
    let rows_per_chunk = h.div_ceil(thread_count);

    threads::scope(|scope| {
        for (chunk_idx, out_chunk) in oidn_rgba32f.chunks_mut(rows_per_chunk * w * 4).enumerate() {
            let y_start = chunk_idx * rows_per_chunk;
            let chunk_rows = out_chunk.len() / (w * 4);
            let oidn_ref = &oidn_copy;
            let noisy_ref = noisy_rgba32f;
            scope.spawn(move || {
                for local_y in 0..chunk_rows {
                    let y = y_start + local_y;
                    let y0 = y.saturating_sub(1);
                    let y1 = (y + 1).min(h - 1);
                    for x in 0..w {
                        let x0 = x.saturating_sub(1);
                        let x1 = (x + 1).min(w - 1);
                        let idx = y * w + x;
                        let mut out_c = [
                            oidn_ref[idx * 4],
                            oidn_ref[idx * 4 + 1],
                            oidn_ref[idx * 4 + 2],
                        ];

                        if gain > 0.0 {
                            let n0 = normal.map(|n| n.read_rgb(idx));
                            let ac = albedo_buf.read_rgb(idx);

                            // Same-normal neighborhood energy pooling: E[C] / E[A] estimates smooth patch irradiance
                            // accurately even when OIDN blurred across 1-2px dark strands or micro-texture tiles.
                            let mut c_lp = [0.0_f32; 3];
                            let mut a_lp = [0.0_f32; 3];
                            let mut w_sum = 0.0_f32;
                            let mut matched_neighbors = 0_u32;

                            for ny in y0..=y1 {
                                let wy = if ny == y { 2.0_f32 } else { 1.0_f32 };
                                for nx in x0..=x1 {
                                    let wx = if nx == x { 2.0_f32 } else { 1.0_f32 };
                                    let nidx = ny * w + nx;
                                    if let (Some(n_buf), Some(nc)) = (normal, n0) {
                                        let nn = n_buf.read_rgb(nidx);
                                        let dot = nc[0] * nn[0] + nc[1] * nn[1] + nc[2] * nn[2];
                                        if dot < 0.94 {
                                            continue;
                                        }
                                    }
                                    let kw = wx * wy;
                                    let na = albedo_buf.read_rgb(nidx);
                                    for ch in 0..3 {
                                        c_lp[ch] += oidn_ref[nidx * 4 + ch].max(0.0) * kw;
                                        a_lp[ch] += na[ch].max(0.0) * kw;
                                    }
                                    w_sum += kw;
                                    matched_neighbors += 1;
                                }
                            }

                            if matched_neighbors >= 4 && w_sum > 0.0 {
                                let inv_w = 1.0 / w_sum;
                                for ch in 0..3 {
                                    c_lp[ch] *= inv_w;
                                    a_lp[ch] *= inv_w;
                                }
                                let da = [ac[0] - a_lp[0], ac[1] - a_lp[1], ac[2] - a_lp[2]];
                                let da_energy = da[0] * da[0] + da[1] * da[1] + da[2] * da[2];
                                if da_energy > 2e-6 {
                                    let mut exp_dc = [0.0_f32; 3];
                                    let mut oidn_dc = [0.0_f32; 3];
                                    for ch in 0..3 {
                                        let a_safe = a_lp[ch].max(floor_a);
                                        let irr = (c_lp[ch] / a_safe).clamp(0.0, max_irr);
                                        let reliability = ((a_lp[ch] - 0.03) / 0.07).clamp(0.0, 1.0)
                                            * (1.0 - ((c_lp[ch] / a_safe - 1.8) / max_irr).clamp(0.0, 1.0));
                                        exp_dc[ch] = irr * da[ch] * reliability;
                                        oidn_dc[ch] = out_c[ch] - c_lp[ch];
                                    }
                                    let exp_norm2 =
                                        exp_dc[0] * exp_dc[0] + exp_dc[1] * exp_dc[1] + exp_dc[2] * exp_dc[2];
                                    if exp_norm2 > 1e-8 {
                                        let dot_kept = oidn_dc[0] * exp_dc[0]
                                            + oidn_dc[1] * exp_dc[1]
                                            + oidn_dc[2] * exp_dc[2];
                                        let kept_ratio = (dot_kept / exp_norm2).clamp(0.0, 1.0);
                                        // Restore missing micro-grain only where OIDN smoothed >32% of expected albedo detail.
                                        if kept_ratio < 0.68 {
                                            let missing = ((0.68 - kept_ratio) / 0.68) * gain;
                                            for ch in 0..3 {
                                                out_c[ch] = (out_c[ch] + missing * exp_dc[ch]).max(0.0);
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        if edge_w_max > 0.0 {
                            let mut nrm_diff_max = 0.0_f32;
                            if let Some(n_buf) = normal {
                                let nc = n_buf.read_rgb(idx);
                                for ny in y0..=y1 {
                                    for nx in x0..=x1 {
                                        let nn = n_buf.read_rgb(ny * w + nx);
                                        let d = (nn[0] - nc[0]).abs()
                                            + (nn[1] - nc[1]).abs()
                                            + (nn[2] - nc[2]).abs();
                                        if d > nrm_diff_max {
                                            nrm_diff_max = d;
                                        }
                                    }
                                }
                            }
                            if nrm_diff_max > 0.35 {
                                let edge_strength = ((nrm_diff_max - 0.35) / 0.65).clamp(0.0, 1.0);
                                let mut diff_norm2 = 0.0_f32;
                                let mut ref_norm2 = 1e-4_f32;
                                for ch in 0..3 {
                                    let n_val = noisy_ref[idx * 4 + ch];
                                    let d = n_val - out_c[ch];
                                    diff_norm2 += d * d;
                                    ref_norm2 += out_c[ch] * out_c[ch];
                                }
                                let rel_noise = (diff_norm2 / ref_norm2).sqrt();
                                if rel_noise < 0.25 {
                                    let w_blend = edge_w_max * edge_strength * (1.0 - rel_noise / 0.25);
                                    for ch in 0..3 {
                                        let n_val = noisy_ref[idx * 4 + ch];
                                        if n_val.is_finite() {
                                            out_c[ch] =
                                                (out_c[ch] * (1.0 - w_blend) + n_val.max(0.0) * w_blend).max(0.0);
                                        }
                                    }
                                }
                            }
                        }

                        let out_off = (local_y * w + x) * 4;
                        out_chunk[out_off] = out_c[0];
                        out_chunk[out_off + 1] = out_c[1];
                        out_chunk[out_off + 2] = out_c[2];
                    }
                }
            });
        }
    });

    Ok(())
}

/// Backend family chosen by [`DenoiserSelector`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DenoiserBackendKind {
    JointATrous,
    OidnCpu,
    OidnCuda,
}

/// Detected runtime availability of optional native OIDN backends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DenoiserCapabilities {
    pub oidn_staged: bool,
    pub oidn_cpu_supported: bool,
    pub oidn_cuda_supported: bool,
}

/// Workload parameters driving denoiser backend selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DenoiserWorkload {
    pub width: u32,
    pub height: u32,
    pub frame_count: u32,
    pub has_albedo: bool,
    pub has_normal: bool,
    pub has_temporal_history: bool,
    pub prefer_quality: bool,
}

impl DenoiserWorkload {
    #[must_use]
    pub const fn pixel_count(&self) -> u64 {
        (self.width as u64).saturating_mul(self.height as u64)
    }
}

/// Decision returned by [`DenoiserSelector::select`], with amortized cost estimates.
#[derive(Debug, Clone, PartialEq)]
pub struct DenoiserDecision {
    pub backend: DenoiserBackendKind,
    pub reason: String,
    pub estimated_cold_init_ms: f64,
    pub estimated_per_frame_ms: f64,
}

/// Workload-aware selector choosing among `JointATrousDenoiser`, `OidnCpu`, and `OidnCuda`
/// based on pixel count, AOV auxiliary buffers, cold-init vs per-frame amortization, and hardware.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DenoiserSelector {
    capabilities: DenoiserCapabilities,
}

impl DenoiserSelector {
    #[must_use]
    pub const fn new(capabilities: DenoiserCapabilities) -> Self {
        Self { capabilities }
    }

    #[must_use]
    pub const fn capabilities(&self) -> DenoiserCapabilities {
        self.capabilities
    }

    /// Probes optional `NativeLib::Oidn` directory without failing if OIDN is not staged offline.
    #[must_use]
    pub fn probe_runtime() -> Self {
        let start = option_env!("CARGO_MANIFEST_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
        let dir = NativeLocator::discover(&start)
            .ok()
            .and_then(|loc| loc.resolve(NativeLib::Oidn).ok());
        match dir {
            Some(d) => Self::probe_dir(&d),
            None => Self::new(DenoiserCapabilities::default()),
        }
    }

    /// Probes a specific OIDN root/`lib`/`bin` directory for CPU and CUDA runtime support.
    #[must_use]
    pub fn probe_dir(dir: &Path) -> Self {
        let Ok((bin_dir, lib_name)) = resolve_oidn_lib_in_dir(dir) else {
            return Self::new(DenoiserCapabilities::default());
        };
        let Ok(lib) = DynLib::open_in_dir(&bin_dir, lib_name) else {
            return Self::new(DenoiserCapabilities::default());
        };
        let Ok(cpu_fn) = load_symbol::<unsafe extern "C" fn() -> bool>(&lib, "oidnIsCPUDeviceSupported") else {
            return Self::new(DenoiserCapabilities::default());
        };
        let Ok(cuda_fn) = load_symbol::<unsafe extern "C" fn(c_int) -> bool>(&lib, "oidnIsCUDADeviceSupported") else {
            return Self::new(DenoiserCapabilities::default());
        };
        // SAFETY: Both query functions are thread-safe capability checks on the loaded OIDN C-ABI library.
        let (cpu_ok, cuda_ok) = unsafe { (cpu_fn(), cuda_fn(0)) };
        let _ = lib.leak();
        Self::new(DenoiserCapabilities {
            oidn_staged: true,
            oidn_cpu_supported: cpu_ok,
            oidn_cuda_supported: cuda_ok,
        })
    }

    /// Selects the lowest-cost denoiser backend suited for `workload`.
    #[must_use]
    pub fn select(&self, workload: DenoiserWorkload) -> DenoiserDecision {
        let pixels = workload.pixel_count();
        let frames = f64::from(workload.frame_count.max(1));
        let mpix = (pixels as f64) / 1_000_000.0;

        // Cost model anchored to measured Wave 2 Broadsword baselines:
        // - JointATrous: ~0 ms init, ~131 ms / MPix CPU (supports temporal variance reuse natively).
        // - OIDN CPU: ~110 ms cold init + filter commit, ~206 ms / MPix (requires high pixel count or quality mode to amortize).
        // - OIDN CUDA: ~180 ms CUDA device init, ~39 ms / MPix (wins decisively on large frames or multi-frame batches).
        let atrous_frame_ms = (mpix * 131.0).max(1.0);
        let atrous_total_ms = atrous_frame_ms * frames;

        if !self.capabilities.oidn_staged
            || (!self.capabilities.oidn_cpu_supported && !self.capabilities.oidn_cuda_supported)
        {
            return DenoiserDecision {
                backend: DenoiserBackendKind::JointATrous,
                reason: "optional OIDN 2.5.1 runtime is not staged or has no supported device; using built-in JointATrousDenoiser".into(),
                estimated_cold_init_ms: 0.0,
                estimated_per_frame_ms: atrous_frame_ms,
            };
        }

        // Tiny interactive viewports and low-latency temporal previews without high-res AOV quality need stay on JointATrous.
        let tiny_preview = pixels <= 65_536;
        let interactive_temporal =
            workload.has_temporal_history && !workload.prefer_quality && pixels < 262_144;
        let has_full_aux = workload.has_albedo && workload.has_normal;

        if tiny_preview || interactive_temporal {
            return DenoiserDecision {
                backend: DenoiserBackendKind::JointATrous,
                reason: "small or interactive temporal workload avoids OIDN cold-init overhead".into(),
                estimated_cold_init_ms: 0.0,
                estimated_per_frame_ms: atrous_frame_ms,
            };
        }

        let oidn_cuda_init_ms = 180.0;
        let oidn_cuda_frame_ms = (mpix * 39.0).max(2.0);
        let oidn_cuda_total_ms = oidn_cuda_init_ms + oidn_cuda_frame_ms * frames;

        let oidn_cpu_init_ms = 110.0;
        let oidn_cpu_frame_ms = (mpix * 206.0).max(8.0);
        let oidn_cpu_total_ms = oidn_cpu_init_ms + oidn_cpu_frame_ms * frames;

        if self.capabilities.oidn_cuda_supported
            && (oidn_cuda_total_ms <= atrous_total_ms
                || workload.prefer_quality
                || has_full_aux
                || workload.frame_count >= 2
                || pixels >= 262_144)
        {
            return DenoiserDecision {
                backend: DenoiserBackendKind::OidnCuda,
                reason: format!(
                    "OIDN CUDA selected ({pixels} px x {} frame(s), cold_init={oidn_cuda_init_ms:.0}ms amortized)",
                    workload.frame_count.max(1)
                ),
                estimated_cold_init_ms: oidn_cuda_init_ms,
                estimated_per_frame_ms: oidn_cuda_frame_ms,
            };
        }

        if self.capabilities.oidn_cpu_supported
            && (workload.prefer_quality
                || (has_full_aux && pixels >= 262_144)
                || oidn_cpu_total_ms < atrous_total_ms)
        {
            return DenoiserDecision {
                backend: DenoiserBackendKind::OidnCpu,
                reason: format!(
                    "OIDN CPU selected ({pixels} px x {} frame(s), aux={has_full_aux}, prefer_quality={})",
                    workload.frame_count.max(1),
                    workload.prefer_quality
                ),
                estimated_cold_init_ms: oidn_cpu_init_ms,
                estimated_per_frame_ms: oidn_cpu_frame_ms,
            };
        }

        DenoiserDecision {
            backend: DenoiserBackendKind::JointATrous,
            reason: "built-in JointATrousDenoiser gives lower amortized cost for this CPU workload".into(),
            estimated_cold_init_ms: 0.0,
            estimated_per_frame_ms: atrous_frame_ms,
        }
    }

    /// Selects a backend for `workload` and constructs a boxed [`ImageDenoiser`] with safe CPU fallback.
    #[must_use]
    pub fn select_and_build(
        &self,
        workload: DenoiserWorkload,
        mut oidn_config: OidnConfig,
    ) -> (DenoiserDecision, Box<dyn ImageDenoiser>) {
        let decision = self.select(workload);
        match decision.backend {
            DenoiserBackendKind::JointATrous => (decision, Box::new(JointATrousDenoiser::default())),
            DenoiserBackendKind::OidnCpu => {
                oidn_config.device = OidnDevicePreference::Cpu;
                match OidnDenoiser::discover(oidn_config) {
                    Ok(d) => (decision, Box::new(d)),
                    Err(err) => (
                        DenoiserDecision {
                            backend: DenoiserBackendKind::JointATrous,
                            reason: format!("OIDN CPU fallback to JointATrousDenoiser: {err}"),
                            estimated_cold_init_ms: 0.0,
                            estimated_per_frame_ms: (workload.pixel_count() as f64 / 1_000_000.0 * 131.0).max(1.0),
                        },
                        Box::new(JointATrousDenoiser::default()),
                    ),
                }
            }
            DenoiserBackendKind::OidnCuda => {
                oidn_config.device = OidnDevicePreference::Cuda;
                match OidnDenoiser::discover(oidn_config) {
                    Ok(d) => (decision, Box::new(d)),
                    Err(err) => (
                        DenoiserDecision {
                            backend: DenoiserBackendKind::JointATrous,
                            reason: format!("OIDN CUDA fallback to JointATrousDenoiser: {err}"),
                            estimated_cold_init_ms: 0.0,
                            estimated_per_frame_ms: (workload.pixel_count() as f64 / 1_000_000.0 * 131.0).max(1.0),
                        },
                        Box::new(JointATrousDenoiser::default()),
                    ),
                }
            }
        }
    }
}

#[cfg(test)]
mod oidn_loader_tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let dir = std::env::temp_dir().join(format!(
                "broadsword_mediaio_oidn_{tag}_{}_{nanos}",
                std::process::id()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn resolve_oidn_lib_finds_lib_and_bin_and_prefers_versioned_so() {
        let tmp = TempDir::new("lookup");
        let primary = OIDN_LIB_CANDIDATES[0];

        // 1. Standard Linux layout: <root>/lib/libOpenImageDenoise.so.2 (even when bin/ exists empty).
        let lib_root = tmp.0.join("with_lib");
        std::fs::create_dir_all(lib_root.join("bin")).unwrap();
        std::fs::create_dir_all(lib_root.join("lib")).unwrap();
        std::fs::write(lib_root.join("lib").join(primary), b"not-a-real-so").unwrap();

        let (found_dir, found_name) = resolve_oidn_lib_in_dir(&lib_root).unwrap();
        assert_eq!(found_dir, lib_root.join("lib"));
        assert_eq!(found_name, primary);

        // Corrupt library in lib/ should proceed to DynLib::open_in_dir and report LibraryLoad.
        let load_err = OidnDenoiser::load_from_dir(&lib_root, OidnConfig::default())
            .err()
            .expect("corrupt OIDN library must fail to load");
        assert!(
            matches!(load_err, DenoiseError::LibraryLoad { ref path, .. } if path == &lib_root.join("lib").join(primary)),
            "expected LibraryLoad pointing to lib/{primary}, got {load_err:?}"
        );

        // 2. Fallback to bin/.
        let bin_root = tmp.0.join("with_bin");
        std::fs::create_dir_all(bin_root.join("bin")).unwrap();
        std::fs::write(bin_root.join("bin").join(primary), b"not-a-real-so").unwrap();
        let (found_bin, _) = resolve_oidn_lib_in_dir(&bin_root).unwrap();
        assert_eq!(found_bin, bin_root.join("bin"));

        // 3. Direct library directory.
        let (found_direct, _) = resolve_oidn_lib_in_dir(&bin_root.join("bin")).unwrap();
        assert_eq!(found_direct, bin_root.join("bin"));

        // 4. Linux unversioned .so fallback when .so.2 is absent.
        #[cfg(target_os = "linux")]
        {
            let unversioned_root = tmp.0.join("unversioned");
            std::fs::create_dir_all(unversioned_root.join("lib")).unwrap();
            std::fs::write(
                unversioned_root.join("lib/libOpenImageDenoise.so"),
                b"not-a-real-so",
            )
            .unwrap();
            let (dir, name) = resolve_oidn_lib_in_dir(&unversioned_root).unwrap();
            assert_eq!(dir, unversioned_root.join("lib"));
            assert_eq!(name, "libOpenImageDenoise.so");
        }

        // 5. Missing library fails cleanly with MissingDirectory.
        let empty = tmp.0.join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        let err = resolve_oidn_lib_in_dir(&empty).expect_err("empty dir must fail");
        assert!(matches!(err, DenoiseError::MissingDirectory { .. }));
    }
}
