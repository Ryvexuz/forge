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
    window: Vec<f32>,
    buf: Vec<FftComplex<f32>>,
    scratch: Vec<FftComplex<f32>>,
}

impl SpectralAnalyzer {
    pub fn new(fft_size: usize) -> Result<Self, DspError> {
        let plan = FftPlanF32::new(fft_size)
            .map_err(|e| DspError::InvalidConfig(format!("invalid FFT size {fft_size}: {e}")))?;
        let window = hann_window(fft_size)?;
        let buf = vec![FftComplex::new(0.0, 0.0); fft_size];
        let scratch = plan.alloc_scratch();
        Ok(Self {
            plan,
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
        for ((dst, &s), &w) in self.buf.iter_mut().zip(input.iter()).zip(self.window.iter()) {
            dst.re = s * w;
            dst.im = 0.0;
        }
        self.plan
            .forward_in_place_with_scratch(&mut self.buf, &mut self.scratch)
            .map_err(|e| DspError::BlockMismatch(e.to_string()))?;
        for (dst, c) in out_magnitudes.iter_mut().zip(self.buf.iter()) {
            *dst = c.norm();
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
    chunk_in: Vec<f32>,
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
        let min_fft = block_size
            .checked_add(ir.len() - 1)
            .ok_or_else(|| DspError::InvalidConfig("convolution FFT length overflows usize".into()))?;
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
        let chunk_in = vec![0.0_f32; block_size];
        Ok(Self {
            ir,
            block_size,
            fft_len,
            plan,
            ir_spectrum,
            time_buf,
            scratch,
            overlap: Vec::new(),
            chunk_in,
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
            for ch in 0..channels {
                for f in 0..chunk {
                    self.chunk_in[f] = samples[(offset + f) * channels + ch];
                }
                self.time_buf.fill(FftComplex::new(0.0, 0.0));
                for (dst, &x) in self.time_buf.iter_mut().zip(self.chunk_in[..chunk].iter()) {
                    dst.re = x;
                }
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
                for f in 0..chunk {
                    let prev_ov = if f < overlap_len { ov[f] } else { 0.0 };
                    samples[(offset + f) * channels + ch] = self.time_buf[f].re + prev_ov;
                }
                // Shift remaining overlap tail and accumulate new tail from `chunk..chunk+overlap_len`.
                if overlap_len > 0 {
                    if chunk < overlap_len {
                        ov.copy_within(chunk..overlap_len, 0);
                        ov[overlap_len - chunk..].fill(0.0);
                    } else {
                        ov.fill(0.0);
                    }
                    for k in 0..overlap_len {
                        ov[k] += self.time_buf[chunk + k].re;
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
