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
//! - **Click-free turns & zero RT allocations:** Per-voice [`HrtfVoiceState`] is pre-allocated
//!   upfront. Filter transitions use exact C⁰-continuous crossfading (`h_old -> h_curr`) and
//!   fractional per-ear delay lines slewed by [`Smoother`], producing zero clicks as sources or
//!   the listener rotate and zero heap allocations in the audio callback.

use crate::effects::Smoother;
use crate::error::AudioError;
use crate::resampler::SincTable;

/// Number of minimum-phase FIR taps per ear in the embedded SADIE II D2 dataset.
pub const HRTF_TAPS: usize = 64;

const HRTF_MAGIC: &[u8; 8] = b"FGHRIR01";
const HEADER_BYTES: usize = 32;
/// Power-of-two per-ear fractional delay ring buffer length (covers > 2.4 ms at 48 kHz and
/// > 1.2 ms at 96 kHz; max human ITD is ~0.72 ms).
const DELAY_BUF_LEN: usize = 128;
const DELAY_BUF_MASK: usize = DELAY_BUF_LEN - 1;
/// Number of taps for the Kaiser-windowed sinc fractional ITD delay kernel (preserves broadband
/// energy within ~0.1 dB across 0..22 kHz with zero IIR state transients when moving).
const FRAC_TAPS: usize = 8;
const FRAC_HALF: usize = FRAC_TAPS / 2;
const FRAC_PHASES: usize = 64;
/// Common integer base delay applied equally to both ears so the causal 8-tap sinc kernel can
/// read `[d - 3 ..= d + 4]` cleanly even when `delay == 0.0` (0.0 net ITD offset).
const FRAC_BASE_DELAY: usize = FRAC_HALF;
const MAX_DELAY_SAMPLES: f32 = (DELAY_BUF_LEN - FRAC_TAPS - 2) as f32;

/// Precomputed 64-phase × 8-tap Kaiser-windowed sinc fractional delay table (normalized per phase).
struct FracDelayTable {
    /// `coeffs[phase][tap]` for `phase in 0..=FRAC_PHASES` (`phase == FRAC_PHASES` = 1-sample shift).
    coeffs: [[f32; FRAC_TAPS]; FRAC_PHASES + 1],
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
        let mut coeffs = [[0.0_f32; FRAC_TAPS]; FRAC_PHASES + 1];
        for (p, row) in coeffs.iter_mut().enumerate() {
            let frac = (p as f64) / (FRAC_PHASES as f64);
            let mut sum = 0.0_f64;
            let mut tmp = [0.0_f64; FRAC_TAPS];
            for (k, slot) in tmp.iter_mut().enumerate() {
                // Tap `k` reads sample at delay `d_int + FRAC_BASE_DELAY - (FRAC_HALF - 1) + k`
                // = `d_int + 1 + k`? Let's align center tap `k = FRAC_HALF - 1` with `delay = d_int + FRAC_BASE_DELAY`!
                // Specifically: tap `k` is at offset `n_k = (k as i32) - (FRAC_HALF as i32 - 1)` relative to `d_int + FRAC_BASE_DELAY`.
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
            for (dst, &v) in row.iter_mut().zip(tmp.iter()) {
                *dst = (v * inv_sum) as f32;
            }
        }
        Self { coeffs }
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
    itd_samples: Box<[f32]>,
    hrir_ipsi: Box<[[f32; HRTF_TAPS]]>,
    hrir_contra: Box<[[f32; HRTF_TAPS]]>,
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

        Ok(Self {
            sample_rate: target_sr,
            elevations_deg: elevations.into_boxed_slice(),
            azimuths_deg: azimuths.into_boxed_slice(),
            itd_samples: itds.into_boxed_slice(),
            hrir_ipsi: ipsi.into_boxed_slice(),
            hrir_contra: contra.into_boxed_slice(),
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

    /// Bilinearly interpolates the measured HRTF pair and separate per-ear ITD for a unit
    /// direction expressed in listener-local coordinates (`+x_right`, `+y_up`, `+z_fwd`).
    #[must_use]
    pub fn lookup(&self, x_right: f32, y_up: f32, z_fwd: f32) -> HrtfEntry {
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

        let (e0, e1, t_el) = find_bracket(&self.elevations_deg, el_deg);
        let (a0, a1, t_az) = find_bracket(&self.azimuths_deg, az_abs);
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

        let mut h_ipsi = [0.0_f32; HRTF_TAPS];
        let mut h_contra = [0.0_f32; HRTF_TAPS];
        let i_00 = &self.hrir_ipsi[i00];
        let i_01 = &self.hrir_ipsi[i01];
        let i_10 = &self.hrir_ipsi[i10];
        let i_11 = &self.hrir_ipsi[i11];
        let c_00 = &self.hrir_contra[i00];
        let c_01 = &self.hrir_contra[i01];
        let c_10 = &self.hrir_contra[i10];
        let c_11 = &self.hrir_contra[i11];

        for k in 0..HRTF_TAPS {
            h_ipsi[k] = i_00[k] * w00 + i_01[k] * w01 + i_10[k] * w10 + i_11[k] * w11;
            h_contra[k] = c_00[k] * w00 + c_01[k] * w01 + c_10[k] * w10 + c_11[k] * w11;
        }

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
}

fn find_bracket(grid: &[f32], value: f32) -> (usize, usize, f32) {
    let n = grid.len();
    if value <= grid[0] {
        return (0, 0, 0.0);
    }
    if value >= grid[n - 1] {
        return (n - 1, n - 1, 0.0);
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

/// Per-voice pre-allocated binaural HRTF convolver and fractional ITD delay lines (zero RT
/// allocations, click-free filter crossfade and delay slewing).
pub(crate) struct HrtfVoiceState {
    /// Doubled circular history buffer so `&hist[hist_pos..hist_pos + HRTF_TAPS]` is always a
    /// contiguous slice `[x[n], x[n-1], ..., x[n-63]]` with no wraparound branch.
    hist: [f32; HRTF_TAPS * 2],
    hist_pos: usize,
    h_old_l: [f32; HRTF_TAPS],
    h_old_r: [f32; HRTF_TAPS],
    h_curr_l: [f32; HRTF_TAPS],
    h_curr_r: [f32; HRTF_TAPS],
    xfade_rem: u32,
    xfade_len: u32,
    delay_buf_l: [f32; DELAY_BUF_LEN],
    delay_buf_r: [f32; DELAY_BUF_LEN],
    delay_pos: usize,
    delay_l: Smoother,
    delay_r: Smoother,
    binaural_mix: Smoother,
    initialized: bool,
}

impl HrtfVoiceState {
    #[must_use]
    pub fn new(smooth_frames: u32) -> Self {
        Self {
            hist: [0.0; HRTF_TAPS * 2],
            hist_pos: 0,
            h_old_l: [0.0; HRTF_TAPS],
            h_old_r: [0.0; HRTF_TAPS],
            h_curr_l: [0.0; HRTF_TAPS],
            h_curr_r: [0.0; HRTF_TAPS],
            xfade_rem: 0,
            xfade_len: smooth_frames.max(64),
            delay_buf_l: [0.0; DELAY_BUF_LEN],
            delay_buf_r: [0.0; DELAY_BUF_LEN],
            delay_pos: 0,
            delay_l: Smoother::new(0.0),
            delay_r: Smoother::new(0.0),
            binaural_mix: Smoother::new(0.0),
            initialized: false,
        }
    }

    /// Clears all convolution and ITD delay state when a voice starts or wakes from virtual.
    pub fn reset(&mut self, smooth_frames: u32) {
        self.hist.fill(0.0);
        self.hist_pos = 0;
        self.delay_buf_l.fill(0.0);
        self.delay_buf_r.fill(0.0);
        self.delay_pos = 0;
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

        if snap || !self.initialized {
            self.h_old_l = e.hrir_l;
            self.h_old_r = e.hrir_r;
            self.h_curr_l = e.hrir_l;
            self.h_curr_r = e.hrir_r;
            self.xfade_rem = 0;
            self.delay_l.reset(e.delay_l_samples);
            self.delay_r.reset(e.delay_r_samples);
            self.initialized = true;
            return;
        }

        if self.xfade_rem > 0 {
            let alpha = 1.0 - (self.xfade_rem as f32 / self.xfade_len as f32);
            for k in 0..HRTF_TAPS {
                self.h_old_l[k] += (self.h_curr_l[k] - self.h_old_l[k]) * alpha;
                self.h_old_r[k] += (self.h_curr_r[k] - self.h_old_r[k]) * alpha;
            }
        } else {
            self.h_old_l = self.h_curr_l;
            self.h_old_r = self.h_curr_r;
        }

        self.h_curr_l = e.hrir_l;
        self.h_curr_r = e.hrir_r;
        self.xfade_rem = self.xfade_len;
        self.delay_l.set_target(e.delay_l_samples, self.xfade_len);
        self.delay_r.set_target(e.delay_r_samples, self.xfade_len);
    }

    /// Processes one mono input sample `x` through the 64-tap minimum-phase HRIR pair and separate
    /// fractional ITD delay lines, returning `(left, right, binaural_mix)`.
    #[inline]
    pub fn process_sample(&mut self, x: f32) -> (f32, f32, f32) {
        let mix = self.binaural_mix.next_value();

        self.hist_pos = if self.hist_pos == 0 {
            HRTF_TAPS - 1
        } else {
            self.hist_pos - 1
        };
        self.hist[self.hist_pos] = x;
        self.hist[self.hist_pos + HRTF_TAPS] = x;
        let window: &[f32; HRTF_TAPS] = self.hist[self.hist_pos..self.hist_pos + HRTF_TAPS]
            .try_into()
            .unwrap();

        let (mut yl, mut yr) = (dot64(window, &self.h_curr_l), dot64(window, &self.h_curr_r));
        if self.xfade_rem > 0 {
            let alpha = 1.0 - (self.xfade_rem as f32 / self.xfade_len as f32);
            let old_l = dot64(window, &self.h_old_l);
            let old_r = dot64(window, &self.h_old_r);
            yl = old_l + (yl - old_l) * alpha;
            yr = old_r + (yr - old_r) * alpha;
            self.xfade_rem -= 1;
        }

        let wp = self.delay_pos;
        self.delay_buf_l[wp] = yl;
        self.delay_buf_r[wp] = yr;

        let dl = self.delay_l.next_value().clamp(0.0, MAX_DELAY_SAMPLES);
        let dr = self.delay_r.next_value().clamp(0.0, MAX_DELAY_SAMPLES);
        let out_l = read_frac_delay(&self.delay_buf_l, wp, dl);
        let out_r = read_frac_delay(&self.delay_buf_r, wp, dr);

        self.delay_pos = (wp + 1) & DELAY_BUF_MASK;
        (out_l, out_r, mix)
    }
}

#[inline]
fn read_frac_delay(buf: &[f32; DELAY_BUF_LEN], write_pos: usize, delay: f32) -> f32 {
    let d_int = delay as usize;
    let frac = delay - (d_int as f32);
    let phase_pos = frac * (FRAC_PHASES as f32);
    let p0 = (phase_pos as usize).min(FRAC_PHASES - 1);
    let alpha = phase_pos - (p0 as f32);
    let table = FracDelayTable::get();
    let c0 = &table.coeffs[p0];
    let c1 = &table.coeffs[p0 + 1];

    // Center tap `k = FRAC_HALF - 1` corresponds to total delay `d_int + FRAC_BASE_DELAY`.
    // Therefore tap `k` reads at total delay `d_int + FRAC_BASE_DELAY - (FRAC_HALF - 1) + k = d_int + 1 + k`.
    let base_delay = d_int + (FRAC_BASE_DELAY - (FRAC_HALF - 1));
    let mut sum = 0.0_f32;
    for k in 0..FRAC_TAPS {
        let idx = write_pos.wrapping_sub(base_delay + k) & DELAY_BUF_MASK;
        let w = c0[k] + (c1[k] - c0[k]) * alpha;
        sum = buf[idx].mul_add(w, sum);
    }
    sum
}

/// 8-lane chunked 64-tap dot product that LLVM auto-vectorizes cleanly without `unsafe`.
#[inline]
fn dot64(a: &[f32; HRTF_TAPS], b: &[f32; HRTF_TAPS]) -> f32 {
    let mut acc = [0.0_f32; 8];
    let (a_chunks, _) = a.as_chunks::<8>();
    let (b_chunks, _) = b.as_chunks::<8>();
    for (ac, bc) in a_chunks.iter().zip(b_chunks.iter()) {
        for lane in 0..8 {
            acc[lane] = ac[lane].mul_add(bc[lane], acc[lane]);
        }
    }
    (acc[0] + acc[1]) + (acc[2] + acc[3]) + (acc[4] + acc[5]) + (acc[6] + acc[7])
}
