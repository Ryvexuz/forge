use crate::block::Block;
use crate::processor::{DspError, Processor};
use core::f64::consts::PI;

/// Simple linear gain effect.
#[derive(Debug, Clone, Copy)]
pub struct GainEffect {
    pub gain: f32,
}

impl GainEffect {
    pub fn new(gain: f32) -> Result<Self, DspError> {
        if !gain.is_finite() {
            return Err(DspError::InvalidConfig("gain must be finite".into()));
        }
        Ok(Self { gain })
    }
}

impl Processor for GainEffect {
    fn prepare(&mut self, _sample_rate: u32, _max_frames: usize) -> Result<(), DspError> {
        if !self.gain.is_finite() {
            return Err(DspError::InvalidConfig("gain must be finite".into()));
        }
        Ok(())
    }

    fn process(&mut self, block: &mut Block) -> Result<(), DspError> {
        if !self.gain.is_finite() {
            return Err(DspError::InvalidConfig("gain must be finite".into()));
        }
        let g = self.gain;
        for sample in block.samples_mut() {
            *sample *= g;
        }
        Ok(())
    }
}

/// Exact integer-sample delay line using a pre-allocated per-channel ring buffer.
#[derive(Debug, Clone)]
pub struct DelayEffect {
    delay_samples: usize,
    channels: usize,
    buffer: Vec<f32>,
    write_pos: usize,
    prepared: bool,
}

impl DelayEffect {
    /// Creates a delay effect defaulting to 2 channels (resizes if processed with another channel count after `prepare`).
    pub fn new(delay_samples: usize) -> Self {
        Self::with_channels(delay_samples, 2)
    }

    /// Creates a delay effect configured for an explicit channel count.
    pub fn with_channels(delay_samples: usize, channels: usize) -> Self {
        Self {
            delay_samples,
            channels: channels.max(1),
            buffer: Vec::new(),
            write_pos: 0,
            prepared: false,
        }
    }

    pub fn delay_samples(&self) -> usize {
        self.delay_samples
    }
}

impl Processor for DelayEffect {
    fn prepare(&mut self, _sample_rate: u32, _max_frames: usize) -> Result<(), DspError> {
        self.write_pos = 0;
        self.prepared = true;
        if self.delay_samples == 0 {
            self.buffer.clear();
            return Ok(());
        }
        let total = self
            .delay_samples
            .checked_mul(self.channels)
            .ok_or_else(|| DspError::InvalidConfig("delay buffer size overflows usize".into()))?;
        self.buffer.resize(total, 0.0);
        self.buffer.fill(0.0);
        Ok(())
    }

    fn process(&mut self, block: &mut Block) -> Result<(), DspError> {
        if self.delay_samples == 0 {
            return Ok(());
        }
        if !self.prepared {
            return Err(DspError::InvalidConfig(
                "DelayEffect::process called before prepare".into(),
            ));
        }
        let channels = block.channels();
        if channels != self.channels {
            let total = self.delay_samples.checked_mul(channels).ok_or_else(|| {
                DspError::InvalidConfig("delay buffer size overflows usize".into())
            })?;
            self.channels = channels;
            self.buffer.resize(total, 0.0);
            self.buffer.fill(0.0);
            self.write_pos = 0;
        }
        let frames = block.frames();
        let samples = block.samples_mut();
        let total_samples = frames * channels;
        let ring_len = self.delay_samples * channels;
        let mut ring_pos = self.write_pos * channels;
        let mut offset = 0usize;
        while offset < total_samples {
            let take = (total_samples - offset).min(ring_len - ring_pos);
            samples[offset..offset + take]
                .swap_with_slice(&mut self.buffer[ring_pos..ring_pos + take]);
            offset += take;
            ring_pos += take;
            if ring_pos == ring_len {
                ring_pos = 0;
            }
        }
        self.write_pos = ring_pos / channels;
        Ok(())
    }
}

/// Normalized RBJ biquad filter coefficients (`a0 = 1.0`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BiquadCoeffs {
    pub b0: f64,
    pub b1: f64,
    pub b2: f64,
    pub a1: f64,
    pub a2: f64,
}

impl BiquadCoeffs {
    /// Computes Robert Bristow-Johnson (Audio EQ Cookbook) 2nd-order low-pass coefficients.
    pub fn lowpass_rbj(sample_rate: f64, cutoff_hz: f64, q: f64) -> Result<Self, DspError> {
        if !sample_rate.is_finite() || !cutoff_hz.is_finite() || !q.is_finite() {
            return Err(DspError::InvalidConfig(
                "biquad parameters must be finite".into(),
            ));
        }
        if sample_rate <= 0.0 {
            return Err(DspError::InvalidConfig(
                "biquad sample_rate must be > 0".into(),
            ));
        }
        if cutoff_hz <= 0.0 || cutoff_hz >= sample_rate * 0.5 {
            return Err(DspError::InvalidConfig(format!(
                "biquad cutoff_hz ({cutoff_hz}) must be in (0, sample_rate/2)"
            )));
        }
        if q <= 0.0 {
            return Err(DspError::InvalidConfig("biquad Q must be > 0".into()));
        }

        let w0 = 2.0 * PI * cutoff_hz / sample_rate;
        let cos_w0 = w0.cos();
        let alpha = w0.sin() / (2.0 * q);
        let a0 = 1.0 + alpha;
        let b0 = ((1.0 - cos_w0) * 0.5) / a0;
        let b1 = (1.0 - cos_w0) / a0;
        let b2 = b0;
        let a1 = (-2.0 * cos_w0) / a0;
        let a2 = (1.0 - alpha) / a0;

        Ok(Self { b0, b1, b2, a1, a2 })
    }

    /// Evaluates magnitude response at DC (`z = 1`).
    pub fn dc_gain(&self) -> f64 {
        (self.b0 + self.b1 + self.b2) / (1.0 + self.a1 + self.a2)
    }

    /// Evaluates magnitude response at Nyquist (`z = -1`).
    pub fn nyquist_gain(&self) -> f64 {
        (self.b0 - self.b1 + self.b2) / (1.0 - self.a1 + self.a2)
    }
}

/// 2nd-order RBJ low-pass biquad filter using `f64` Transposed Direct Form II state.
#[derive(Debug, Clone)]
pub struct BiquadEffect {
    cutoff_hz: f64,
    q: f64,
    sample_rate: f64,
    coeffs: Option<BiquadCoeffs>,
    states: Vec<[f64; 2]>,
}

impl BiquadEffect {
    pub fn new(cutoff_hz: f64, q: f64) -> Result<Self, DspError> {
        if !cutoff_hz.is_finite() || cutoff_hz <= 0.0 {
            return Err(DspError::InvalidConfig(
                "biquad cutoff_hz must be finite and > 0".into(),
            ));
        }
        if !q.is_finite() || q <= 0.0 {
            return Err(DspError::InvalidConfig(
                "biquad Q must be finite and > 0".into(),
            ));
        }
        Ok(Self {
            cutoff_hz,
            q,
            sample_rate: 0.0,
            coeffs: None,
            states: vec![[0.0; 2]; 2],
        })
    }

    pub fn coeffs(&self) -> Option<BiquadCoeffs> {
        self.coeffs
    }

    pub fn cutoff_hz(&self) -> f64 {
        self.cutoff_hz
    }

    pub fn q(&self) -> f64 {
        self.q
    }
}

impl Processor for BiquadEffect {
    fn prepare(&mut self, sample_rate: u32, _max_frames: usize) -> Result<(), DspError> {
        let sr = sample_rate as f64;
        let coeffs = BiquadCoeffs::lowpass_rbj(sr, self.cutoff_hz, self.q)?;
        self.sample_rate = sr;
        self.coeffs = Some(coeffs);
        self.states.fill([0.0, 0.0]);
        Ok(())
    }

    fn process(&mut self, block: &mut Block) -> Result<(), DspError> {
        let c = self.coeffs.ok_or_else(|| {
            DspError::InvalidConfig("BiquadEffect::process called before prepare".into())
        })?;
        if (block.sample_rate() as f64 - self.sample_rate).abs() > f64::EPSILON {
            return Err(DspError::BlockMismatch(format!(
                "BiquadEffect prepared for {} Hz, got {} Hz",
                self.sample_rate,
                block.sample_rate()
            )));
        }
        let channels = block.channels();
        if self.states.len() != channels {
            self.states.resize(channels, [0.0, 0.0]);
        }
        let samples = block.samples_mut();
        run_biquad(c, &mut self.states[..channels], samples);
        Ok(())
    }
}

/// Runs one TDF-II `f64` biquad across interleaved `samples` for `states.len()` channels.
///
/// The stereo x86_64 SSE2 path uses `mulpd`/`addpd`/`subpd`/`cvtpd2ps` (no FMA) so every
/// output bit is identical to the scalar `f64` recurrence.
pub(crate) fn run_biquad(c: BiquadCoeffs, states: &mut [[f64; 2]], samples: &mut [f32]) {
    let channels = states.len();
    if channels == 2 {
        #[cfg(target_arch = "x86_64")]
        {
            run_biquad_stereo_sse2(c, states, samples);
            return;
        }
        #[cfg(not(target_arch = "x86_64"))]
        {
            run_biquad_stereo_scalar(c, states, samples);
            return;
        }
    }
    if channels == 1 {
        let (mut z1, mut z2) = (states[0][0], states[0][1]);
        for s in samples.iter_mut() {
            let x = *s as f64;
            let y = c.b0 * x + z1;
            z1 = c.b1 * x - c.a1 * y + z2;
            z2 = c.b2 * x - c.a2 * y;
            *s = y as f32;
        }
        states[0] = [z1, z2];
        return;
    }
    for frame in samples.chunks_exact_mut(channels) {
        for (x_ref, st) in frame.iter_mut().zip(states.iter_mut()) {
            let x = *x_ref as f64;
            let y = c.b0 * x + st[0];
            st[0] = c.b1 * x - c.a1 * y + st[1];
            st[1] = c.b2 * x - c.a2 * y;
            *x_ref = y as f32;
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[inline]
fn run_biquad_stereo_sse2(c: BiquadCoeffs, states: &mut [[f64; 2]], samples: &mut [f32]) {
    use core::arch::x86_64::{
        __m128i, _mm_add_pd, _mm_castps_si128, _mm_castsi128_ps, _mm_cvtpd_ps, _mm_cvtps_pd,
        _mm_loadl_epi64, _mm_mul_pd, _mm_set_pd, _mm_set1_pd, _mm_storel_epi64, _mm_storeu_pd,
        _mm_sub_pd,
    };
    let (frames, _) = samples.as_chunks_mut::<2>();
    // SAFETY: SSE2 is guaranteed on all x86_64 targets; `frames` yields disjoint `[f32; 2]`
    // elements (8 bytes each) and `states` has length 2.
    unsafe {
        let b0 = _mm_set1_pd(c.b0);
        let b1 = _mm_set1_pd(c.b1);
        let b2 = _mm_set1_pd(c.b2);
        let a1 = _mm_set1_pd(c.a1);
        let a2 = _mm_set1_pd(c.a2);
        let mut z1 = _mm_set_pd(states[1][0], states[0][0]);
        let mut z2 = _mm_set_pd(states[1][1], states[0][1]);
        for frame in frames {
            let ptr = frame.as_mut_ptr().cast::<__m128i>();
            let x = _mm_cvtps_pd(_mm_castsi128_ps(_mm_loadl_epi64(ptr)));
            let y = _mm_add_pd(_mm_mul_pd(b0, x), z1);
            z1 = _mm_add_pd(_mm_sub_pd(_mm_mul_pd(b1, x), _mm_mul_pd(a1, y)), z2);
            z2 = _mm_sub_pd(_mm_mul_pd(b2, x), _mm_mul_pd(a2, y));
            _mm_storel_epi64(ptr, _mm_castps_si128(_mm_cvtpd_ps(y)));
        }
        let mut out_z1 = [0.0_f64; 2];
        let mut out_z2 = [0.0_f64; 2];
        _mm_storeu_pd(out_z1.as_mut_ptr(), z1);
        _mm_storeu_pd(out_z2.as_mut_ptr(), z2);
        states[0] = [out_z1[0], out_z2[0]];
        states[1] = [out_z1[1], out_z2[1]];
    }
}

/// Runs 4 stereo TDF-II `f64` biquad sections fused in one pass, preserving exact `f32`
/// rounding between bands so the output is bit-identical to running four serial `FilterEffect`s.
#[cfg(target_arch = "x86_64")]
#[inline]
pub(crate) fn run_biquad_stereo_4bands_sse2(
    cs: [BiquadCoeffs; 4],
    states: [&mut [[f64; 2]]; 4],
    samples: &mut [f32],
) {
    use core::arch::x86_64::{
        __m128i, _mm_add_pd, _mm_castps_si128, _mm_castsi128_ps, _mm_cvtpd_ps, _mm_cvtps_pd,
        _mm_loadl_epi64, _mm_mul_pd, _mm_set_pd, _mm_set1_pd, _mm_storel_epi64, _mm_storeu_pd,
        _mm_sub_pd,
    };
    let (frames, _) = samples.as_chunks_mut::<2>();
    // SAFETY: SSE2 is guaranteed on all x86_64 targets; `frames` yields disjoint `[f32; 2]`
    // elements (8 bytes each) and each `states[k]` has length 2.
    unsafe {
        let b0_0 = _mm_set1_pd(cs[0].b0);
        let b1_0 = _mm_set1_pd(cs[0].b1);
        let b2_0 = _mm_set1_pd(cs[0].b2);
        let a1_0 = _mm_set1_pd(cs[0].a1);
        let a2_0 = _mm_set1_pd(cs[0].a2);
        let mut z1_0 = _mm_set_pd(states[0][1][0], states[0][0][0]);
        let mut z2_0 = _mm_set_pd(states[0][1][1], states[0][0][1]);

        let b0_1 = _mm_set1_pd(cs[1].b0);
        let b1_1 = _mm_set1_pd(cs[1].b1);
        let b2_1 = _mm_set1_pd(cs[1].b2);
        let a1_1 = _mm_set1_pd(cs[1].a1);
        let a2_1 = _mm_set1_pd(cs[1].a2);
        let mut z1_1 = _mm_set_pd(states[1][1][0], states[1][0][0]);
        let mut z2_1 = _mm_set_pd(states[1][1][1], states[1][0][1]);

        let b0_2 = _mm_set1_pd(cs[2].b0);
        let b1_2 = _mm_set1_pd(cs[2].b1);
        let b2_2 = _mm_set1_pd(cs[2].b2);
        let a1_2 = _mm_set1_pd(cs[2].a1);
        let a2_2 = _mm_set1_pd(cs[2].a2);
        let mut z1_2 = _mm_set_pd(states[2][1][0], states[2][0][0]);
        let mut z2_2 = _mm_set_pd(states[2][1][1], states[2][0][1]);

        let b0_3 = _mm_set1_pd(cs[3].b0);
        let b1_3 = _mm_set1_pd(cs[3].b1);
        let b2_3 = _mm_set1_pd(cs[3].b2);
        let a1_3 = _mm_set1_pd(cs[3].a1);
        let a2_3 = _mm_set1_pd(cs[3].a2);
        let mut z1_3 = _mm_set_pd(states[3][1][0], states[3][0][0]);
        let mut z2_3 = _mm_set_pd(states[3][1][1], states[3][0][1]);

        for frame in frames {
            let ptr = frame.as_mut_ptr().cast::<__m128i>();
            let x0 = _mm_cvtps_pd(_mm_castsi128_ps(_mm_loadl_epi64(ptr)));
            let y0 = _mm_add_pd(_mm_mul_pd(b0_0, x0), z1_0);
            z1_0 = _mm_add_pd(_mm_sub_pd(_mm_mul_pd(b1_0, x0), _mm_mul_pd(a1_0, y0)), z2_0);
            z2_0 = _mm_sub_pd(_mm_mul_pd(b2_0, x0), _mm_mul_pd(a2_0, y0));

            let x1 = _mm_cvtps_pd(_mm_cvtpd_ps(y0));
            let y1 = _mm_add_pd(_mm_mul_pd(b0_1, x1), z1_1);
            z1_1 = _mm_add_pd(_mm_sub_pd(_mm_mul_pd(b1_1, x1), _mm_mul_pd(a1_1, y1)), z2_1);
            z2_1 = _mm_sub_pd(_mm_mul_pd(b2_1, x1), _mm_mul_pd(a2_1, y1));

            let x2 = _mm_cvtps_pd(_mm_cvtpd_ps(y1));
            let y2 = _mm_add_pd(_mm_mul_pd(b0_2, x2), z1_2);
            z1_2 = _mm_add_pd(_mm_sub_pd(_mm_mul_pd(b1_2, x2), _mm_mul_pd(a1_2, y2)), z2_2);
            z2_2 = _mm_sub_pd(_mm_mul_pd(b2_2, x2), _mm_mul_pd(a2_2, y2));

            let x3 = _mm_cvtps_pd(_mm_cvtpd_ps(y2));
            let y3 = _mm_add_pd(_mm_mul_pd(b0_3, x3), z1_3);
            z1_3 = _mm_add_pd(_mm_sub_pd(_mm_mul_pd(b1_3, x3), _mm_mul_pd(a1_3, y3)), z2_3);
            z2_3 = _mm_sub_pd(_mm_mul_pd(b2_3, x3), _mm_mul_pd(a2_3, y3));

            _mm_storel_epi64(ptr, _mm_castps_si128(_mm_cvtpd_ps(y3)));
        }

        let z1s = [z1_0, z1_1, z1_2, z1_3];
        let z2s = [z2_0, z2_1, z2_2, z2_3];
        for ((st, z1), z2) in states.into_iter().zip(z1s).zip(z2s) {
            let mut o1 = [0.0_f64; 2];
            let mut o2 = [0.0_f64; 2];
            _mm_storeu_pd(o1.as_mut_ptr(), z1);
            _mm_storeu_pd(o2.as_mut_ptr(), z2);
            st[0] = [o1[0], o2[0]];
            st[1] = [o1[1], o2[1]];
        }
    }
}

#[cfg(any(not(target_arch = "x86_64"), test))]
fn run_biquad_stereo_scalar(c: BiquadCoeffs, states: &mut [[f64; 2]], samples: &mut [f32]) {
    let (mut z1_l, mut z2_l) = (states[0][0], states[0][1]);
    let (mut z1_r, mut z2_r) = (states[1][0], states[1][1]);
    let (frames, _) = samples.as_chunks_mut::<2>();
    for frame in frames {
        let xl = frame[0] as f64;
        let yl = c.b0 * xl + z1_l;
        z1_l = c.b1 * xl - c.a1 * yl + z2_l;
        z2_l = c.b2 * xl - c.a2 * yl;
        frame[0] = yl as f32;

        let xr = frame[1] as f64;
        let yr = c.b0 * xr + z1_r;
        z1_r = c.b1 * xr - c.a1 * yr + z2_r;
        z2_r = c.b2 * xr - c.a2 * yr;
        frame[1] = yr as f32;
    }
    states[0] = [z1_l, z2_l];
    states[1] = [z1_r, z2_r];
}

#[cfg(all(test, target_arch = "x86_64"))]
mod simd_tests {
    use super::*;

    #[test]
    fn biquad_sse2_matches_scalar_bit_exact() {
        let c = BiquadCoeffs::lowpass_rbj(48_000.0, 1_800.0, 0.9).unwrap();
        let input: Vec<f32> = (0..512).map(|i| ((i as f32) * 0.13).sin() * 0.7).collect();
        let mut sse_buf = input.clone();
        let mut scalar_buf = input;
        let mut sse_st = [[0.0; 2]; 2];
        let mut scalar_st = [[0.0; 2]; 2];
        run_biquad_stereo_sse2(c, &mut sse_st, &mut sse_buf);
        run_biquad_stereo_scalar(c, &mut scalar_st, &mut scalar_buf);
        for (a, b) in sse_buf.iter().zip(&scalar_buf) {
            assert_eq!(a.to_bits(), b.to_bits());
        }
        assert_eq!(sse_st[0][0].to_bits(), scalar_st[0][0].to_bits());
        assert_eq!(sse_st[1][1].to_bits(), scalar_st[1][1].to_bits());
    }

    #[test]
    fn biquad_4band_sse2_matches_scalar_bit_exact() {
        let cs = [
            BiquadCoeffs::lowpass_rbj(48_000.0, 400.0, 0.7).unwrap(),
            BiquadCoeffs::lowpass_rbj(48_000.0, 1_200.0, 1.1).unwrap(),
            BiquadCoeffs::lowpass_rbj(48_000.0, 3_600.0, 0.8).unwrap(),
            BiquadCoeffs::lowpass_rbj(48_000.0, 8_000.0, 0.707).unwrap(),
        ];
        let input: Vec<f32> = (0..512).map(|i| ((i as f32) * 0.09).cos() * 0.6).collect();
        let mut sse_buf = input.clone();
        let mut scalar_buf = input;
        let mut sse_st = [[[0.0; 2]; 2]; 4];
        let mut scalar_st = [[[0.0; 2]; 2]; 4];
        let [s0, s1, s2, s3] = &mut sse_st;
        run_biquad_stereo_4bands_sse2(cs, [s0, s1, s2, s3], &mut sse_buf);
        for (c, st) in cs.iter().zip(&mut scalar_st) {
            run_biquad_stereo_scalar(*c, st, &mut scalar_buf);
        }
        for (a, b) in sse_buf.iter().zip(&scalar_buf) {
            assert_eq!(a.to_bits(), b.to_bits());
        }
        for (a, b) in sse_st.iter().zip(&scalar_st) {
            for ch in 0..2 {
                assert_eq!(a[ch][0].to_bits(), b[ch][0].to_bits());
                assert_eq!(a[ch][1].to_bits(), b[ch][1].to_bits());
            }
        }
    }
}
