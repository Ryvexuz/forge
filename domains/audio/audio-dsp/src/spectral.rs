//! Spectral analysis and overlap-add FFT convolution backed by `core/numerics` (`rustfft`).

use crate::block::Block;
use crate::processor::{DspError, Processor};
use core::f32::consts::PI;
use numerics::fft::{FftComplex, FftPlanF32};

/// Generates a symmetric Hann window of length `len`.
pub fn hann_window(len: usize) -> Result<Vec<f32>, DspError> {
    if len == 0 {
        return Err(DspError::InvalidConfig("window length must be > 0".into()));
    }
    if len == 1 {
        return Ok(vec![1.0]);
    }
    let denom = (len - 1) as f32;
    Ok((0..len)
        .map(|i| 0.5 * (1.0 - (2.0 * PI * (i as f32) / denom).cos()))
        .collect())
}

/// Real-time spectral analyzer with pre-allocated scratch buffers (supports arbitrary non-zero FFT sizes).
pub struct SpectralAnalyzer {
    plan: FftPlanF32,
    half_plan: Option<FftPlanF32>,
    half_twiddles: Vec<FftComplex<f32>>,
    window: Vec<f32>,
    buf: Vec<FftComplex<f32>>,
    scratch: Vec<FftComplex<f32>>,
}

impl SpectralAnalyzer {
    pub fn new(fft_size: usize) -> Result<Self, DspError> {
        let plan = FftPlanF32::new(fft_size)
            .map_err(|e| DspError::InvalidConfig(format!("invalid FFT size {fft_size}: {e}")))?;
        let (half_plan, half_twiddles) = if fft_size >= 4 && fft_size.is_multiple_of(2) {
            let m = fft_size / 2;
            let hp = FftPlanF32::new(m)
                .map_err(|e| DspError::InvalidConfig(format!("invalid half FFT size {m}: {e}")))?;
            let tw_len = m / 2 + 1;
            let mut tw = Vec::with_capacity(tw_len);
            let step = -2.0 * core::f64::consts::PI / (fft_size as f64);
            for k in 0..tw_len {
                let (s, c) = (step * (k as f64)).sin_cos();
                tw.push(FftComplex::new(c as f32, s as f32));
            }
            (Some(hp), tw)
        } else {
            (None, Vec::new())
        };
        let window = hann_window(fft_size)?;
        let buf = vec![FftComplex::new(0.0, 0.0); fft_size];
        let mut scratch = plan.alloc_scratch();
        if let Some(ref hp) = half_plan {
            let half_scratch = hp.alloc_scratch();
            if half_scratch.len() > scratch.len() {
                scratch = half_scratch;
            }
        }
        Ok(Self {
            plan,
            half_plan,
            half_twiddles,
            window,
            buf,
            scratch,
        })
    }

    #[inline]
    pub fn fft_size(&self) -> usize {
        self.plan.len()
    }

    /// Computes unwindowed forward complex FFT in-place without heap allocations.
    pub fn fft_in_place(&mut self, buf: &mut [FftComplex<f32>]) -> Result<(), DspError> {
        self.plan
            .forward_in_place_with_scratch(buf, &mut self.scratch)
            .map_err(|e| DspError::BlockMismatch(e.to_string()))
    }

    /// Computes normalized inverse complex FFT in-place without heap allocations.
    pub fn ifft_in_place(&mut self, buf: &mut [FftComplex<f32>]) -> Result<(), DspError> {
        self.plan
            .inverse_in_place_with_scratch(buf, &mut self.scratch)
            .map_err(|e| DspError::BlockMismatch(e.to_string()))
    }

    /// Computes Hann-windowed magnitude spectrum `|X[k]|` for `input.len() == fft_size`.
    pub fn magnitude_spectrum(
        &mut self,
        input: &[f32],
        out_magnitudes: &mut [f32],
    ) -> Result<(), DspError> {
        let n = self.plan.len();
        if input.len() != n || out_magnitudes.len() != n {
            return Err(DspError::BlockMismatch(format!(
                "expected slice length {n}, got input={} out={}",
                input.len(),
                out_magnitudes.len()
            )));
        }
        if let Some(ref half_plan) = self.half_plan {
            let m = n / 2;
            let half_buf = &mut self.buf[..m];
            let (in_pairs, _) = input.as_chunks::<2>();
            let (win_pairs, _) = self.window.as_chunks::<2>();
            for ((dst, &[s0, s1]), &[w0, w1]) in half_buf.iter_mut().zip(in_pairs).zip(win_pairs) {
                dst.re = s0 * w0;
                dst.im = s1 * w1;
            }
            half_plan
                .forward_in_place_with_scratch(half_buf, &mut self.scratch)
                .map_err(|e| DspError::BlockMismatch(e.to_string()))?;
            let z0 = half_buf[0];
            out_magnitudes[0] = (z0.re + z0.im).abs();
            out_magnitudes[m] = (z0.re - z0.im).abs();
            let half_m = m / 2;
            for k in 1..=half_m {
                let zk = half_buf[k];
                let zmk = half_buf[m - k];
                let e_re = 0.5 * (zk.re + zmk.re);
                let e_im = 0.5 * (zk.im - zmk.im);
                let o_re = 0.5 * (zk.im + zmk.im);
                let o_im = 0.5 * (zmk.re - zk.re);
                let tw = self.half_twiddles[k];
                let wo_re = tw.re * o_re - tw.im * o_im;
                let wo_im = tw.re * o_im + tw.im * o_re;

                let xk_re = e_re + wo_re;
                let xk_im = e_im + wo_im;
                let mag_k = (xk_re * xk_re + xk_im * xk_im).sqrt();
                out_magnitudes[k] = mag_k;
                out_magnitudes[n - k] = mag_k;

                let mk = m - k;
                if mk != k {
                    let xmk_re = e_re - wo_re;
                    let xmk_im = e_im - wo_im;
                    let mag_mk = (xmk_re * xmk_re + xmk_im * xmk_im).sqrt();
                    out_magnitudes[mk] = mag_mk;
                    out_magnitudes[m + k] = mag_mk;
                }
            }
            return Ok(());
        }
        for ((dst, &s), &w) in self
            .buf
            .iter_mut()
            .zip(input.iter())
            .zip(self.window.iter())
        {
            dst.re = s * w;
            dst.im = 0.0;
        }
        self.plan
            .forward_in_place_with_scratch(&mut self.buf, &mut self.scratch)
            .map_err(|e| DspError::BlockMismatch(e.to_string()))?;
        for (dst, c) in out_magnitudes.iter_mut().zip(self.buf.iter()) {
            *dst = (c.re * c.re + c.im * c.im).sqrt();
        }
        Ok(())
    }
}

/// Real-time overlap-add FFT convolver implementing [`Processor`].
pub struct FftConvolver {
    ir: Vec<f32>,
    block_size: usize,
    fft_len: usize,
    plan: FftPlanF32,
    ir_spectrum: Vec<FftComplex<f32>>,
    time_buf: Vec<FftComplex<f32>>,
    scratch: Vec<FftComplex<f32>>,
    overlap: Vec<Vec<f32>>,
    prepared: bool,
}

impl FftConvolver {
    /// Creates an overlap-add FFT convolver for impulse response `ir` and max block size `block_size`.
    pub fn new(ir: Vec<f32>, block_size: usize) -> Result<Self, DspError> {
        if ir.is_empty() {
            return Err(DspError::InvalidConfig(
                "convolution impulse response must not be empty".into(),
            ));
        }
        if ir.iter().any(|x| !x.is_finite()) {
            return Err(DspError::InvalidConfig(
                "convolution impulse response must be finite".into(),
            ));
        }
        if block_size == 0 {
            return Err(DspError::InvalidConfig(
                "convolution block_size must be > 0".into(),
            ));
        }
        let min_fft = block_size.checked_add(ir.len() - 1).ok_or_else(|| {
            DspError::InvalidConfig("convolution FFT length overflows usize".into())
        })?;
        let fft_len = min_fft.next_power_of_two();
        let plan = FftPlanF32::new(fft_len)
            .map_err(|e| DspError::InvalidConfig(format!("invalid FFT size {fft_len}: {e}")))?;
        let mut scratch = plan.alloc_scratch();
        let mut ir_spectrum = vec![FftComplex::new(0.0, 0.0); fft_len];
        for (dst, &h) in ir_spectrum.iter_mut().zip(ir.iter()) {
            dst.re = h;
        }
        plan.forward_in_place_with_scratch(&mut ir_spectrum, &mut scratch)
            .map_err(|e| DspError::InvalidConfig(e.to_string()))?;

        let time_buf = vec![FftComplex::new(0.0, 0.0); fft_len];
        Ok(Self {
            ir,
            block_size,
            fft_len,
            plan,
            ir_spectrum,
            time_buf,
            scratch,
            overlap: Vec::new(),
            prepared: false,
        })
    }

    #[inline]
    pub fn fft_len(&self) -> usize {
        self.fft_len
    }

    #[inline]
    pub fn ir_len(&self) -> usize {
        self.ir.len()
    }

    fn ensure_channels(&mut self, channels: usize) {
        let overlap_len = self.ir.len().saturating_sub(1);
        if self.overlap.len() != channels {
            self.overlap = vec![vec![0.0_f32; overlap_len]; channels];
        } else {
            for ch in &mut self.overlap {
                if ch.len() != overlap_len {
                    ch.resize(overlap_len, 0.0);
                }
            }
        }
    }
}

impl Processor for FftConvolver {
    fn prepare(&mut self, _sample_rate: u32, max_frames: usize) -> Result<(), DspError> {
        if max_frames > self.block_size {
            return Err(DspError::InvalidConfig(format!(
                "FftConvolver block_size ({}) < max_frames ({max_frames})",
                self.block_size
            )));
        }
        self.ensure_channels(2);
        for ch in &mut self.overlap {
            ch.fill(0.0);
        }
        self.prepared = true;
        Ok(())
    }

    fn process(&mut self, block: &mut Block) -> Result<(), DspError> {
        if !self.prepared {
            return Err(DspError::InvalidConfig(
                "FftConvolver::process called before prepare".into(),
            ));
        }
        let frames = block.frames();
        if frames == 0 {
            return Ok(());
        }
        let channels = block.channels();
        self.ensure_channels(channels);
        let overlap_len = self.ir.len().saturating_sub(1);

        let mut offset = 0usize;
        while offset < frames {
            let chunk = (frames - offset).min(self.block_size);
            let samples = block.samples_mut();
            let mut ch = 0usize;
            // Pack pairs of real channels into `re + i * im` for a single complex FFT/IFFT
            // since the impulse response is real-valued.
            while ch + 1 < channels {
                if channels == 2 {
                    let base = offset * 2;
                    let (src_pairs, _) = samples[base..base + chunk * 2].as_chunks::<2>();
                    for (dst, &[l, r]) in self.time_buf[..chunk].iter_mut().zip(src_pairs) {
                        dst.re = l;
                        dst.im = r;
                    }
                } else {
                    for (f, dst) in self.time_buf[..chunk].iter_mut().enumerate() {
                        let base = (offset + f) * channels + ch;
                        *dst = FftComplex::new(samples[base], samples[base + 1]);
                    }
                }
                self.time_buf[chunk..].fill(FftComplex::new(0.0, 0.0));
                self.plan
                    .forward_in_place_with_scratch(&mut self.time_buf, &mut self.scratch)
                    .map_err(|e| DspError::BlockMismatch(e.to_string()))?;
                for (x, &h) in self.time_buf.iter_mut().zip(self.ir_spectrum.iter()) {
                    *x *= h;
                }
                self.plan
                    .inverse_in_place_with_scratch(&mut self.time_buf, &mut self.scratch)
                    .map_err(|e| DspError::BlockMismatch(e.to_string()))?;

                let (ov_left, ov_right) = self.overlap.split_at_mut(ch + 1);
                let ov0 = &mut ov_left[ch];
                let ov1 = &mut ov_right[0];
                let ov_use = chunk.min(overlap_len);
                if channels == 2 {
                    let base = offset * 2;
                    let (dst_pairs, _) = samples[base..base + chunk * 2].as_chunks_mut::<2>();
                    for ((dst, &c), (&o0, &o1)) in dst_pairs[..ov_use]
                        .iter_mut()
                        .zip(&self.time_buf[..ov_use])
                        .zip(ov0[..ov_use].iter().zip(&ov1[..ov_use]))
                    {
                        dst[0] = c.re + o0;
                        dst[1] = c.im + o1;
                    }
                    for (dst, &c) in dst_pairs[ov_use..chunk]
                        .iter_mut()
                        .zip(&self.time_buf[ov_use..chunk])
                    {
                        dst[0] = c.re;
                        dst[1] = c.im;
                    }
                } else {
                    for (f, (&c, (&o0, &o1))) in self.time_buf[..ov_use]
                        .iter()
                        .zip(ov0[..ov_use].iter().zip(&ov1[..ov_use]))
                        .enumerate()
                    {
                        let base = (offset + f) * channels + ch;
                        samples[base] = c.re + o0;
                        samples[base + 1] = c.im + o1;
                    }
                    for (f, &c) in self.time_buf[ov_use..chunk].iter().enumerate() {
                        let base = (offset + ov_use + f) * channels + ch;
                        samples[base] = c.re;
                        samples[base + 1] = c.im;
                    }
                }
                if overlap_len > 0 {
                    if chunk < overlap_len {
                        let keep = overlap_len - chunk;
                        for k in 0..keep {
                            let c = self.time_buf[chunk + k];
                            ov0[k] = ov0[k + chunk] + c.re;
                            ov1[k] = ov1[k + chunk] + c.im;
                        }
                        for k in keep..overlap_len {
                            let c = self.time_buf[chunk + k];
                            ov0[k] = c.re;
                            ov1[k] = c.im;
                        }
                    } else {
                        for k in 0..overlap_len {
                            let c = self.time_buf[chunk + k];
                            ov0[k] = c.re;
                            ov1[k] = c.im;
                        }
                    }
                }
                ch += 2;
            }
            if ch < channels {
                for f in 0..chunk {
                    self.time_buf[f] = FftComplex::new(samples[(offset + f) * channels + ch], 0.0);
                }
                self.time_buf[chunk..].fill(FftComplex::new(0.0, 0.0));
                self.plan
                    .forward_in_place_with_scratch(&mut self.time_buf, &mut self.scratch)
                    .map_err(|e| DspError::BlockMismatch(e.to_string()))?;
                for (x, &h) in self.time_buf.iter_mut().zip(self.ir_spectrum.iter()) {
                    *x *= h;
                }
                self.plan
                    .inverse_in_place_with_scratch(&mut self.time_buf, &mut self.scratch)
                    .map_err(|e| DspError::BlockMismatch(e.to_string()))?;

                let ov = &mut self.overlap[ch];
                let ov_use = chunk.min(overlap_len);
                for f in 0..ov_use {
                    samples[(offset + f) * channels + ch] = self.time_buf[f].re + ov[f];
                }
                for f in ov_use..chunk {
                    samples[(offset + f) * channels + ch] = self.time_buf[f].re;
                }
                if overlap_len > 0 {
                    if chunk < overlap_len {
                        let keep = overlap_len - chunk;
                        for k in 0..keep {
                            ov[k] = ov[k + chunk] + self.time_buf[chunk + k].re;
                        }
                        for k in keep..overlap_len {
                            ov[k] = self.time_buf[chunk + k].re;
                        }
                    } else {
                        for k in 0..overlap_len {
                            ov[k] = self.time_buf[chunk + k].re;
                        }
                    }
                }
            }
            offset += chunk;
        }
        Ok(())
    }
}

/// Reference time-domain linear convolution (`O(N * M)`) for parity verification.
pub fn convolve_time_domain(signal: &[f32], ir: &[f32]) -> Vec<f32> {
    if signal.is_empty() || ir.is_empty() {
        return Vec::new();
    }
    let mut out = vec![0.0_f32; signal.len() + ir.len() - 1];
    for (i, &x) in signal.iter().enumerate() {
        for (j, &h) in ir.iter().enumerate() {
            out[i + j] += x * h;
        }
    }
    out
}
