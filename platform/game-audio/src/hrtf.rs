//! Measured binaural headphone 3D spatialization (HRTF) derived from the SADIE II Database
//! (Subject D2 — KEMAR dummy head, 48 kHz, Apache License 2.0).
//!
//! # Architecture
//! - **Minimum-phase HRIR + separate ITD:** Each direction stores a 64-tap minimum-phase left/right
//!   head-related impulse response and a separate fractional interaural time difference (ITD) in
//!   samples. Separating ITD from minimum-phase spectral responses eliminates phase-cancellation
//!   comb filtering when interpolating across directions.
//! - **Spherical bilinear interpolation:** Directions are interpolated smoothly across the
//!   13-elevation (`-90°..=+90°`) × 19-azimuth (`0°..=180°` symmetric half-sphere) grid.
//! - **Block-vectorized convolution + zero RT allocations:** Per-voice [`HrtfVoiceState`] is
//!   pre-allocated upfront and processes contiguous 256-frame blocks using runtime-detected
//!   AVX2+FMA time-vectorized dual-ear FIR kernels (with a portable scalar fallback that matches
//!   within `-100 dB`). Filter transitions use exact C⁰-continuous crossfading (`h_old -> h_curr`)
//!   and fractional per-ear delay lines slewed by [`Smoother`], producing zero clicks as sources or
//!   the listener rotate and zero heap allocations in the audio callback.

use crate::effects::Smoother;
use crate::error::AudioError;
use crate::resampler::SincTable;

/// Number of minimum-phase FIR taps per ear in the embedded SADIE II D2 dataset.
pub const HRTF_TAPS: usize = 64;

/// Maximum frames processed in one stack-buffered call to [`HrtfVoiceState::process_block`].
pub(crate) const HRTF_MAX_CHUNK: usize = 256;

const HRTF_MAGIC: &[u8; 8] = b"FGHRIR01";
const HEADER_BYTES: usize = 32;
/// Per-ear fractional delay history length (covers > 2.4 ms at 48 kHz and > 1.2 ms at 96 kHz;
/// max human ITD is ~0.72 ms).
const DELAY_HIST_LEN: usize = 128;
/// Number of taps for the Kaiser-windowed sinc fractional ITD delay kernel (preserves broadband
/// energy within ~0.1 dB across 0..22 kHz with zero IIR state transients when moving).
const FRAC_TAPS: usize = 8;
const FRAC_HALF: usize = FRAC_TAPS / 2;
const FRAC_PHASES: usize = 64;
/// Common integer base delay applied equally to both ears so the causal 8-tap sinc kernel can
/// read `[d - 3 ..= d + 4]` cleanly even when `delay == 0.0` (0.0 net ITD offset).
const FRAC_BASE_DELAY: usize = FRAC_HALF;
const MAX_DELAY_SAMPLES: f32 = (DELAY_HIST_LEN - FRAC_TAPS - 2) as f32;

/// Precomputed 64-phase × 8-tap Kaiser-windowed sinc fractional delay table (normalized per phase,
/// stored in chronological oldest-to-newest order so a linear slice dot product needs no indexing).
#[repr(align(32))]
struct FracDelayTable {
    /// `coeffs_rev[p][j]` = weight for chronological tap `j` (`j = 0` is oldest `d_int + 8`,
    /// `j = 7` is newest `d_int + 1`).
    coeffs_rev: [[f32; FRAC_TAPS]; FRAC_PHASES + 1],
    /// `deltas_rev[p][j] = coeffs_rev[p + 1][j] - coeffs_rev[p][j]` for fast FMA interpolation.
    deltas_rev: [[f32; FRAC_TAPS]; FRAC_PHASES],
}

impl FracDelayTable {
    fn get() -> &'static Self {
        static TABLE: std::sync::OnceLock<FracDelayTable> = std::sync::OnceLock::new();
        TABLE.get_or_init(Self::build)
    }

    fn build() -> Self {
        const BETA: f64 = 3.0;
        let inv_i0_beta = 1.0 / bessel_i0(BETA);
        let half = FRAC_HALF as f64;
        let mut coeffs_rev = [[0.0_f32; FRAC_TAPS]; FRAC_PHASES + 1];
        for (p, row) in coeffs_rev.iter_mut().enumerate() {
            let frac = (p as f64) / (FRAC_PHASES as f64);
            let mut sum = 0.0_f64;
            let mut tmp = [0.0_f64; FRAC_TAPS];
            for (k, slot) in tmp.iter_mut().enumerate() {
                // Tap `k` reads sample at total delay `d_int + 1 + k`.
                // Center tap `k = FRAC_HALF - 1 = 3` aligns with `delay = d_int + FRAC_BASE_DELAY`.
                let n = ((k as i32) - (FRAC_HALF as i32 - 1)) as f64 - frac;
                let u = n / half;
                let w = if u.abs() <= 1.0 {
                    bessel_i0(BETA * (1.0 - u * u).max(0.0).sqrt()) * inv_i0_beta
                } else {
                    0.0
                };
                let s = if n.abs() < 1e-12 {
                    1.0
                } else {
                    let x = std::f64::consts::PI * n;
                    x.sin() / x
                };
                let v = s * w;
                *slot = v;
                sum += v;
            }
            let inv_sum = if sum.abs() > 1e-12 { 1.0 / sum } else { 1.0 };
            for (k, &v) in tmp.iter().enumerate() {
                row[FRAC_TAPS - 1 - k] = (v * inv_sum) as f32;
            }
        }
        let mut deltas_rev = [[0.0_f32; FRAC_TAPS]; FRAC_PHASES];
        for p in 0..FRAC_PHASES {
            for j in 0..FRAC_TAPS {
                deltas_rev[p][j] = coeffs_rev[p + 1][j] - coeffs_rev[p][j];
            }
        }
        Self {
            coeffs_rev,
            deltas_rev,
        }
    }
}

fn bessel_i0(x: f64) -> f64 {
    let mut sum = 1.0_f64;
    let mut term = 1.0_f64;
    let half_x = 0.5 * x;
    let half_x_sq = half_x * half_x;
    for k in 1..=25 {
        term *= half_x_sq / ((k * k) as f64);
        sum += term;
        if term < 1e-15 * sum {
            break;
        }
    }
    sum
}

/// Compact derived SADIE II D2 (KEMAR, 48 kHz) minimum-phase HRIR + ITD table (127,612 bytes,
/// Apache-2.0 — see `data/hrtf/PROVENANCE.md` and `data/hrtf/LICENSE.txt`).
static DEFAULT_SADIE2_D2_BYTES: &[u8] = include_bytes!("../data/hrtf/sadie2_d2_kemar_48k.hrtf");

/// Interpolated binaural filter pair and separate per-ear fractional arrival delays.
#[derive(Debug, Clone, Copy)]
pub struct HrtfEntry {
    /// Fractional sample delay applied to the left ear (`0.0` when source is on the left).
    pub delay_l_samples: f32,
    /// Fractional sample delay applied to the right ear (`0.0` when source is on the right).
    pub delay_r_samples: f32,
    /// 64-tap minimum-phase left-ear impulse response.
    pub hrir_l: [f32; HRTF_TAPS],
    /// 64-tap minimum-phase right-ear impulse response.
    pub hrir_r: [f32; HRTF_TAPS],
}

impl HrtfEntry {
    /// Broadband RMS energy ratio `20 * log10(E_left / E_right)` in dB.
    #[must_use]
    pub fn ild_db(&self) -> f32 {
        let el: f64 = self
            .hrir_l
            .iter()
            .map(|&x| f64::from(x) * f64::from(x))
            .sum();
        let er: f64 = self
            .hrir_r
            .iter()
            .map(|&x| f64::from(x) * f64::from(x))
            .sum();
        (10.0 * ((el + 1e-18) / (er + 1e-18)).log10()) as f32
    }

    /// Signed interaural time difference `delay_r - delay_l` in samples (positive when the source
    /// is on the left and arrives at the right ear later).
    #[must_use]
    pub const fn signed_itd_samples(&self) -> f32 {
        self.delay_r_samples - self.delay_l_samples
    }
}

/// Measured symmetric half-sphere HRTF dataset ready for zero-allocation real-time lookups.
#[derive(Debug, Clone)]
pub struct HrtfDataset {
    sample_rate: u32,
    elevations_deg: Box<[f32]>,
    azimuths_deg: Box<[f32]>,
    /// Optional O(1) uniform-grid lookup `(min_deg, inv_step_deg)` when grid spacing is uniform.
    el_uniform: Option<(f32, f32)>,
    az_uniform: Option<(f32, f32)>,
    itd_samples: Box<[f32]>,
    hrir_ipsi: Box<[[f32; HRTF_TAPS]]>,
    hrir_contra: Box<[[f32; HRTF_TAPS]]>,
    /// Pre-reversed HRIR kernels (`rev[j] = hrir[63 - j]`) for zero-copy real-time lookup.
    hrir_ipsi_rev: Box<[[f32; HRTF_TAPS]]>,
    hrir_contra_rev: Box<[[f32; HRTF_TAPS]]>,
}

impl HrtfDataset {
    /// Loads the bundled SADIE II Subject D2 (KEMAR, Apache-2.0) dataset resampled once for
    /// `target_sample_rate`.
    #[must_use]
    pub fn default_sadie2_kemar(target_sample_rate: u32) -> Self {
        Self::from_bytes(DEFAULT_SADIE2_D2_BYTES, target_sample_rate)
            .expect("bundled SADIE II D2 HRTF table must be valid")
    }

    /// Parses a binary `FGHRIR01` HRTF table and optionally resamples it once to
    /// `target_sample_rate`.
    pub fn from_bytes(bytes: &[u8], target_sample_rate: u32) -> Result<Self, AudioError> {
        if bytes.len() < HEADER_BYTES {
            return Err(AudioError::InvalidConfig("HRTF table truncated".into()));
        }
        if &bytes[0..8] != HRTF_MAGIC {
            return Err(AudioError::InvalidConfig("invalid HRTF magic".into()));
        }
        let src_sr = u32::from_le_bytes(bytes[8..12].try_into().unwrap());
        let taps = u16::from_le_bytes(bytes[12..14].try_into().unwrap()) as usize;
        let n_el = u16::from_le_bytes(bytes[14..16].try_into().unwrap()) as usize;
        let n_az = u16::from_le_bytes(bytes[16..18].try_into().unwrap()) as usize;
        let _flags = u16::from_le_bytes(bytes[18..20].try_into().unwrap());

        if src_sr < 8_000 || taps != HRTF_TAPS || n_el < 2 || n_az < 2 {
            return Err(AudioError::InvalidConfig(
                "invalid HRTF header dimensions".into(),
            ));
        }

        let grid_points = n_el
            .checked_mul(n_az)
            .ok_or_else(|| AudioError::InvalidConfig("HRTF grid overflow".into()))?;
        let expected_len = HEADER_BYTES + (n_el + n_az) * 4 + grid_points * (1 + 2 * HRTF_TAPS) * 4;
        if bytes.len() != expected_len {
            return Err(AudioError::InvalidConfig(format!(
                "HRTF byte length mismatch: got {}, expected {expected_len}",
                bytes.len()
            )));
        }

        let mut pos = HEADER_BYTES;
        let read_f32 = |p: &mut usize| -> Result<f32, AudioError> {
            let v = f32::from_le_bytes(bytes[*p..*p + 4].try_into().unwrap());
            *p += 4;
            if !v.is_finite() {
                return Err(AudioError::InvalidConfig("non-finite HRTF value".into()));
            }
            Ok(v)
        };

        let mut elevations = Vec::with_capacity(n_el);
        for _ in 0..n_el {
            elevations.push(read_f32(&mut pos)?);
        }
        if elevations.windows(2).any(|w| w[1] <= w[0]) {
            return Err(AudioError::InvalidConfig(
                "HRTF elevations must be strictly ascending".into(),
            ));
        }

        let mut azimuths = Vec::with_capacity(n_az);
        for _ in 0..n_az {
            azimuths.push(read_f32(&mut pos)?);
        }
        if azimuths.windows(2).any(|w| w[1] <= w[0]) {
            return Err(AudioError::InvalidConfig(
                "HRTF azimuths must be strictly ascending".into(),
            ));
        }

        let target_sr = target_sample_rate.max(8_000);
        // Eagerly initialize the static fractional-delay table off the audio thread.
        let _ = FracDelayTable::get();
        let rate_ratio = f64::from(src_sr) / f64::from(target_sr);
        let itd_scale = (f64::from(target_sr) / f64::from(src_sr)) as f32;
        let resampler = if target_sr != src_sr {
            Some(SincTable::new_with_simd(false))
        } else {
            None
        };

        let mut itds = Vec::with_capacity(grid_points);
        let mut ipsi = Vec::with_capacity(grid_points);
        let mut contra = Vec::with_capacity(grid_points);

        for _ in 0..grid_points {
            let raw_itd = read_f32(&mut pos)?;
            let mut raw_i = [0.0_f32; HRTF_TAPS];
            let mut raw_c = [0.0_f32; HRTF_TAPS];
            for s in &mut raw_i {
                *s = read_f32(&mut pos)?;
            }
            for s in &mut raw_c {
                *s = read_f32(&mut pos)?;
            }
            itds.push((raw_itd.max(0.0) * itd_scale).min(MAX_DELAY_SAMPLES));
            if let Some(ref sinc) = resampler {
                ipsi.push(resample_hrir(sinc, &raw_i, rate_ratio));
                contra.push(resample_hrir(sinc, &raw_c, rate_ratio));
            } else {
                ipsi.push(raw_i);
                contra.push(raw_c);
            }
        }

        let el_uniform = detect_uniform_grid(&elevations);
        let az_uniform = detect_uniform_grid(&azimuths);
        let hrir_ipsi_rev: Vec<[f32; HRTF_TAPS]> = ipsi.iter().map(reverse_hrir).collect();
        let hrir_contra_rev: Vec<[f32; HRTF_TAPS]> = contra.iter().map(reverse_hrir).collect();

        Ok(Self {
            sample_rate: target_sr,
            elevations_deg: elevations.into_boxed_slice(),
            azimuths_deg: azimuths.into_boxed_slice(),
            el_uniform,
            az_uniform,
            itd_samples: itds.into_boxed_slice(),
            hrir_ipsi: ipsi.into_boxed_slice(),
            hrir_contra: contra.into_boxed_slice(),
            hrir_ipsi_rev: hrir_ipsi_rev.into_boxed_slice(),
            hrir_contra_rev: hrir_contra_rev.into_boxed_slice(),
        })
    }

    #[must_use]
    pub const fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    #[must_use]
    pub fn elevation_count(&self) -> usize {
        self.elevations_deg.len()
    }

    #[must_use]
    pub fn azimuth_count(&self) -> usize {
        self.azimuths_deg.len()
    }

    #[inline]
    fn compute_grid_weights(
        &self,
        x_right: f32,
        y_up: f32,
        z_fwd: f32,
    ) -> (bool, usize, usize, usize, usize, f32, f32, f32, f32, f32) {
        let len_sq = x_right * x_right + y_up * y_up + z_fwd * z_fwd;
        let (x, y, z) = if len_sq > 1e-10 && len_sq.is_finite() {
            let inv = 1.0 / len_sq.sqrt();
            (x_right * inv, y_up * inv, z_fwd * inv)
        } else {
            (0.0, 0.0, 1.0)
        };

        let el_deg = y.clamp(-1.0, 1.0).asin().to_degrees();
        // SOFA azimuth convention: +90 deg is LEFT (-x_right), -90 deg is RIGHT (+x_right).
        let az_left_deg = (-x).atan2(z).to_degrees();
        let is_right = az_left_deg < 0.0;
        let az_abs = az_left_deg.abs().clamp(0.0, 180.0);

        let (e0, e1, t_el) = find_bracket(&self.elevations_deg, self.el_uniform, el_deg);
        let (a0, a1, t_az) = find_bracket(&self.azimuths_deg, self.az_uniform, az_abs);
        let n_az = self.azimuths_deg.len();

        let i00 = e0 * n_az + a0;
        let i01 = e0 * n_az + a1;
        let i10 = e1 * n_az + a0;
        let i11 = e1 * n_az + a1;

        let w00 = (1.0 - t_el) * (1.0 - t_az);
        let w01 = (1.0 - t_el) * t_az;
        let w10 = t_el * (1.0 - t_az);
        let w11 = t_el * t_az;

        let itd = (self.itd_samples[i00] * w00
            + self.itd_samples[i01] * w01
            + self.itd_samples[i10] * w10
            + self.itd_samples[i11] * w11)
            .clamp(0.0, MAX_DELAY_SAMPLES);

        (is_right, i00, i01, i10, i11, w00, w01, w10, w11, itd)
    }

    /// Bilinearly interpolates the measured HRTF pair and separate per-ear ITD for a unit
    /// direction expressed in listener-local coordinates (`+x_right`, `+y_up`, `+z_fwd`).
    #[must_use]
    pub fn lookup(&self, x_right: f32, y_up: f32, z_fwd: f32) -> HrtfEntry {
        let (is_right, i00, i01, i10, i11, w00, w01, w10, w11, itd) =
            self.compute_grid_weights(x_right, y_up, z_fwd);

        let mut h_ipsi = [0.0_f32; HRTF_TAPS];
        let mut h_contra = [0.0_f32; HRTF_TAPS];
        blend4_hrir(
            &self.hrir_ipsi[i00],
            &self.hrir_ipsi[i01],
            &self.hrir_ipsi[i10],
            &self.hrir_ipsi[i11],
            w00,
            w01,
            w10,
            w11,
            &mut h_ipsi,
        );
        blend4_hrir(
            &self.hrir_contra[i00],
            &self.hrir_contra[i01],
            &self.hrir_contra[i10],
            &self.hrir_contra[i11],
            w00,
            w01,
            w10,
            w11,
            &mut h_contra,
        );

        if is_right {
            HrtfEntry {
                delay_l_samples: itd,
                delay_r_samples: 0.0,
                hrir_l: h_contra,
                hrir_r: h_ipsi,
            }
        } else {
            HrtfEntry {
                delay_l_samples: 0.0,
                delay_r_samples: itd,
                hrir_l: h_ipsi,
                hrir_r: h_contra,
            }
        }
    }

    /// Bilinearly interpolates time-reversed HRIR kernels directly into `out_l_rev`/`out_r_rev`,
    /// returning `(delay_l_samples, delay_r_samples)` with zero intermediate copies or reversal.
    #[inline]
    pub(crate) fn lookup_reversed_into(
        &self,
        x_right: f32,
        y_up: f32,
        z_fwd: f32,
        out_l_rev: &mut [f32; HRTF_TAPS],
        out_r_rev: &mut [f32; HRTF_TAPS],
    ) -> (f32, f32) {
        let (is_right, i00, i01, i10, i11, w00, w01, w10, w11, itd) =
            self.compute_grid_weights(x_right, y_up, z_fwd);

        let (ipsi_dst, contra_dst, delays) = if is_right {
            (out_r_rev, out_l_rev, (itd, 0.0))
        } else {
            (out_l_rev, out_r_rev, (0.0, itd))
        };

        blend4_hrir(
            &self.hrir_ipsi_rev[i00],
            &self.hrir_ipsi_rev[i01],
            &self.hrir_ipsi_rev[i10],
            &self.hrir_ipsi_rev[i11],
            w00,
            w01,
            w10,
            w11,
            ipsi_dst,
        );
        blend4_hrir(
            &self.hrir_contra_rev[i00],
            &self.hrir_contra_rev[i01],
            &self.hrir_contra_rev[i10],
            &self.hrir_contra_rev[i11],
            w00,
            w01,
            w10,
            w11,
            contra_dst,
        );
        delays
    }
}

fn detect_uniform_grid(grid: &[f32]) -> Option<(f32, f32)> {
    if grid.len() < 2 {
        return None;
    }
    let step = grid[1] - grid[0];
    if step <= 1e-6 {
        return None;
    }
    for (i, &g) in grid.iter().enumerate() {
        let expected = grid[0] + (i as f32) * step;
        if (g - expected).abs() > 1e-4 {
            return None;
        }
    }
    Some((grid[0], 1.0 / step))
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn blend4_hrir(
    a: &[f32; HRTF_TAPS],
    b: &[f32; HRTF_TAPS],
    c: &[f32; HRTF_TAPS],
    d: &[f32; HRTF_TAPS],
    w00: f32,
    w01: f32,
    w10: f32,
    w11: f32,
    out: &mut [f32; HRTF_TAPS],
) {
    for k in 0..HRTF_TAPS {
        out[k] = a[k] * w00 + b[k] * w01 + c[k] * w10 + d[k] * w11;
    }
}

#[inline]
fn find_bracket(grid: &[f32], uniform: Option<(f32, f32)>, value: f32) -> (usize, usize, f32) {
    let n = grid.len();
    if value <= grid[0] {
        return (0, 0, 0.0);
    }
    if value >= grid[n - 1] {
        return (n - 1, n - 1, 0.0);
    }
    if let Some((start, inv_step)) = uniform {
        let pos = (value - start) * inv_step;
        let i0 = (pos as usize).min(n - 2);
        let t = (pos - (i0 as f32)).clamp(0.0, 1.0);
        return (i0, i0 + 1, t);
    }
    let idx = grid.partition_point(|&g| g < value);
    let i1 = idx.min(n - 1);
    let i0 = i1.saturating_sub(1);
    let span = grid[i1] - grid[i0];
    let t = if span > 1e-6 {
        ((value - grid[i0]) / span).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (i0, i1, t)
}

fn resample_hrir(sinc: &SincTable, src: &[f32; HRTF_TAPS], rate_ratio: f64) -> [f32; HRTF_TAPS] {
    let mut out = [0.0_f32; HRTF_TAPS];
    let mut cursor = 0.0_f64;
    let mut looped = false;
    let _ = sinc.resample_mono_block(
        src,
        HRTF_TAPS,
        &mut cursor,
        &mut looped,
        rate_ratio,
        None,
        &mut out,
    );
    // Preserve unit passband energy scaling across sample-rate changes.
    let scale = rate_ratio as f32;
    for s in &mut out {
        *s *= scale;
    }
    out
}

#[inline]
fn reverse_hrir(src: &[f32; HRTF_TAPS]) -> [f32; HRTF_TAPS] {
    let mut rev = [0.0_f32; HRTF_TAPS];
    for j in 0..HRTF_TAPS {
        rev[j] = src[HRTF_TAPS - 1 - j];
    }
    rev
}

/// Per-voice pre-allocated binaural HRTF convolver and fractional ITD delay lines (zero RT
/// allocations, click-free filter crossfade and delay slewing).
pub(crate) struct HrtfVoiceState {
    /// Previous `HRTF_TAPS - 1` mono samples in chronological order (`[x[-63], ..., x[-1]]`).
    prev_hist: [f32; HRTF_TAPS - 1],
    /// Time-reversed HRIR kernels (`h_rev[j] = h[63 - j]`) so convolution against chronological
    /// history is a forward sliding linear read.
    h_old_l_rev: [f32; HRTF_TAPS],
    h_old_r_rev: [f32; HRTF_TAPS],
    h_curr_l_rev: [f32; HRTF_TAPS],
    h_curr_r_rev: [f32; HRTF_TAPS],
    xfade_rem: u32,
    xfade_len: u32,
    /// Previous `DELAY_HIST_LEN` filtered samples per ear in chronological order.
    delay_hist_l: [f32; DELAY_HIST_LEN],
    delay_hist_r: [f32; DELAY_HIST_LEN],
    delay_l: Smoother,
    delay_r: Smoother,
    binaural_mix: Smoother,
    initialized: bool,
}

impl HrtfVoiceState {
    #[must_use]
    pub fn new(smooth_frames: u32) -> Self {
        Self {
            prev_hist: [0.0; HRTF_TAPS - 1],
            h_old_l_rev: [0.0; HRTF_TAPS],
            h_old_r_rev: [0.0; HRTF_TAPS],
            h_curr_l_rev: [0.0; HRTF_TAPS],
            h_curr_r_rev: [0.0; HRTF_TAPS],
            xfade_rem: 0,
            xfade_len: smooth_frames.max(64),
            delay_hist_l: [0.0; DELAY_HIST_LEN],
            delay_hist_r: [0.0; DELAY_HIST_LEN],
            delay_l: Smoother::new(0.0),
            delay_r: Smoother::new(0.0),
            binaural_mix: Smoother::new(0.0),
            initialized: false,
        }
    }

    /// Clears all convolution and ITD delay state when a voice starts or wakes from virtual.
    pub fn reset(&mut self, smooth_frames: u32) {
        self.prev_hist.fill(0.0);
        self.delay_hist_l.fill(0.0);
        self.delay_hist_r.fill(0.0);
        self.xfade_rem = 0;
        self.xfade_len = smooth_frames.max(64);
        self.delay_l.reset(0.0);
        self.delay_r.reset(0.0);
        self.binaural_mix.reset(0.0);
        self.initialized = false;
    }

    #[inline]
    #[must_use]
    pub const fn is_active(&self) -> bool {
        self.binaural_mix.current() > 1e-6 || self.binaural_mix.is_ramping()
    }

    #[inline]
    #[must_use]
    pub const fn is_pure_binaural(&self) -> bool {
        !self.binaural_mix.is_ramping() && self.binaural_mix.current() >= 1.0 - 1e-6
    }

    #[inline]
    pub fn next_binaural_mix(&mut self) -> f32 {
        self.binaural_mix.next_value()
    }

    /// Updates binaural target HRIR directly from `dataset` and listener-local unit direction
    /// `(x_right, y_up, z_fwd)`, avoiding intermediate `HrtfEntry` copies and reversal.
    pub fn set_target_dir(
        &mut self,
        dataset: &HrtfDataset,
        dir: [f32; 3],
        target_mix: f32,
        snap: bool,
    ) {
        let mix = target_mix.clamp(0.0, 1.0);
        if snap {
            self.binaural_mix.reset(mix);
        } else {
            self.binaural_mix.set_target(mix, self.xfade_len);
        }

        if snap || !self.initialized {
            let (dl, dr) = dataset.lookup_reversed_into(
                dir[0],
                dir[1],
                dir[2],
                &mut self.h_curr_l_rev,
                &mut self.h_curr_r_rev,
            );
            self.h_old_l_rev = self.h_curr_l_rev;
            self.h_old_r_rev = self.h_curr_r_rev;
            self.xfade_rem = 0;
            self.delay_l.reset(dl);
            self.delay_r.reset(dr);
            self.initialized = true;
            return;
        }

        if self.xfade_rem > 0 {
            let alpha = 1.0 - (self.xfade_rem as f32 / self.xfade_len as f32);
            for k in 0..HRTF_TAPS {
                self.h_old_l_rev[k] += (self.h_curr_l_rev[k] - self.h_old_l_rev[k]) * alpha;
                self.h_old_r_rev[k] += (self.h_curr_r_rev[k] - self.h_old_r_rev[k]) * alpha;
            }
        } else {
            self.h_old_l_rev = self.h_curr_l_rev;
            self.h_old_r_rev = self.h_curr_r_rev;
        }

        let (dl, dr) = dataset.lookup_reversed_into(
            dir[0],
            dir[1],
            dir[2],
            &mut self.h_curr_l_rev,
            &mut self.h_curr_r_rev,
        );
        self.xfade_rem = self.xfade_len;
        self.delay_l.set_target(dl, self.xfade_len);
        self.delay_r.set_target(dr, self.xfade_len);
    }

    /// Updates binaural target HRIR, separate ITD delays, and speakers/headphones crossfade mix.
    ///
    /// When updating mid-crossfade, collapses the exact instantaneous filter into `h_old` first so
    /// the filter impulse response stays C⁰-continuous at every sample boundary (zero clicks).
    pub fn set_target(&mut self, entry: Option<&HrtfEntry>, target_mix: f32, snap: bool) {
        let mix = target_mix.clamp(0.0, 1.0);
        if snap {
            self.binaural_mix.reset(mix);
        } else {
            self.binaural_mix.set_target(mix, self.xfade_len);
        }

        let Some(e) = entry else {
            return;
        };

        let rev_l = reverse_hrir(&e.hrir_l);
        let rev_r = reverse_hrir(&e.hrir_r);

        if snap || !self.initialized {
            self.h_old_l_rev = rev_l;
            self.h_old_r_rev = rev_r;
            self.h_curr_l_rev = rev_l;
            self.h_curr_r_rev = rev_r;
            self.xfade_rem = 0;
            self.delay_l.reset(e.delay_l_samples);
            self.delay_r.reset(e.delay_r_samples);
            self.initialized = true;
            return;
        }

        if self.xfade_rem > 0 {
            let alpha = 1.0 - (self.xfade_rem as f32 / self.xfade_len as f32);
            for k in 0..HRTF_TAPS {
                self.h_old_l_rev[k] += (self.h_curr_l_rev[k] - self.h_old_l_rev[k]) * alpha;
                self.h_old_r_rev[k] += (self.h_curr_r_rev[k] - self.h_old_r_rev[k]) * alpha;
            }
        } else {
            self.h_old_l_rev = self.h_curr_l_rev;
            self.h_old_r_rev = self.h_curr_r_rev;
        }

        self.h_curr_l_rev = rev_l;
        self.h_curr_r_rev = rev_r;
        self.xfade_rem = self.xfade_len;
        self.delay_l.set_target(e.delay_l_samples, self.xfade_len);
        self.delay_r.set_target(e.delay_r_samples, self.xfade_len);
    }

    /// Processes a contiguous block (`input.len() <= HRTF_MAX_CHUNK`) of mono samples through the
    /// 64-tap minimum-phase stereo HRIR and separate fractional ITD delay lines into `out_l`/`out_r`.
    ///
    /// Does NOT advance `binaural_mix` (the caller either consumes pure binaural output directly or
    /// advances `next_binaural_mix()` when blending with speakers).
    pub fn process_block(
        &mut self,
        input: &[f32],
        out_l: &mut [f32],
        out_r: &mut [f32],
        use_avx2: bool,
    ) {
        let n = input.len();
        debug_assert!(n <= HRTF_MAX_CHUNK);
        debug_assert!(out_l.len() >= n && out_r.len() >= n);
        if n == 0 {
            return;
        }

        // 1. Assemble contiguous chronological history + current input on the stack.
        let mut work = [0.0_f32; (HRTF_TAPS - 1) + HRTF_MAX_CHUNK];
        work[..HRTF_TAPS - 1].copy_from_slice(&self.prev_hist);
        work[HRTF_TAPS - 1..HRTF_TAPS - 1 + n].copy_from_slice(input);
        self.prev_hist
            .copy_from_slice(&work[n..n + (HRTF_TAPS - 1)]);

        // 2. 64-tap dual-ear minimum-phase HRIR convolution directly into the fractional-delay
        //    staging buffers (zero intermediate `fir_l`/`fir_r` copies!).
        let mut dwork_l = [0.0_f32; DELAY_HIST_LEN + HRTF_MAX_CHUNK];
        let mut dwork_r = [0.0_f32; DELAY_HIST_LEN + HRTF_MAX_CHUNK];

        if self.xfade_rem == 0 {
            convolve_stereo_block(
                &work[..n + HRTF_TAPS - 1],
                &self.h_curr_l_rev,
                &self.h_curr_r_rev,
                &mut dwork_l[DELAY_HIST_LEN..DELAY_HIST_LEN + n],
                &mut dwork_r[DELAY_HIST_LEN..DELAY_HIST_LEN + n],
                use_avx2,
            );
        } else {
            let xfade_n = n.min(self.xfade_rem as usize);
            let inv_len = 1.0 / (self.xfade_len as f32);
            let alpha0 = 1.0 - (self.xfade_rem as f32) * inv_len;
            convolve_stereo_xfade_block(
                &work[..xfade_n + HRTF_TAPS - 1],
                &self.h_old_l_rev,
                &self.h_old_r_rev,
                &self.h_curr_l_rev,
                &self.h_curr_r_rev,
                alpha0,
                inv_len,
                &mut dwork_l[DELAY_HIST_LEN..DELAY_HIST_LEN + xfade_n],
                &mut dwork_r[DELAY_HIST_LEN..DELAY_HIST_LEN + xfade_n],
                use_avx2,
            );
            self.xfade_rem -= xfade_n as u32;
            if xfade_n < n {
                convolve_stereo_block(
                    &work[xfade_n..n + HRTF_TAPS - 1],
                    &self.h_curr_l_rev,
                    &self.h_curr_r_rev,
                    &mut dwork_l[DELAY_HIST_LEN + xfade_n..DELAY_HIST_LEN + n],
                    &mut dwork_r[DELAY_HIST_LEN + xfade_n..DELAY_HIST_LEN + n],
                    use_avx2,
                );
            }
        }

        // 3. Separate fractional ITD delay line per ear (in-place over `dwork_{l,r}`).
        let table = FracDelayTable::get();
        apply_frac_delay_in_dwork(
            &mut self.delay_hist_l,
            &mut self.delay_l,
            &mut dwork_l,
            n,
            &mut out_l[..n],
            table,
            use_avx2,
        );
        apply_frac_delay_in_dwork(
            &mut self.delay_hist_r,
            &mut self.delay_r,
            &mut dwork_r,
            n,
            &mut out_r[..n],
            table,
            use_avx2,
        );
    }

    /// Single-sample entry point used by the per-sample fallback loop (LPF/modulation/stopping).
    #[inline]
    pub fn process_sample(&mut self, x: f32) -> (f32, f32, f32) {
        let mix = self.binaural_mix.next_value();
        let mut l = [0.0_f32; 1];
        let mut r = [0.0_f32; 1];
        self.process_block(&[x], &mut l, &mut r, false);
        (l[0], r[0], mix)
    }
}

/// Dispatches 64-tap dual-ear FIR convolution to AVX2+FMA or portable scalar.
#[inline]
fn convolve_stereo_block(
    work: &[f32],
    h_l_rev: &[f32; HRTF_TAPS],
    h_r_rev: &[f32; HRTF_TAPS],
    out_l: &mut [f32],
    out_r: &mut [f32],
    use_avx2: bool,
) {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if use_avx2 {
        // SAFETY: `use_avx2` is only set true when `is_x86_feature_detected!("avx2")` and
        // `is_x86_feature_detected!("fma")` both succeeded at runtime.
        unsafe {
            convolve_stereo_block_avx2(work, h_l_rev, h_r_rev, out_l, out_r);
        }
        return;
    }
    #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
    let _ = use_avx2;

    convolve_stereo_block_scalar(work, h_l_rev, h_r_rev, out_l, out_r);
}

/// Fused crossfade dual-ear 64-tap FIR (`old + (curr - old) * (alpha0 + t * d_alpha)`), sharing
/// every input load across both filter pairs and blending in registers.
#[allow(clippy::too_many_arguments)]
#[inline]
fn convolve_stereo_xfade_block(
    work: &[f32],
    h_old_l: &[f32; HRTF_TAPS],
    h_old_r: &[f32; HRTF_TAPS],
    h_curr_l: &[f32; HRTF_TAPS],
    h_curr_r: &[f32; HRTF_TAPS],
    alpha0: f32,
    d_alpha: f32,
    out_l: &mut [f32],
    out_r: &mut [f32],
    use_avx2: bool,
) {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if use_avx2 {
        // SAFETY: `use_avx2` is verified at runtime via `is_x86_feature_detected!`.
        unsafe {
            convolve_stereo_xfade_avx2(
                work, h_old_l, h_old_r, h_curr_l, h_curr_r, alpha0, d_alpha, out_l, out_r,
            );
        }
        return;
    }
    #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
    let _ = use_avx2;

    let n = out_l.len();
    let mut old_l = [0.0_f32; HRTF_MAX_CHUNK];
    let mut old_r = [0.0_f32; HRTF_MAX_CHUNK];
    convolve_stereo_block_scalar(work, h_old_l, h_old_r, &mut old_l[..n], &mut old_r[..n]);
    convolve_stereo_block_scalar(work, h_curr_l, h_curr_r, out_l, out_r);
    for i in 0..n {
        let a = alpha0 + (i as f32) * d_alpha;
        out_l[i] = old_l[i] + (out_l[i] - old_l[i]) * a;
        out_r[i] = old_r[i] + (out_r[i] - old_r[i]) * a;
    }
}

/// Fused AVX2+FMA 8-wide crossfading dual-ear 64-tap FIR: loads each `work[t+j..t+j+8]` ONCE for
/// all four kernels `(old_l, old_r, curr_l, curr_r)` and blends in AVX2 registers with zero
/// temporary output buffers.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2,fma")]
#[allow(clippy::too_many_arguments)]
unsafe fn convolve_stereo_xfade_avx2(
    work: &[f32],
    h_old_l: &[f32; HRTF_TAPS],
    h_old_r: &[f32; HRTF_TAPS],
    h_curr_l: &[f32; HRTF_TAPS],
    h_curr_r: &[f32; HRTF_TAPS],
    alpha0: f32,
    d_alpha: f32,
    out_l: &mut [f32],
    out_r: &mut [f32],
) {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;

    let n = out_l.len();
    debug_assert!(work.len() >= n + HRTF_TAPS - 1);
    debug_assert!(out_r.len() >= n);

    let w_ptr = work.as_ptr();
    let ol_h = h_old_l.as_ptr();
    let or_h = h_old_r.as_ptr();
    let cl_h = h_curr_l.as_ptr();
    let cr_h = h_curr_r.as_ptr();
    let ol_ptr = out_l.as_mut_ptr();
    let or_ptr = out_r.as_mut_ptr();

    let lane_offsets_lo = _mm256_setr_ps(0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0);
    let lane_offsets_hi = _mm256_setr_ps(8.0, 9.0, 10.0, 11.0, 12.0, 13.0, 14.0, 15.0);
    let v_da = _mm256_set1_ps(d_alpha);
    let v_da8 = _mm256_set1_ps(d_alpha * 8.0);
    let v_da16 = _mm256_set1_ps(d_alpha * 16.0);
    let v_a0 = _mm256_set1_ps(alpha0);
    let mut v_alpha0 = _mm256_fmadd_ps(lane_offsets_lo, v_da, v_a0);
    let mut v_alpha1 = _mm256_fmadd_ps(lane_offsets_hi, v_da, v_a0);

    let mut t = 0usize;
    while t + 16 <= n {
        let mut acc_ol0 = _mm256_setzero_ps();
        let mut acc_ol1 = _mm256_setzero_ps();
        let mut acc_or0 = _mm256_setzero_ps();
        let mut acc_or1 = _mm256_setzero_ps();
        let mut acc_cl0 = _mm256_setzero_ps();
        let mut acc_cl1 = _mm256_setzero_ps();
        let mut acc_cr0 = _mm256_setzero_ps();
        let mut acc_cr1 = _mm256_setzero_ps();

        for j in 0..HRTF_TAPS {
            // SAFETY: `t + 16 <= n` and `j < HRTF_TAPS`, so `t + j + 16 <= n + HRTF_TAPS - 1 <= work.len()`.
            unsafe {
                let x0 = _mm256_loadu_ps(w_ptr.add(t + j));
                let x1 = _mm256_loadu_ps(w_ptr.add(t + j + 8));
                let hol = _mm256_broadcast_ss(&*ol_h.add(j));
                let hor = _mm256_broadcast_ss(&*or_h.add(j));
                acc_ol0 = _mm256_fmadd_ps(x0, hol, acc_ol0);
                acc_ol1 = _mm256_fmadd_ps(x1, hol, acc_ol1);
                acc_or0 = _mm256_fmadd_ps(x0, hor, acc_or0);
                acc_or1 = _mm256_fmadd_ps(x1, hor, acc_or1);
                let hcl = _mm256_broadcast_ss(&*cl_h.add(j));
                let hcr = _mm256_broadcast_ss(&*cr_h.add(j));
                acc_cl0 = _mm256_fmadd_ps(x0, hcl, acc_cl0);
                acc_cl1 = _mm256_fmadd_ps(x1, hcl, acc_cl1);
                acc_cr0 = _mm256_fmadd_ps(x0, hcr, acc_cr0);
                acc_cr1 = _mm256_fmadd_ps(x1, hcr, acc_cr1);
            }
        }
        let yl0 = _mm256_fmadd_ps(_mm256_sub_ps(acc_cl0, acc_ol0), v_alpha0, acc_ol0);
        let yl1 = _mm256_fmadd_ps(_mm256_sub_ps(acc_cl1, acc_ol1), v_alpha1, acc_ol1);
        let yr0 = _mm256_fmadd_ps(_mm256_sub_ps(acc_cr0, acc_or0), v_alpha0, acc_or0);
        let yr1 = _mm256_fmadd_ps(_mm256_sub_ps(acc_cr1, acc_or1), v_alpha1, acc_or1);
        // SAFETY: `t + 16 <= n <= out_l.len()` and `out_r.len()`.
        unsafe {
            _mm256_storeu_ps(ol_ptr.add(t), yl0);
            _mm256_storeu_ps(ol_ptr.add(t + 8), yl1);
            _mm256_storeu_ps(or_ptr.add(t), yr0);
            _mm256_storeu_ps(or_ptr.add(t + 8), yr1);
        }
        v_alpha0 = _mm256_add_ps(v_alpha0, v_da16);
        v_alpha1 = _mm256_add_ps(v_alpha1, v_da16);
        t += 16;
    }

    while t + 8 <= n {
        let mut acc_ol = _mm256_setzero_ps();
        let mut acc_or = _mm256_setzero_ps();
        let mut acc_cl = _mm256_setzero_ps();
        let mut acc_cr = _mm256_setzero_ps();

        for j in 0..HRTF_TAPS {
            // SAFETY: `t + 8 <= n` and `j < HRTF_TAPS`, so `t + j + 8 <= n + HRTF_TAPS - 1 <= work.len()`.
            unsafe {
                let x = _mm256_loadu_ps(w_ptr.add(t + j));
                let hol = _mm256_broadcast_ss(&*ol_h.add(j));
                let hor = _mm256_broadcast_ss(&*or_h.add(j));
                let hcl = _mm256_broadcast_ss(&*cl_h.add(j));
                let hcr = _mm256_broadcast_ss(&*cr_h.add(j));
                acc_ol = _mm256_fmadd_ps(x, hol, acc_ol);
                acc_or = _mm256_fmadd_ps(x, hor, acc_or);
                acc_cl = _mm256_fmadd_ps(x, hcl, acc_cl);
                acc_cr = _mm256_fmadd_ps(x, hcr, acc_cr);
            }
        }
        let yl = _mm256_fmadd_ps(_mm256_sub_ps(acc_cl, acc_ol), v_alpha0, acc_ol);
        let yr = _mm256_fmadd_ps(_mm256_sub_ps(acc_cr, acc_or), v_alpha0, acc_or);
        // SAFETY: `t + 8 <= n <= out_l.len()` and `out_r.len()`.
        unsafe {
            _mm256_storeu_ps(ol_ptr.add(t), yl);
            _mm256_storeu_ps(or_ptr.add(t), yr);
        }
        v_alpha0 = _mm256_add_ps(v_alpha0, v_da8);
        t += 8;
    }

    while t < n {
        let mut sol = 0.0_f32;
        let mut sor = 0.0_f32;
        let mut scl = 0.0_f32;
        let mut scr = 0.0_f32;
        let x = &work[t..t + HRTF_TAPS];
        for j in 0..HRTF_TAPS {
            let xv = x[j];
            sol += xv * h_old_l[j];
            sor += xv * h_old_r[j];
            scl += xv * h_curr_l[j];
            scr += xv * h_curr_r[j];
        }
        let a = alpha0 + (t as f32) * d_alpha;
        out_l[t] = sol + (scl - sol) * a;
        out_r[t] = sor + (scr - sor) * a;
        t += 1;
    }
}

/// Portable 8-wide time-vectorized dual-ear 64-tap FIR (uses plain `*` and `+` so baseline x86-64
/// never emits `fmaf()` library calls and LLVM auto-vectorizes cleanly to SSE2/NEON).
fn convolve_stereo_block_scalar(
    work: &[f32],
    h_l_rev: &[f32; HRTF_TAPS],
    h_r_rev: &[f32; HRTF_TAPS],
    out_l: &mut [f32],
    out_r: &mut [f32],
) {
    let n = out_l.len();
    debug_assert!(work.len() >= n + HRTF_TAPS - 1);

    let mut t = 0usize;
    while t + 8 <= n {
        let mut acc_l = [0.0_f32; 8];
        let mut acc_r = [0.0_f32; 8];
        for j in 0..HRTF_TAPS {
            let hl = h_l_rev[j];
            let hr = h_r_rev[j];
            let x = &work[t + j..t + j + 8];
            for lane in 0..8 {
                let xv = x[lane];
                acc_l[lane] += xv * hl;
                acc_r[lane] += xv * hr;
            }
        }
        out_l[t..t + 8].copy_from_slice(&acc_l);
        out_r[t..t + 8].copy_from_slice(&acc_r);
        t += 8;
    }
    while t < n {
        let mut sl = 0.0_f32;
        let mut sr = 0.0_f32;
        let x = &work[t..t + HRTF_TAPS];
        for j in 0..HRTF_TAPS {
            let xv = x[j];
            sl += xv * h_l_rev[j];
            sr += xv * h_r_rev[j];
        }
        out_l[t] = sl;
        out_r[t] = sr;
        t += 1;
    }
}

/// AVX2+FMA 16-sample time-vectorized dual-ear 64-tap FIR: broadcasts each tap pair `(hl, hr)`
/// once for 16 consecutive output samples, loads each input vector once for both ears, and
/// requires zero horizontal reductions.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2,fma")]
unsafe fn convolve_stereo_block_avx2(
    work: &[f32],
    h_l_rev: &[f32; HRTF_TAPS],
    h_r_rev: &[f32; HRTF_TAPS],
    out_l: &mut [f32],
    out_r: &mut [f32],
) {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;

    let n = out_l.len();
    debug_assert!(work.len() >= n + HRTF_TAPS - 1);
    debug_assert!(out_r.len() >= n);

    let w_ptr = work.as_ptr();
    let hl_ptr = h_l_rev.as_ptr();
    let hr_ptr = h_r_rev.as_ptr();
    let ol_ptr = out_l.as_mut_ptr();
    let or_ptr = out_r.as_mut_ptr();

    let mut t = 0usize;
    while t + 32 <= n {
        let mut acc_l0 = _mm256_setzero_ps();
        let mut acc_l1 = _mm256_setzero_ps();
        let mut acc_l2 = _mm256_setzero_ps();
        let mut acc_l3 = _mm256_setzero_ps();
        let mut acc_r0 = _mm256_setzero_ps();
        let mut acc_r1 = _mm256_setzero_ps();
        let mut acc_r2 = _mm256_setzero_ps();
        let mut acc_r3 = _mm256_setzero_ps();

        for j in 0..HRTF_TAPS {
            // SAFETY: `t + 32 <= n` and `j < HRTF_TAPS`, so `t + j + 32 <= n + HRTF_TAPS - 1 <= work.len()`.
            unsafe {
                let hl = _mm256_broadcast_ss(&*hl_ptr.add(j));
                let hr = _mm256_broadcast_ss(&*hr_ptr.add(j));
                let x0 = _mm256_loadu_ps(w_ptr.add(t + j));
                let x1 = _mm256_loadu_ps(w_ptr.add(t + j + 8));
                acc_l0 = _mm256_fmadd_ps(x0, hl, acc_l0);
                acc_r0 = _mm256_fmadd_ps(x0, hr, acc_r0);
                acc_l1 = _mm256_fmadd_ps(x1, hl, acc_l1);
                acc_r1 = _mm256_fmadd_ps(x1, hr, acc_r1);
                let x2 = _mm256_loadu_ps(w_ptr.add(t + j + 16));
                let x3 = _mm256_loadu_ps(w_ptr.add(t + j + 24));
                acc_l2 = _mm256_fmadd_ps(x2, hl, acc_l2);
                acc_r2 = _mm256_fmadd_ps(x2, hr, acc_r2);
                acc_l3 = _mm256_fmadd_ps(x3, hl, acc_l3);
                acc_r3 = _mm256_fmadd_ps(x3, hr, acc_r3);
            }
        }
        // SAFETY: `t + 32 <= n <= out_l.len()` and `out_r.len()`.
        unsafe {
            _mm256_storeu_ps(ol_ptr.add(t), acc_l0);
            _mm256_storeu_ps(ol_ptr.add(t + 8), acc_l1);
            _mm256_storeu_ps(ol_ptr.add(t + 16), acc_l2);
            _mm256_storeu_ps(ol_ptr.add(t + 24), acc_l3);
            _mm256_storeu_ps(or_ptr.add(t), acc_r0);
            _mm256_storeu_ps(or_ptr.add(t + 8), acc_r1);
            _mm256_storeu_ps(or_ptr.add(t + 16), acc_r2);
            _mm256_storeu_ps(or_ptr.add(t + 24), acc_r3);
        }
        t += 32;
    }

    while t + 16 <= n {
        let mut acc_l0 = _mm256_setzero_ps();
        let mut acc_l1 = _mm256_setzero_ps();
        let mut acc_r0 = _mm256_setzero_ps();
        let mut acc_r1 = _mm256_setzero_ps();

        for j in 0..HRTF_TAPS {
            // SAFETY: `t + 16 <= n` and `j < HRTF_TAPS`, so `t + j + 16 <= n + HRTF_TAPS - 1 <= work.len()`.
            unsafe {
                let x0 = _mm256_loadu_ps(w_ptr.add(t + j));
                let x1 = _mm256_loadu_ps(w_ptr.add(t + j + 8));
                let hl = _mm256_broadcast_ss(&*hl_ptr.add(j));
                let hr = _mm256_broadcast_ss(&*hr_ptr.add(j));
                acc_l0 = _mm256_fmadd_ps(x0, hl, acc_l0);
                acc_l1 = _mm256_fmadd_ps(x1, hl, acc_l1);
                acc_r0 = _mm256_fmadd_ps(x0, hr, acc_r0);
                acc_r1 = _mm256_fmadd_ps(x1, hr, acc_r1);
            }
        }
        // SAFETY: `t + 16 <= n <= out_l.len()` and `out_r.len()`.
        unsafe {
            _mm256_storeu_ps(ol_ptr.add(t), acc_l0);
            _mm256_storeu_ps(ol_ptr.add(t + 8), acc_l1);
            _mm256_storeu_ps(or_ptr.add(t), acc_r0);
            _mm256_storeu_ps(or_ptr.add(t + 8), acc_r1);
        }
        t += 16;
    }

    while t + 8 <= n {
        let mut acc_l = _mm256_setzero_ps();
        let mut acc_r = _mm256_setzero_ps();
        for j in 0..HRTF_TAPS {
            // SAFETY: `t + 8 <= n` and `j < HRTF_TAPS`, so `t + j + 8 <= n + HRTF_TAPS - 1 <= work.len()`.
            unsafe {
                let x0 = _mm256_loadu_ps(w_ptr.add(t + j));
                let hl = _mm256_broadcast_ss(&*hl_ptr.add(j));
                let hr = _mm256_broadcast_ss(&*hr_ptr.add(j));
                acc_l = _mm256_fmadd_ps(x0, hl, acc_l);
                acc_r = _mm256_fmadd_ps(x0, hr, acc_r);
            }
        }
        // SAFETY: `t + 8 <= n <= out_l.len()` and `out_r.len()`.
        unsafe {
            _mm256_storeu_ps(ol_ptr.add(t), acc_l);
            _mm256_storeu_ps(or_ptr.add(t), acc_r);
        }
        t += 8;
    }

    while t < n {
        let mut sl = 0.0_f32;
        let mut sr = 0.0_f32;
        let x = &work[t..t + HRTF_TAPS];
        for j in 0..HRTF_TAPS {
            let xv = x[j];
            sl += xv * h_l_rev[j];
            sr += xv * h_r_rev[j];
        }
        out_l[t] = sl;
        out_r[t] = sr;
        t += 1;
    }
}

/// Applies the per-ear fractional ITD delay directly over `dwork` whose `[DELAY_HIST_LEN..DELAY_HIST_LEN + n]`
/// already holds the FIR output samples (avoiding intermediate `fir` buffer copies).
fn apply_frac_delay_in_dwork(
    delay_hist: &mut [f32; DELAY_HIST_LEN],
    smoother: &mut Smoother,
    dwork: &mut [f32; DELAY_HIST_LEN + HRTF_MAX_CHUNK],
    n: usize,
    out: &mut [f32],
    table: &FracDelayTable,
    use_avx2: bool,
) {
    debug_assert!(n <= HRTF_MAX_CHUNK && out.len() >= n);

    if !smoother.is_ramping() {
        let delay = smoother.current().clamp(0.0, MAX_DELAY_SAMPLES);
        if delay <= 1e-6 {
            // Steady zero delay (always true for the ipsilateral ear): only need the last
            // `FRAC_BASE_DELAY` samples from `delay_hist` to produce `out`, then update `delay_hist`.
            let start = DELAY_HIST_LEN - FRAC_BASE_DELAY;
            dwork[start..DELAY_HIST_LEN].copy_from_slice(&delay_hist[start..DELAY_HIST_LEN]);
            out[..n].copy_from_slice(&dwork[start..start + n]);
            if n >= DELAY_HIST_LEN {
                delay_hist.copy_from_slice(&dwork[n..n + DELAY_HIST_LEN]);
            } else {
                delay_hist.copy_within(n..DELAY_HIST_LEN, 0);
                delay_hist[DELAY_HIST_LEN - n..]
                    .copy_from_slice(&dwork[DELAY_HIST_LEN..DELAY_HIST_LEN + n]);
            }
            return;
        }
        dwork[..DELAY_HIST_LEN].copy_from_slice(delay_hist);
        delay_hist.copy_from_slice(&dwork[n..n + DELAY_HIST_LEN]);
        let d_int = delay as usize;
        let frac = delay - (d_int as f32);
        let phase_pos = frac * (FRAC_PHASES as f32);
        let p0 = (phase_pos as usize).min(FRAC_PHASES - 1);
        let alpha = phase_pos - (p0 as f32);
        let c0 = &table.coeffs_rev[p0];
        let d0 = &table.deltas_rev[p0];
        let mut w = [0.0_f32; FRAC_TAPS];
        for j in 0..FRAC_TAPS {
            w[j] = c0[j] + d0[j] * alpha;
        }
        let base = DELAY_HIST_LEN - d_int - FRAC_TAPS;
        convolve_8tap_block(
            &dwork[base..base + n + FRAC_TAPS - 1],
            &w,
            &mut out[..n],
            use_avx2,
        );
        return;
    }

    dwork[..DELAY_HIST_LEN].copy_from_slice(delay_hist);
    delay_hist.copy_from_slice(&dwork[n..n + DELAY_HIST_LEN]);

    // Ramping ITD path: linear slice reads with no ring-buffer bitmasking.
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if use_avx2 {
        // SAFETY: `use_avx2` is verified at runtime via `is_x86_feature_detected!`.
        unsafe {
            apply_frac_delay_ramping_avx2(
                &dwork[..DELAY_HIST_LEN + n],
                smoother,
                &mut out[..n],
                table,
            );
        }
        return;
    }
    #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
    let _ = use_avx2;

    for (t, dst) in out[..n].iter_mut().enumerate() {
        let delay = smoother.next_value().clamp(0.0, MAX_DELAY_SAMPLES);
        let d_int = delay as usize;
        let frac = delay - (d_int as f32);
        let phase_pos = frac * (FRAC_PHASES as f32);
        let p0 = (phase_pos as usize).min(FRAC_PHASES - 1);
        let alpha = phase_pos - (p0 as f32);
        let c0 = &table.coeffs_rev[p0];
        let d0 = &table.deltas_rev[p0];
        let start = DELAY_HIST_LEN + t - d_int - FRAC_TAPS;
        let x = &dwork[start..start + FRAC_TAPS];
        let mut acc_c = 0.0_f32;
        let mut acc_d = 0.0_f32;
        for j in 0..FRAC_TAPS {
            acc_c += x[j] * c0[j];
            acc_d += x[j] * d0[j];
        }
        *dst = acc_c + acc_d * alpha;
    }
}

#[inline]
fn convolve_8tap_block(work: &[f32], w: &[f32; FRAC_TAPS], out: &mut [f32], use_avx2: bool) {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if use_avx2 {
        // SAFETY: `use_avx2` is verified at runtime via `is_x86_feature_detected!`.
        unsafe {
            convolve_8tap_block_avx2(work, w, out);
        }
        return;
    }
    #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
    let _ = use_avx2;

    let n = out.len();
    let mut t = 0usize;
    while t + 8 <= n {
        let mut acc = [0.0_f32; 8];
        for j in 0..FRAC_TAPS {
            let wj = w[j];
            let x = &work[t + j..t + j + 8];
            for lane in 0..8 {
                acc[lane] += x[lane] * wj;
            }
        }
        out[t..t + 8].copy_from_slice(&acc);
        t += 8;
    }
    while t < n {
        let x = &work[t..t + FRAC_TAPS];
        let mut sum = 0.0_f32;
        for j in 0..FRAC_TAPS {
            sum += x[j] * w[j];
        }
        out[t] = sum;
        t += 1;
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2,fma")]
unsafe fn convolve_8tap_block_avx2(work: &[f32], w: &[f32; FRAC_TAPS], out: &mut [f32]) {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;

    let n = out.len();
    debug_assert!(work.len() >= n + FRAC_TAPS - 1);
    let w_ptr = work.as_ptr();
    let out_ptr = out.as_mut_ptr();

    let w0 = _mm256_set1_ps(w[0]);
    let w1 = _mm256_set1_ps(w[1]);
    let w2 = _mm256_set1_ps(w[2]);
    let w3 = _mm256_set1_ps(w[3]);
    let w4 = _mm256_set1_ps(w[4]);
    let w5 = _mm256_set1_ps(w[5]);
    let w6 = _mm256_set1_ps(w[6]);
    let w7 = _mm256_set1_ps(w[7]);

    let mut t = 0usize;
    while t + 16 <= n {
        // SAFETY: `t + 16 <= n` implies `t + 7 + 16 <= n + FRAC_TAPS - 1 <= work.len()`.
        unsafe {
            let mut acc0 = _mm256_mul_ps(_mm256_loadu_ps(w_ptr.add(t)), w0);
            let mut acc1 = _mm256_mul_ps(_mm256_loadu_ps(w_ptr.add(t + 8)), w0);
            acc0 = _mm256_fmadd_ps(_mm256_loadu_ps(w_ptr.add(t + 1)), w1, acc0);
            acc1 = _mm256_fmadd_ps(_mm256_loadu_ps(w_ptr.add(t + 9)), w1, acc1);
            acc0 = _mm256_fmadd_ps(_mm256_loadu_ps(w_ptr.add(t + 2)), w2, acc0);
            acc1 = _mm256_fmadd_ps(_mm256_loadu_ps(w_ptr.add(t + 10)), w2, acc1);
            acc0 = _mm256_fmadd_ps(_mm256_loadu_ps(w_ptr.add(t + 3)), w3, acc0);
            acc1 = _mm256_fmadd_ps(_mm256_loadu_ps(w_ptr.add(t + 11)), w3, acc1);
            acc0 = _mm256_fmadd_ps(_mm256_loadu_ps(w_ptr.add(t + 4)), w4, acc0);
            acc1 = _mm256_fmadd_ps(_mm256_loadu_ps(w_ptr.add(t + 12)), w4, acc1);
            acc0 = _mm256_fmadd_ps(_mm256_loadu_ps(w_ptr.add(t + 5)), w5, acc0);
            acc1 = _mm256_fmadd_ps(_mm256_loadu_ps(w_ptr.add(t + 13)), w5, acc1);
            acc0 = _mm256_fmadd_ps(_mm256_loadu_ps(w_ptr.add(t + 6)), w6, acc0);
            acc1 = _mm256_fmadd_ps(_mm256_loadu_ps(w_ptr.add(t + 14)), w6, acc1);
            acc0 = _mm256_fmadd_ps(_mm256_loadu_ps(w_ptr.add(t + 7)), w7, acc0);
            acc1 = _mm256_fmadd_ps(_mm256_loadu_ps(w_ptr.add(t + 15)), w7, acc1);
            _mm256_storeu_ps(out_ptr.add(t), acc0);
            _mm256_storeu_ps(out_ptr.add(t + 8), acc1);
        }
        t += 16;
    }
    while t + 8 <= n {
        // SAFETY: `t + 8 <= n` implies `t + 7 + 8 = t + 15 <= n + 7 = n + FRAC_TAPS - 1 <= work.len()`.
        unsafe {
            let mut acc = _mm256_mul_ps(_mm256_loadu_ps(w_ptr.add(t)), w0);
            acc = _mm256_fmadd_ps(_mm256_loadu_ps(w_ptr.add(t + 1)), w1, acc);
            acc = _mm256_fmadd_ps(_mm256_loadu_ps(w_ptr.add(t + 2)), w2, acc);
            acc = _mm256_fmadd_ps(_mm256_loadu_ps(w_ptr.add(t + 3)), w3, acc);
            acc = _mm256_fmadd_ps(_mm256_loadu_ps(w_ptr.add(t + 4)), w4, acc);
            acc = _mm256_fmadd_ps(_mm256_loadu_ps(w_ptr.add(t + 5)), w5, acc);
            acc = _mm256_fmadd_ps(_mm256_loadu_ps(w_ptr.add(t + 6)), w6, acc);
            acc = _mm256_fmadd_ps(_mm256_loadu_ps(w_ptr.add(t + 7)), w7, acc);
            _mm256_storeu_ps(out_ptr.add(t), acc);
        }
        t += 8;
    }
    while t < n {
        let x = &work[t..t + FRAC_TAPS];
        let mut sum = 0.0_f32;
        for j in 0..FRAC_TAPS {
            sum += x[j] * w[j];
        }
        out[t] = sum;
        t += 1;
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2,fma")]
unsafe fn apply_frac_delay_ramping_avx2(
    dwork: &[f32],
    smoother: &mut Smoother,
    out: &mut [f32],
    table: &FracDelayTable,
) {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;

    let d_ptr = dwork.as_ptr();
    let out_ptr = out.as_mut_ptr();
    let n = out.len();
    let mut t = 0usize;

    while t + 4 <= n {
        let mut prods = [_mm256_setzero_ps(); 4];
        for (lane, prod) in prods.iter_mut().enumerate() {
            let delay = smoother.next_value().clamp(0.0, MAX_DELAY_SAMPLES);
            let d_int = delay as usize;
            let frac = delay - (d_int as f32);
            let phase_pos = frac * (FRAC_PHASES as f32);
            let p0 = (phase_pos as usize).min(FRAC_PHASES - 1);
            let alpha = phase_pos - (p0 as f32);
            let start = DELAY_HIST_LEN + t + lane - d_int - FRAC_TAPS;
            // SAFETY: `d_int <= MAX_DELAY_SAMPLES < DELAY_HIST_LEN - FRAC_TAPS`, so
            // `start + 8 <= DELAY_HIST_LEN + t + lane <= dwork.len()`. `FracDelayTable` is 32-byte aligned.
            unsafe {
                let x = _mm256_loadu_ps(d_ptr.add(start));
                let c0 = _mm256_load_ps(table.coeffs_rev[p0].as_ptr());
                let d0 = _mm256_load_ps(table.deltas_rev[p0].as_ptr());
                let w = _mm256_fmadd_ps(d0, _mm256_set1_ps(alpha), c0);
                *prod = _mm256_mul_ps(x, w);
            }
        }
        let s01 = _mm256_hadd_ps(prods[0], prods[1]);
        let s23 = _mm256_hadd_ps(prods[2], prods[3]);
        let s0123 = _mm256_hadd_ps(s01, s23);
        let lo = _mm256_castps256_ps128(s0123);
        let hi = _mm256_extractf128_ps::<1>(s0123);
        // SAFETY: `t + 4 <= n == out.len()`.
        unsafe {
            _mm_storeu_ps(out_ptr.add(t), _mm_add_ps(lo, hi));
        }
        t += 4;
    }

    while t < n {
        let delay = smoother.next_value().clamp(0.0, MAX_DELAY_SAMPLES);
        let d_int = delay as usize;
        let frac = delay - (d_int as f32);
        let phase_pos = frac * (FRAC_PHASES as f32);
        let p0 = (phase_pos as usize).min(FRAC_PHASES - 1);
        let alpha = phase_pos - (p0 as f32);
        let start = DELAY_HIST_LEN + t - d_int - FRAC_TAPS;
        // SAFETY: `d_int <= MAX_DELAY_SAMPLES < DELAY_HIST_LEN - FRAC_TAPS`, so
        // `start + 8 <= DELAY_HIST_LEN + t <= dwork.len()`. `FracDelayTable` is 32-byte aligned.
        unsafe {
            let x = _mm256_loadu_ps(d_ptr.add(start));
            let c0 = _mm256_load_ps(table.coeffs_rev[p0].as_ptr());
            let d0 = _mm256_load_ps(table.deltas_rev[p0].as_ptr());
            let w = _mm256_fmadd_ps(d0, _mm256_set1_ps(alpha), c0);
            let prod = _mm256_mul_ps(x, w);
            let hi = _mm256_extractf128_ps::<1>(prod);
            let lo = _mm256_castps256_ps128(prod);
            let s128 = _mm_add_ps(lo, hi);
            let shuf = _mm_movehdup_ps(s128);
            let sums = _mm_add_ps(s128, shuf);
            let shuf2 = _mm_movehl_ps(shuf, sums);
            out[t] = _mm_cvtss_f32(_mm_add_ss(sums, shuf2));
        }
        t += 1;
    }
}
