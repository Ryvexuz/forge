//! Zero-latency non-uniform partitioned FFT convolution reverb with spread tail scheduling and
//! click-free dual-zone crossfading.
//!
//! # Architecture
//! Impulse responses up to `max_ir_frames` (default 4.0 s at 48 kHz = 192,000 frames/channel) are
//! partitioned into four non-overlapping time segments for base block size `B = 256`:
//!
//! 1. **Direct time-domain head (`0..256`):** Computed directly per sample for **0-sample added
//!    latency** at any caller block size.
//! 2. **Stage 1 short tail (`256..2048`):** 7 partitions of `256` samples (`512`-point FFT),
//!    evaluated every 256-frame block.
//! 3. **Stage 2 mid tail (`2048..8192`):** 6 partitions of `1024` samples (`2048`-point FFT),
//!    scheduled across 4 consecutive 256-frame blocks (forward FFT, half MACs, half MACs, IFFT).
//! 4. **Stage 3 long tail (`8192..L`):** `4096`-sample partitions (`8192`-point FFT), spread
//!    evenly across 16 consecutive 256-frame blocks (L FFT on sub-block 0, R FFT on sub-block 1,
//!    ~1/12th of complex MACs on each of sub-blocks 2..=13, L IFFT on sub-block 14, R IFFT on
//!    sub-block 15) so no single 256-frame block spikes.
//!
//! Exploits Hermitian symmetry of real-signal spectra (`0..=N/2` complex bins stored and
//! accumulated) to halve both FDL memory and complex MAC operations.
//!
//! # Real-time guarantee
//! All FFT plans, scratch buffers, frequency-domain delay lines (FDLs), and overlap buffers are
//! pre-allocated upfront. Impulse responses are transformed into [`PreparedIr`] off the audio
//! thread and swapped lock-free; old `Arc<PreparedIr>` handles are retired back to the control
//! thread so the audio callback NEVER allocates or deallocates.

use std::sync::Arc;

use rustfft::num_complex::Complex32;
use rustfft::{Fft, FftPlanner};

use crate::effects::{DEFAULT_SMOOTH_MS, Smoother};
use crate::error::AudioError;

/// Base block size for the partitioned FFT scheduler.
pub const CONVOLVER_BLOCK_FRAMES: usize = 256;
/// Default maximum impulse response length pre-allocated by [`ConvolutionReverbConfig`]
/// (4.0 seconds at 48 kHz).
pub const DEFAULT_MAX_CONVOLVER_FRAMES: usize = 192_000;

const HEAD_LEN: usize = 256;

const S1_PART: usize = 256;
const S1_FFT: usize = S1_PART * 2; // 512
const S1_BINS: usize = S1_FFT / 2 + 1; // 257
const S1_OFFSET: usize = HEAD_LEN; // 256
const S1_MAX_PARTS: usize = 7; // covers [256 .. 2048)

const S2_PART: usize = 1_024;
const S2_BLOCKS: usize = S2_PART / CONVOLVER_BLOCK_FRAMES; // 4
const S2_FFT: usize = S2_PART * 2; // 2048
const S2_BINS: usize = S2_FFT / 2 + 1; // 1025
const S2_OFFSET: usize = S1_OFFSET + S1_MAX_PARTS * S1_PART; // 2048
const S2_MAX_PARTS: usize = 6; // covers [2048 .. 8192)

const S3_PART: usize = 4_096;
const S3_BLOCKS: usize = S3_PART / CONVOLVER_BLOCK_FRAMES; // 16
const S3_FFT: usize = S3_PART * 2; // 8192
const S3_HALF_FFT: usize = S3_FFT / 2; // 4096 (real-to-complex N/2 FFT)
const S3_BINS: usize = S3_FFT / 2 + 1; // 4097
const S3_OFFSET: usize = S2_OFFSET + S2_MAX_PARTS * S2_PART; // 8192
const S3_MAC_SLICES: usize = 10; // sub-blocks 3..=12 (staggered clear of Stage-2 FFT/IFFT)

/// Static configuration for pre-allocating the mixer's dual-zone partitioned convolution reverb.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ConvolutionReverbConfig {
    /// Maximum impulse response length in frames per channel (pre-allocates FDL capacity).
    pub max_ir_frames: usize,
    /// Initial master wet return level (`0.0..=2.0`, default `0.5`).
    pub wet_level: f32,
    /// Default crossfade duration in frames when blending between two reverb zones.
    pub default_blend_frames: u32,
}

impl Default for ConvolutionReverbConfig {
    fn default() -> Self {
        Self {
            max_ir_frames: DEFAULT_MAX_CONVOLVER_FRAMES,
            wet_level: 0.5,
            default_blend_frames: 2_400, // 50 ms at 48 kHz
        }
    }
}

/// Pre-transformed stereo (`L -> L`, `R -> R`) or true-stereo four-path (`LL, LR, RL, RR`)
/// impulse response ready for zero-allocation use on the real-time audio thread.
///
/// Built off-thread via [`PreparedIr::from_mono`], [`PreparedIr::from_stereo`], or
/// [`PreparedIr::from_true_stereo`].
pub struct PreparedIr {
    sample_rate: u32,
    length_frames: usize,
    true_stereo: bool,
    head_l_rev: [f32; HEAD_LEN],
    head_r_rev: [f32; HEAD_LEN],
    head_lr_rev: [f32; HEAD_LEN],
    head_rl_rev: [f32; HEAD_LEN],
    s1_parts: usize,
    s1_l: Box<[Complex32]>,  // s1_parts * S1_BINS (L -> L)
    s1_r: Box<[Complex32]>,  // s1_parts * S1_BINS (R -> R)
    s1_lr: Box<[Complex32]>, // s1_parts * S1_BINS (L -> R, non-empty iff true_stereo)
    s1_rl: Box<[Complex32]>, // s1_parts * S1_BINS (R -> L, non-empty iff true_stereo)
    s2_parts: usize,
    s2_l: Box<[Complex32]>, // s2_parts * S2_BINS
    s2_r: Box<[Complex32]>,
    s2_lr: Box<[Complex32]>,
    s2_rl: Box<[Complex32]>,
    s3_parts: usize,
    s3_l: Box<[Complex32]>, // s3_parts * S3_BINS
    s3_r: Box<[Complex32]>,
    s3_lr: Box<[Complex32]>,
    s3_rl: Box<[Complex32]>,
}

impl PreparedIr {
    /// Prepares a mono impulse response duplicated cleanly to both stereo channels.
    pub fn from_mono(ir: &[f32], sample_rate: u32) -> Result<Arc<Self>, AudioError> {
        Self::from_stereo(ir, ir, sample_rate)
    }

    /// Prepares a stereo impulse response (`left` and `right` of equal non-zero length) off the
    /// audio thread, pre-normalizing all partition spectra by `1 / N` so the real-time callback
    /// skips post-IFFT scaling.
    pub fn from_stereo(
        left: &[f32],
        right: &[f32],
        sample_rate: u32,
    ) -> Result<Arc<Self>, AudioError> {
        Self::build_internal(left, right, None, sample_rate)
    }

    /// Prepares a four-path true-stereo impulse response (`ll`: L→L, `lr`: L→R, `rl`: R→L,
    /// `rr`: R→R) off the audio thread.
    ///
    /// Output channels are computed as `out_L = in_L * ll + in_R * rl` and
    /// `out_R = in_L * lr + in_R * rr`.
    pub fn from_true_stereo(
        ll: &[f32],
        lr: &[f32],
        rl: &[f32],
        rr: &[f32],
        sample_rate: u32,
    ) -> Result<Arc<Self>, AudioError> {
        if lr.len() != ll.len() || rl.len() != ll.len() {
            return Err(AudioError::InvalidConfig(
                "true-stereo IR paths (ll, lr, rl, rr) must all have equal length".into(),
            ));
        }
        Self::build_internal(ll, rr, Some((lr, rl)), sample_rate)
    }

    fn build_internal(
        left: &[f32],
        right: &[f32],
        cross: Option<(&[f32], &[f32])>,
        sample_rate: u32,
    ) -> Result<Arc<Self>, AudioError> {
        if left.is_empty() || left.len() != right.len() {
            return Err(AudioError::InvalidConfig(
                "convolution IR channels must be non-empty and equal length".into(),
            ));
        }
        if sample_rate < 8_000 {
            return Err(AudioError::InvalidConfig(
                "convolution IR sample rate must be >= 8000 Hz".into(),
            ));
        }
        if left.iter().any(|s| !s.is_finite()) || right.iter().any(|s| !s.is_finite()) {
            return Err(AudioError::InvalidConfig(
                "convolution IR contains non-finite samples".into(),
            ));
        }
        if let Some((lr, rl)) = cross
            && (lr.iter().any(|s| !s.is_finite()) || rl.iter().any(|s| !s.is_finite()))
        {
            return Err(AudioError::InvalidConfig(
                "true-stereo IR cross paths contain non-finite samples".into(),
            ));
        }

        let len = left.len();
        let mut head_l_rev = [0.0_f32; HEAD_LEN];
        let mut head_r_rev = [0.0_f32; HEAD_LEN];
        let mut head_lr_rev = [0.0_f32; HEAD_LEN];
        let mut head_rl_rev = [0.0_f32; HEAD_LEN];
        let head_n = len.min(HEAD_LEN);
        for k in 0..head_n {
            let rev = HEAD_LEN - 1 - k;
            head_l_rev[rev] = left[k];
            head_r_rev[rev] = right[k];
        }
        if let Some((lr, rl)) = cross {
            for k in 0..head_n {
                let rev = HEAD_LEN - 1 - k;
                head_lr_rev[rev] = lr[k];
                head_rl_rev[rev] = rl[k];
            }
        }

        let mut planner = FftPlanner::<f32>::new();
        let (s1_parts, s1_l, s1_r) = build_stage_spectra(
            &mut planner,
            left,
            right,
            S1_OFFSET,
            S1_PART,
            S1_FFT,
            S1_BINS,
            Some(S1_MAX_PARTS),
        );
        let (s2_parts, s2_l, s2_r) = build_stage_spectra(
            &mut planner,
            left,
            right,
            S2_OFFSET,
            S2_PART,
            S2_FFT,
            S2_BINS,
            Some(S2_MAX_PARTS),
        );
        let (s3_parts, s3_l, s3_r) = build_stage_spectra(
            &mut planner,
            left,
            right,
            S3_OFFSET,
            S3_PART,
            S3_FFT,
            S3_BINS,
            None,
        );

        let (s1_lr, s1_rl, s2_lr, s2_rl, s3_lr, s3_rl) = if let Some((lr, rl)) = cross {
            let (_, a1, b1) = build_stage_spectra(
                &mut planner,
                lr,
                rl,
                S1_OFFSET,
                S1_PART,
                S1_FFT,
                S1_BINS,
                Some(S1_MAX_PARTS),
            );
            let (_, a2, b2) = build_stage_spectra(
                &mut planner,
                lr,
                rl,
                S2_OFFSET,
                S2_PART,
                S2_FFT,
                S2_BINS,
                Some(S2_MAX_PARTS),
            );
            let (_, a3, b3) = build_stage_spectra(
                &mut planner,
                lr,
                rl,
                S3_OFFSET,
                S3_PART,
                S3_FFT,
                S3_BINS,
                None,
            );
            (a1, b1, a2, b2, a3, b3)
        } else {
            (
                Vec::new().into_boxed_slice(),
                Vec::new().into_boxed_slice(),
                Vec::new().into_boxed_slice(),
                Vec::new().into_boxed_slice(),
                Vec::new().into_boxed_slice(),
                Vec::new().into_boxed_slice(),
            )
        };

        Ok(Arc::new(Self {
            sample_rate,
            length_frames: len,
            true_stereo: cross.is_some(),
            head_l_rev,
            head_r_rev,
            head_lr_rev,
            head_rl_rev,
            s1_parts,
            s1_l,
            s1_r,
            s1_lr,
            s1_rl,
            s2_parts,
            s2_l,
            s2_r,
            s2_lr,
            s2_rl,
            s3_parts,
            s3_l,
            s3_r,
            s3_lr,
            s3_rl,
        }))
    }

    #[must_use]
    pub const fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    #[must_use]
    pub const fn length_frames(&self) -> usize {
        self.length_frames
    }

    /// Returns `true` when this impulse response uses all four stereo paths (`LL, LR, RL, RR`).
    #[must_use]
    pub const fn is_true_stereo(&self) -> bool {
        self.true_stereo
    }
}

#[allow(clippy::too_many_arguments)]
fn build_stage_spectra(
    planner: &mut FftPlanner<f32>,
    left: &[f32],
    right: &[f32],
    offset: usize,
    part_len: usize,
    fft_len: usize,
    bins: usize,
    max_parts: Option<usize>,
) -> (usize, Box<[Complex32]>, Box<[Complex32]>) {
    if left.len() <= offset {
        return (0, Box::new([]), Box::new([]));
    }
    let rem = left.len() - offset;
    let raw_parts = rem.div_ceil(part_len);
    let parts = match max_parts {
        Some(cap) => raw_parts.min(cap),
        None => raw_parts,
    };
    let fft = planner.plan_fft_forward(fft_len);
    let mut scratch = vec![Complex32::new(0.0, 0.0); fft.get_inplace_scratch_len()];
    let mut buf = vec![Complex32::new(0.0, 0.0); fft_len];
    let inv_n = 1.0_f32 / (fft_len as f32);

    let mut out_l = vec![Complex32::new(0.0, 0.0); parts * bins];
    let mut out_r = vec![Complex32::new(0.0, 0.0); parts * bins];

    for p in 0..parts {
        let start = offset + p * part_len;
        let end = (start + part_len).min(left.len());
        let copy_n = end.saturating_sub(start);

        buf.fill(Complex32::new(0.0, 0.0));
        for i in 0..copy_n {
            buf[i].re = left[start + i];
        }
        fft.process_with_scratch(&mut buf, &mut scratch);
        let dst_l = &mut out_l[p * bins..(p + 1) * bins];
        for k in 0..bins {
            dst_l[k] = buf[k] * inv_n;
        }

        buf.fill(Complex32::new(0.0, 0.0));
        for i in 0..copy_n {
            buf[i].re = right[start + i];
        }
        fft.process_with_scratch(&mut buf, &mut scratch);
        let dst_r = &mut out_r[p * bins..(p + 1) * bins];
        for k in 0..bins {
            dst_r[k] = buf[k] * inv_n;
        }
    }

    (parts, out_l.into_boxed_slice(), out_r.into_boxed_slice())
}

/// Shared immutable FFT plans allocated once and reused across dual convolver slots.
struct FftPlans {
    s1_fwd: Arc<dyn Fft<f32>>,
    s1_inv: Arc<dyn Fft<f32>>,
    s2_fwd: Arc<dyn Fft<f32>>,
    s2_inv: Arc<dyn Fft<f32>>,
    /// Half-size (`4096`-point) complex FFT/IFFT used for real-to-complex Stage-3 transforms.
    s3_fwd_half: Arc<dyn Fft<f32>>,
    s3_inv_half: Arc<dyn Fft<f32>>,
    /// Precomputed `W_8192^k = exp(-i * 2*pi*k / 8192)` for `k in 0..2048`.
    s3_twiddles: Box<[Complex32]>,
    scratch_len: usize,
}

impl FftPlans {
    fn new() -> Self {
        let mut planner = FftPlanner::<f32>::new();
        let s1_fwd = planner.plan_fft_forward(S1_FFT);
        let s1_inv = planner.plan_fft_inverse(S1_FFT);
        let s2_fwd = planner.plan_fft_forward(S2_FFT);
        let s2_inv = planner.plan_fft_inverse(S2_FFT);
        let s3_fwd_half = planner.plan_fft_forward(S3_HALF_FFT);
        let s3_inv_half = planner.plan_fft_inverse(S3_HALF_FFT);
        let scratch_len = s1_fwd
            .get_inplace_scratch_len()
            .max(s1_inv.get_inplace_scratch_len())
            .max(s2_fwd.get_inplace_scratch_len())
            .max(s2_inv.get_inplace_scratch_len())
            .max(s3_fwd_half.get_inplace_scratch_len())
            .max(s3_inv_half.get_inplace_scratch_len());
        let mut s3_twiddles = Vec::with_capacity(S3_HALF_FFT / 2);
        let step = -std::f64::consts::TAU / (S3_FFT as f64);
        for k in 0..(S3_HALF_FFT / 2) {
            let ang = step * (k as f64);
            let (s, c) = ang.sin_cos();
            s3_twiddles.push(Complex32::new(c as f32, s as f32));
        }
        Self {
            s1_fwd,
            s1_inv,
            s2_fwd,
            s2_inv,
            s3_fwd_half,
            s3_inv_half,
            s3_twiddles: s3_twiddles.into_boxed_slice(),
            scratch_len,
        }
    }
}

/// Zero-latency, zero-allocation stereo partitioned FFT convolver with spread tail scheduling.
pub struct PartitionedConvolver {
    plans: Arc<FftPlans>,
    use_avx2: bool,
    max_s3_parts: usize,
    ir: Option<Arc<PreparedIr>>,

    // Direct time-domain head (`0..256`) chronological history (`[x[-255], ..., x[-1]]`, 0-sample latency!).
    head_prev_l: Box<[f32]>,
    head_prev_r: Box<[f32]>,

    // Sample position inside the current 256-frame base block (`0..256`) and block counter.
    in_fill: usize,
    block_index: u64,

    // Stage 1 (`P1 = 256`, `N1 = 512`, `7` partitions).
    s1_in_l: Box<[f32]>,
    s1_in_r: Box<[f32]>,
    s1_fdl_l: Box<[Complex32]>, // S1_MAX_PARTS * S1_BINS
    s1_fdl_r: Box<[Complex32]>,
    s1_fdl_head: usize,
    s1_ready_l: Box<[f32]>,
    s1_ready_r: Box<[f32]>,
    s1_overlap_l: Box<[f32]>,
    s1_overlap_r: Box<[f32]>,

    // Stage 2 (`P2 = 1024`, `N2 = 2048`, `6` partitions, spread over 4 blocks).
    s2_accum_l: Box<[f32]>,
    s2_accum_r: Box<[f32]>,
    s2_work_l: Box<[f32]>,
    s2_work_r: Box<[f32]>,
    s2_fdl_l: Box<[Complex32]>, // S2_MAX_PARTS * S2_BINS
    s2_fdl_r: Box<[Complex32]>,
    s2_fdl_head: usize,
    s2_acc_spec_l: Box<[Complex32]>,
    s2_acc_spec_r: Box<[Complex32]>,
    s2_ready_l: Box<[f32]>,
    s2_ready_r: Box<[f32]>,
    s2_next_l: Box<[f32]>,
    s2_next_r: Box<[f32]>,
    s2_overlap_l: Box<[f32]>,
    s2_overlap_r: Box<[f32]>,
    s2_has_work: bool,

    // Stage 3 (`P3 = 4096`, `N3 = 8192`, `max_s3_parts` partitions, spread over 16 blocks).
    s3_accum_l: Box<[f32]>,
    s3_accum_r: Box<[f32]>,
    s3_work_l: Box<[f32]>,
    s3_work_r: Box<[f32]>,
    s3_fdl_l: Box<[Complex32]>, // max_s3_parts * S3_BINS
    s3_fdl_r: Box<[Complex32]>,
    s3_fdl_head: usize,
    s3_acc_spec_l: Box<[Complex32]>,
    s3_acc_spec_r: Box<[Complex32]>,
    s3_ready_l: Box<[f32]>,
    s3_ready_r: Box<[f32]>,
    s3_next_l: Box<[f32]>,
    s3_next_r: Box<[f32]>,
    s3_overlap_l: Box<[f32]>,
    s3_overlap_r: Box<[f32]>,
    s3_has_work: bool,

    // Pre-allocated FFT working buffers (sized for the largest FFT = 8192).
    fft_buf: Box<[Complex32]>,
    fft_scratch: Box<[Complex32]>,
}

impl PartitionedConvolver {
    /// Pre-allocates all state for stereo impulse responses up to `max_ir_frames` samples/channel.
    #[must_use]
    pub fn new(max_ir_frames: usize) -> Self {
        Self::with_plans(Arc::new(FftPlans::new()), max_ir_frames)
    }

    fn with_plans(plans: Arc<FftPlans>, max_ir_frames: usize) -> Self {
        let clamped_frames = max_ir_frames.max(S3_OFFSET + S3_PART);
        let max_s3_parts = clamped_frames
            .saturating_sub(S3_OFFSET)
            .div_ceil(S3_PART)
            .max(1);
        let scratch_len = plans.scratch_len;
        let use_avx2 = detect_avx2_fma();

        Self {
            plans,
            use_avx2,
            max_s3_parts,
            ir: None,
            head_prev_l: vec![0.0; HEAD_LEN - 1].into_boxed_slice(),
            head_prev_r: vec![0.0; HEAD_LEN - 1].into_boxed_slice(),
            in_fill: 0,
            block_index: 0,
            s1_in_l: vec![0.0; S1_PART].into_boxed_slice(),
            s1_in_r: vec![0.0; S1_PART].into_boxed_slice(),
            s1_fdl_l: vec![Complex32::new(0.0, 0.0); S1_MAX_PARTS * S1_BINS].into_boxed_slice(),
            s1_fdl_r: vec![Complex32::new(0.0, 0.0); S1_MAX_PARTS * S1_BINS].into_boxed_slice(),
            s1_fdl_head: 0,
            s1_ready_l: vec![0.0; S1_PART].into_boxed_slice(),
            s1_ready_r: vec![0.0; S1_PART].into_boxed_slice(),
            s1_overlap_l: vec![0.0; S1_PART].into_boxed_slice(),
            s1_overlap_r: vec![0.0; S1_PART].into_boxed_slice(),
            s2_accum_l: vec![0.0; S2_PART].into_boxed_slice(),
            s2_accum_r: vec![0.0; S2_PART].into_boxed_slice(),
            s2_work_l: vec![0.0; S2_PART].into_boxed_slice(),
            s2_work_r: vec![0.0; S2_PART].into_boxed_slice(),
            s2_fdl_l: vec![Complex32::new(0.0, 0.0); S2_MAX_PARTS * S2_BINS].into_boxed_slice(),
            s2_fdl_r: vec![Complex32::new(0.0, 0.0); S2_MAX_PARTS * S2_BINS].into_boxed_slice(),
            s2_fdl_head: 0,
            s2_acc_spec_l: vec![Complex32::new(0.0, 0.0); S2_BINS].into_boxed_slice(),
            s2_acc_spec_r: vec![Complex32::new(0.0, 0.0); S2_BINS].into_boxed_slice(),
            s2_ready_l: vec![0.0; S2_PART].into_boxed_slice(),
            s2_ready_r: vec![0.0; S2_PART].into_boxed_slice(),
            s2_next_l: vec![0.0; S2_PART].into_boxed_slice(),
            s2_next_r: vec![0.0; S2_PART].into_boxed_slice(),
            s2_overlap_l: vec![0.0; S2_PART].into_boxed_slice(),
            s2_overlap_r: vec![0.0; S2_PART].into_boxed_slice(),
            s2_has_work: false,
            s3_accum_l: vec![0.0; S3_PART].into_boxed_slice(),
            s3_accum_r: vec![0.0; S3_PART].into_boxed_slice(),
            s3_work_l: vec![0.0; S3_PART].into_boxed_slice(),
            s3_work_r: vec![0.0; S3_PART].into_boxed_slice(),
            s3_fdl_l: vec![Complex32::new(0.0, 0.0); max_s3_parts * S3_BINS].into_boxed_slice(),
            s3_fdl_r: vec![Complex32::new(0.0, 0.0); max_s3_parts * S3_BINS].into_boxed_slice(),
            s3_fdl_head: 0,
            s3_acc_spec_l: vec![Complex32::new(0.0, 0.0); S3_BINS].into_boxed_slice(),
            s3_acc_spec_r: vec![Complex32::new(0.0, 0.0); S3_BINS].into_boxed_slice(),
            s3_ready_l: vec![0.0; S3_PART].into_boxed_slice(),
            s3_ready_r: vec![0.0; S3_PART].into_boxed_slice(),
            s3_next_l: vec![0.0; S3_PART].into_boxed_slice(),
            s3_next_r: vec![0.0; S3_PART].into_boxed_slice(),
            s3_overlap_l: vec![0.0; S3_PART].into_boxed_slice(),
            s3_overlap_r: vec![0.0; S3_PART].into_boxed_slice(),
            s3_has_work: false,
            fft_buf: vec![Complex32::new(0.0, 0.0); S3_HALF_FFT].into_boxed_slice(),
            fft_scratch: vec![Complex32::new(0.0, 0.0); scratch_len].into_boxed_slice(),
        }
    }

    #[must_use]
    pub const fn has_ir(&self) -> bool {
        self.ir.is_some()
    }

    /// Replaces the active impulse response, clearing delay lines and returning any previous
    /// `Arc<PreparedIr>` so the caller can retire it off the real-time thread without dropping.
    pub fn set_ir(&mut self, ir: Option<Arc<PreparedIr>>) -> Option<Arc<PreparedIr>> {
        self.reset_state();
        std::mem::replace(&mut self.ir, ir)
    }

    /// Clears all delay lines and overlap buffers without heap allocation.
    pub fn reset_state(&mut self) {
        self.head_prev_l.fill(0.0);
        self.head_prev_r.fill(0.0);
        self.in_fill = 0;
        self.block_index = 0;

        self.s1_in_l.fill(0.0);
        self.s1_in_r.fill(0.0);
        self.s1_fdl_l.fill(Complex32::new(0.0, 0.0));
        self.s1_fdl_r.fill(Complex32::new(0.0, 0.0));
        self.s1_fdl_head = 0;
        self.s1_ready_l.fill(0.0);
        self.s1_ready_r.fill(0.0);
        self.s1_overlap_l.fill(0.0);
        self.s1_overlap_r.fill(0.0);

        self.s2_accum_l.fill(0.0);
        self.s2_accum_r.fill(0.0);
        self.s2_work_l.fill(0.0);
        self.s2_work_r.fill(0.0);
        self.s2_fdl_l.fill(Complex32::new(0.0, 0.0));
        self.s2_fdl_r.fill(Complex32::new(0.0, 0.0));
        self.s2_fdl_head = 0;
        self.s2_acc_spec_l.fill(Complex32::new(0.0, 0.0));
        self.s2_acc_spec_r.fill(Complex32::new(0.0, 0.0));
        self.s2_ready_l.fill(0.0);
        self.s2_ready_r.fill(0.0);
        self.s2_next_l.fill(0.0);
        self.s2_next_r.fill(0.0);
        self.s2_overlap_l.fill(0.0);
        self.s2_overlap_r.fill(0.0);
        self.s2_has_work = false;

        self.s3_accum_l.fill(0.0);
        self.s3_accum_r.fill(0.0);
        self.s3_work_l.fill(0.0);
        self.s3_work_r.fill(0.0);
        self.s3_fdl_l.fill(Complex32::new(0.0, 0.0));
        self.s3_fdl_r.fill(Complex32::new(0.0, 0.0));
        self.s3_fdl_head = 0;
        self.s3_acc_spec_l.fill(Complex32::new(0.0, 0.0));
        self.s3_acc_spec_r.fill(Complex32::new(0.0, 0.0));
        self.s3_ready_l.fill(0.0);
        self.s3_ready_r.fill(0.0);
        self.s3_next_l.fill(0.0);
        self.s3_next_r.fill(0.0);
        self.s3_overlap_l.fill(0.0);
        self.s3_overlap_r.fill(0.0);
        self.s3_has_work = false;
    }

    /// Convolves interleaved stereo input `input` (`frames * 2`) into interleaved stereo `output`
    /// (`frames * 2`) with **0-sample latency** and **zero heap allocations**.
    pub fn process_stereo(&mut self, input: &[f32], output: &mut [f32], frames: usize) {
        if self.ir.is_none() || frames == 0 {
            output[..frames * 2].fill(0.0);
            return;
        }

        let mut done = 0usize;
        while done < frames {
            let sub2_base = ((self.block_index as usize) % S2_BLOCKS) * CONVOLVER_BLOCK_FRAMES;
            let sub3_base = ((self.block_index as usize) % S3_BLOCKS) * CONVOLVER_BLOCK_FRAMES;
            let chunk = (frames - done).min(CONVOLVER_BLOCK_FRAMES - self.in_fill);

            // Direct time-domain head (`0..256`) + already-ready tail outputs -> 0-sample latency!
            {
                let ir = self.ir.as_ref().unwrap();
                let pos1_start = self.in_fill;
                let pos2_start = sub2_base + pos1_start;
                let pos3_start = sub3_base + pos1_start;

                let mut work_l = [0.0_f32; (HEAD_LEN - 1) + CONVOLVER_BLOCK_FRAMES];
                let mut work_r = [0.0_f32; (HEAD_LEN - 1) + CONVOLVER_BLOCK_FRAMES];
                work_l[..HEAD_LEN - 1].copy_from_slice(&self.head_prev_l);
                work_r[..HEAD_LEN - 1].copy_from_slice(&self.head_prev_r);

                let in_l_slice = &mut work_l[HEAD_LEN - 1..HEAD_LEN - 1 + chunk];
                let in_r_slice = &mut work_r[HEAD_LEN - 1..HEAD_LEN - 1 + chunk];
                let in_pairs = &input[done * 2..(done + chunk) * 2];
                for i in 0..chunk {
                    in_l_slice[i] = in_pairs[i * 2];
                    in_r_slice[i] = in_pairs[i * 2 + 1];
                }

                self.s1_in_l[pos1_start..pos1_start + chunk].copy_from_slice(in_l_slice);
                self.s1_in_r[pos1_start..pos1_start + chunk].copy_from_slice(in_r_slice);
                self.s2_accum_l[pos2_start..pos2_start + chunk].copy_from_slice(in_l_slice);
                self.s2_accum_r[pos2_start..pos2_start + chunk].copy_from_slice(in_r_slice);
                self.s3_accum_l[pos3_start..pos3_start + chunk].copy_from_slice(in_l_slice);
                self.s3_accum_r[pos3_start..pos3_start + chunk].copy_from_slice(in_r_slice);

                self.head_prev_l
                    .copy_from_slice(&work_l[chunk..chunk + HEAD_LEN - 1]);
                self.head_prev_r
                    .copy_from_slice(&work_r[chunk..chunk + HEAD_LEN - 1]);

                let mut head_out_l = [0.0_f32; CONVOLVER_BLOCK_FRAMES];
                let mut head_out_r = [0.0_f32; CONVOLVER_BLOCK_FRAMES];
                let wl = &work_l[..chunk + HEAD_LEN - 1];
                let wr = &work_r[..chunk + HEAD_LEN - 1];
                if ir.true_stereo {
                    convolve256_dual_block(
                        wl,
                        &ir.head_l_rev,
                        &ir.head_lr_rev,
                        &mut head_out_l[..chunk],
                        &mut head_out_r[..chunk],
                        self.use_avx2,
                    );
                    convolve256_dual_add_block(
                        wr,
                        &ir.head_rl_rev,
                        &ir.head_r_rev,
                        &mut head_out_l[..chunk],
                        &mut head_out_r[..chunk],
                        self.use_avx2,
                    );
                } else {
                    convolve256_block(wl, &ir.head_l_rev, &mut head_out_l[..chunk], self.use_avx2);
                    convolve256_block(wr, &ir.head_r_rev, &mut head_out_r[..chunk], self.use_avx2);
                }

                let s1_l = &self.s1_ready_l[pos1_start..pos1_start + chunk];
                let s1_r = &self.s1_ready_r[pos1_start..pos1_start + chunk];
                let s2_l = &self.s2_ready_l[pos2_start..pos2_start + chunk];
                let s2_r = &self.s2_ready_r[pos2_start..pos2_start + chunk];
                let s3_l = &self.s3_ready_l[pos3_start..pos3_start + chunk];
                let s3_r = &self.s3_ready_r[pos3_start..pos3_start + chunk];
                let out_pairs = &mut output[done * 2..(done + chunk) * 2];
                for i in 0..chunk {
                    out_pairs[i * 2] = head_out_l[i] + s1_l[i] + s2_l[i] + s3_l[i];
                    out_pairs[i * 2 + 1] = head_out_r[i] + s1_r[i] + s2_r[i] + s3_r[i];
                }
            }

            self.in_fill += chunk;
            done += chunk;

            if self.in_fill == CONVOLVER_BLOCK_FRAMES {
                self.step_256_block();
                self.in_fill = 0;
                self.block_index = self.block_index.wrapping_add(1);
            }
        }
    }

    /// Runs one 256-frame step of the spread non-uniform FFT tail scheduler.
    fn step_256_block(&mut self) {
        let Some(ir_arc) = self.ir.as_ref() else {
            return;
        };
        let s1_parts = ir_arc.s1_parts.min(S1_MAX_PARTS);
        let s2_parts = ir_arc.s2_parts.min(S2_MAX_PARTS);
        let s3_parts = ir_arc.s3_parts.min(self.max_s3_parts);

        // --- Stage 1 (P1 = 256, N1 = 512, every 256-frame block) ---
        if s1_parts > 0 {
            self.step_stage1(s1_parts);
        }

        // --- Stage 2 (P2 = 1024, N2 = 2048, spread evenly across 4 blocks) ---
        let sub2 = (self.block_index as usize) % S2_BLOCKS;
        if s2_parts > 0 {
            if self.s2_has_work {
                self.step_stage2_slice(sub2, s2_parts);
            }
            if sub2 == S2_BLOCKS - 1 {
                self.s2_work_l.copy_from_slice(&self.s2_accum_l);
                self.s2_work_r.copy_from_slice(&self.s2_accum_r);
                self.s2_has_work = true;
            }
        }

        // --- Stage 3 (P3 = 4096, N3 = 8192, spread evenly across 16 blocks) ---
        let sub3 = (self.block_index as usize) % S3_BLOCKS;
        if s3_parts > 0 {
            if self.s3_has_work {
                self.step_stage3_slice(sub3, s3_parts);
            }
            if sub3 == S3_BLOCKS - 1 {
                self.s3_work_l.copy_from_slice(&self.s3_accum_l);
                self.s3_work_r.copy_from_slice(&self.s3_accum_r);
                self.s3_has_work = true;
            }
        }
    }

    fn step_stage1(&mut self, parts: usize) {
        let ir = self.ir.as_ref().unwrap();
        let head = self.s1_fdl_head;

        // Packed single 512-pt forward FFT for both L and R into `s1_fdl_{l,r}[head]`.
        fft_dual_real_into_half_spectra(
            &self.plans.s1_fwd,
            &self.s1_in_l,
            &self.s1_in_r,
            S1_FFT,
            &mut self.fft_buf[..S1_FFT],
            &mut self.fft_scratch,
            &mut self.s1_fdl_l[head * S1_BINS..(head + 1) * S1_BINS],
            &mut self.s1_fdl_r[head * S1_BINS..(head + 1) * S1_BINS],
        );

        let use_avx2 = self.use_avx2;
        let true_stereo = ir.true_stereo;
        let mut acc_l = [Complex32::new(0.0, 0.0); S1_BINS];
        let mut acc_r = [Complex32::new(0.0, 0.0); S1_BINS];
        cmac_partitions(
            &mut acc_l,
            &self.s1_fdl_l,
            &ir.s1_l,
            head,
            S1_MAX_PARTS,
            0,
            parts,
            S1_BINS,
            use_avx2,
        );
        cmac_partitions(
            &mut acc_r,
            &self.s1_fdl_r,
            &ir.s1_r,
            head,
            S1_MAX_PARTS,
            0,
            parts,
            S1_BINS,
            use_avx2,
        );
        if true_stereo {
            cmac_partitions(
                &mut acc_l,
                &self.s1_fdl_r,
                &ir.s1_rl,
                head,
                S1_MAX_PARTS,
                0,
                parts,
                S1_BINS,
                use_avx2,
            );
            cmac_partitions(
                &mut acc_r,
                &self.s1_fdl_l,
                &ir.s1_lr,
                head,
                S1_MAX_PARTS,
                0,
                parts,
                S1_BINS,
                use_avx2,
            );
        }

        // Packed single 512-pt inverse FFT + overlap-add for both L and R.
        ifft_dual_half_spectra_overlap_add(
            &self.plans.s1_inv,
            &acc_l,
            &acc_r,
            S1_FFT,
            &mut self.fft_buf[..S1_FFT],
            &mut self.fft_scratch,
            &mut self.s1_ready_l,
            &mut self.s1_overlap_l,
            &mut self.s1_ready_r,
            &mut self.s1_overlap_r,
        );

        self.s1_fdl_head = (head + 1) % S1_MAX_PARTS;
    }

    fn step_stage2_slice(&mut self, sub2: usize, parts: usize) {
        let ir = self.ir.as_ref().unwrap();
        match sub2 {
            0 => {
                // Advance FDL head and compute single packed 2048-pt forward FFT for L & R.
                self.s2_fdl_head = (self.s2_fdl_head + 1) % S2_MAX_PARTS;
                let head = self.s2_fdl_head;
                fft_dual_real_into_half_spectra(
                    &self.plans.s2_fwd,
                    &self.s2_work_l,
                    &self.s2_work_r,
                    S2_FFT,
                    &mut self.fft_buf[..S2_FFT],
                    &mut self.fft_scratch,
                    &mut self.s2_fdl_l[head * S2_BINS..(head + 1) * S2_BINS],
                    &mut self.s2_fdl_r[head * S2_BINS..(head + 1) * S2_BINS],
                );
                self.s2_acc_spec_l.fill(Complex32::new(0.0, 0.0));
                self.s2_acc_spec_r.fill(Complex32::new(0.0, 0.0));
            }
            1 | 2 => {
                let use_avx2 = self.use_avx2;
                let true_stereo = ir.true_stereo;
                let head = self.s2_fdl_head;
                let half = parts.div_ceil(2);
                let (p_start, p_end) = if sub2 == 1 { (0, half) } else { (half, parts) };
                cmac_partitions(
                    &mut self.s2_acc_spec_l,
                    &self.s2_fdl_l,
                    &ir.s2_l,
                    head,
                    S2_MAX_PARTS,
                    p_start,
                    p_end,
                    S2_BINS,
                    use_avx2,
                );
                cmac_partitions(
                    &mut self.s2_acc_spec_r,
                    &self.s2_fdl_r,
                    &ir.s2_r,
                    head,
                    S2_MAX_PARTS,
                    p_start,
                    p_end,
                    S2_BINS,
                    use_avx2,
                );
                if true_stereo {
                    cmac_partitions(
                        &mut self.s2_acc_spec_l,
                        &self.s2_fdl_r,
                        &ir.s2_rl,
                        head,
                        S2_MAX_PARTS,
                        p_start,
                        p_end,
                        S2_BINS,
                        use_avx2,
                    );
                    cmac_partitions(
                        &mut self.s2_acc_spec_r,
                        &self.s2_fdl_l,
                        &ir.s2_lr,
                        head,
                        S2_MAX_PARTS,
                        p_start,
                        p_end,
                        S2_BINS,
                        use_avx2,
                    );
                }
            }
            _ => {
                // sub2 == 3: Single packed inverse 2048-FFT + overlap-add into `s2_next`, then swap
                // into `s2_ready` (block `sub2 == 3` already finished reading `s2_ready[768..1024)`).
                ifft_dual_half_spectra_overlap_add(
                    &self.plans.s2_inv,
                    &self.s2_acc_spec_l,
                    &self.s2_acc_spec_r,
                    S2_FFT,
                    &mut self.fft_buf[..S2_FFT],
                    &mut self.fft_scratch,
                    &mut self.s2_next_l,
                    &mut self.s2_overlap_l,
                    &mut self.s2_next_r,
                    &mut self.s2_overlap_r,
                );
                std::mem::swap(&mut self.s2_ready_l, &mut self.s2_next_l);
                std::mem::swap(&mut self.s2_ready_r, &mut self.s2_next_r);
            }
        }
    }

    fn step_stage3_slice(&mut self, sub3: usize, parts: usize) {
        let ir = self.ir.as_ref().unwrap();
        let cap = self.max_s3_parts;
        // Stagger Stage-3 4096-pt real FFT/IFFTs onto `sub2 == 1, 2` blocks (`sub3 = 1, 2, 13, 14`)
        // so they NEVER collide with Stage-2's 2048-pt FFT/IFFT on `sub2 == 0, 3` (`sub3 = 0, 15`)!
        match sub3 {
            0 => {
                self.s3_fdl_head = (self.s3_fdl_head + 1) % cap;
                self.s3_acc_spec_l.fill(Complex32::new(0.0, 0.0));
                self.s3_acc_spec_r.fill(Complex32::new(0.0, 0.0));
            }
            1 => {
                let head = self.s3_fdl_head;
                fft_real_half_s3(
                    &self.plans.s3_fwd_half,
                    &self.plans.s3_twiddles,
                    &self.s3_work_l,
                    &mut self.fft_buf[..S3_HALF_FFT],
                    &mut self.fft_scratch,
                    &mut self.s3_fdl_l[head * S3_BINS..(head + 1) * S3_BINS],
                );
            }
            2 => {
                let head = self.s3_fdl_head;
                fft_real_half_s3(
                    &self.plans.s3_fwd_half,
                    &self.plans.s3_twiddles,
                    &self.s3_work_r,
                    &mut self.fft_buf[..S3_HALF_FFT],
                    &mut self.fft_scratch,
                    &mut self.s3_fdl_r[head * S3_BINS..(head + 1) * S3_BINS],
                );
            }
            3..=12 => {
                let use_avx2 = self.use_avx2;
                let true_stereo = ir.true_stereo;
                let head = self.s3_fdl_head;
                let slice = sub3 - 3;
                let p_start = (slice * parts) / S3_MAC_SLICES;
                let p_end = ((slice + 1) * parts) / S3_MAC_SLICES;
                if p_start < p_end {
                    cmac_partitions(
                        &mut self.s3_acc_spec_l,
                        &self.s3_fdl_l,
                        &ir.s3_l,
                        head,
                        cap,
                        p_start,
                        p_end,
                        S3_BINS,
                        use_avx2,
                    );
                    cmac_partitions(
                        &mut self.s3_acc_spec_r,
                        &self.s3_fdl_r,
                        &ir.s3_r,
                        head,
                        cap,
                        p_start,
                        p_end,
                        S3_BINS,
                        use_avx2,
                    );
                    if true_stereo {
                        cmac_partitions(
                            &mut self.s3_acc_spec_l,
                            &self.s3_fdl_r,
                            &ir.s3_rl,
                            head,
                            cap,
                            p_start,
                            p_end,
                            S3_BINS,
                            use_avx2,
                        );
                        cmac_partitions(
                            &mut self.s3_acc_spec_r,
                            &self.s3_fdl_l,
                            &ir.s3_lr,
                            head,
                            cap,
                            p_start,
                            p_end,
                            S3_BINS,
                            use_avx2,
                        );
                    }
                }
            }
            13 => {
                ifft_real_half_s3_overlap_add(
                    &self.plans.s3_inv_half,
                    &self.plans.s3_twiddles,
                    &self.s3_acc_spec_l,
                    &mut self.fft_buf[..S3_HALF_FFT],
                    &mut self.fft_scratch,
                    &mut self.s3_next_l,
                    &mut self.s3_overlap_l,
                );
            }
            14 => {
                ifft_real_half_s3_overlap_add(
                    &self.plans.s3_inv_half,
                    &self.plans.s3_twiddles,
                    &self.s3_acc_spec_r,
                    &mut self.fft_buf[..S3_HALF_FFT],
                    &mut self.fft_scratch,
                    &mut self.s3_next_r,
                    &mut self.s3_overlap_r,
                );
            }
            _ => {
                // sub3 == 15 (`sub2 == 3`): swap both L and R ready buffers for the next 16 blocks.
                std::mem::swap(&mut self.s3_ready_l, &mut self.s3_next_l);
                std::mem::swap(&mut self.s3_ready_r, &mut self.s3_next_r);
            }
        }
    }
}

/// Dual-slot partitioned convolution reverb supporting click-free blending between two acoustic
/// reverb zones with zero allocations or deallocations on the audio thread.
pub struct DualZoneConvolver {
    slot_a: PartitionedConvolver,
    slot_b: PartitionedConvolver,
    /// `0.0` = 100% slot A, `1.0` = 100% slot B.
    zone_mix: Smoother,
    wet_level: Smoother,
    default_blend_frames: u32,
    smooth_frames: u32,
    buf_a: Box<[f32]>,
    buf_b: Box<[f32]>,
}

impl DualZoneConvolver {
    /// Pre-allocates both convolver slots and scratch stereo buffers once.
    #[must_use]
    pub fn new(sample_rate: u32, max_block_frames: usize, config: ConvolutionReverbConfig) -> Self {
        let plans = Arc::new(FftPlans::new());
        let sr = f64::from(sample_rate.max(1));
        let smooth_frames = ((f64::from(DEFAULT_SMOOTH_MS) * 1e-3 * sr).round() as u32).max(64);
        let wet = if config.wet_level.is_finite() {
            config.wet_level.clamp(0.0, 2.0)
        } else {
            0.5
        };
        let buf_len = max_block_frames.max(CONVOLVER_BLOCK_FRAMES) * 2;
        Self {
            slot_a: PartitionedConvolver::with_plans(Arc::clone(&plans), config.max_ir_frames),
            slot_b: PartitionedConvolver::with_plans(plans, config.max_ir_frames),
            zone_mix: Smoother::new(0.0),
            wet_level: Smoother::new(wet),
            default_blend_frames: config.default_blend_frames.max(64),
            smooth_frames,
            buf_a: vec![0.0; buf_len].into_boxed_slice(),
            buf_b: vec![0.0; buf_len].into_boxed_slice(),
        }
    }

    #[must_use]
    pub fn is_active(&self) -> bool {
        self.slot_a.has_ir() || self.slot_b.has_ir()
    }

    /// Loads a new impulse response into the currently inactive zone slot and smoothly crossfades
    /// into it over `blend_frames` (zero clicks). Returns any replaced `Arc<PreparedIr>` so the
    /// caller can retire it off the audio thread.
    pub fn transition_to_ir(
        &mut self,
        ir: Option<Arc<PreparedIr>>,
        blend_frames: Option<u32>,
    ) -> Option<Arc<PreparedIr>> {
        let frames = blend_frames.unwrap_or(self.default_blend_frames);
        // Pick the less-audible slot to replace so an active zone smoothly fades out while the
        // new zone fades in.
        let use_b = self.zone_mix.target() < 0.5;
        if use_b {
            let old = self.slot_b.set_ir(ir);
            self.zone_mix.set_target(1.0, frames);
            old
        } else {
            let old = self.slot_a.set_ir(ir);
            self.zone_mix.set_target(0.0, frames);
            old
        }
    }

    /// Directly assigns an IR to slot A (`slot == 0`) or slot B (`slot == 1`) for continuous
    /// two-zone blending via [`Self::set_zone_mix`]. Returns any previous IR for off-thread
    /// retirement.
    pub fn set_slot_ir(
        &mut self,
        slot: usize,
        ir: Option<Arc<PreparedIr>>,
    ) -> Option<Arc<PreparedIr>> {
        if slot == 0 {
            self.slot_a.set_ir(ir)
        } else {
            self.slot_b.set_ir(ir)
        }
    }

    /// Smoothly blends between Zone A (`0.0`) and Zone B (`1.0`).
    pub fn set_zone_mix(&mut self, mix: f32, fade_frames: Option<u32>) {
        let m = if mix.is_finite() {
            mix.clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.zone_mix
            .set_target(m, fade_frames.unwrap_or(self.default_blend_frames));
    }

    /// Smoothly updates the master wet return gain of the convolution reverb.
    pub fn set_wet_level(&mut self, wet: f32, fade_frames: Option<u32>) {
        let w = if wet.is_finite() {
            wet.clamp(0.0, 2.0)
        } else {
            0.0
        };
        self.wet_level
            .set_target(w, fade_frames.unwrap_or(self.smooth_frames));
    }

    /// Processes stereo interleaved `reverb_in` (`frames * 2`) and adds blended wet convolution
    /// return directly into `master_out` (`frames * channels`). Zero allocations!
    pub fn process_add(
        &mut self,
        reverb_in: &[f32],
        master_out: &mut [f32],
        channels: usize,
        frames: usize,
    ) {
        if !self.is_active() || frames == 0 {
            return;
        }
        let max_chunk = self.buf_a.len() / 2;
        let mut offset = 0usize;

        while offset < frames {
            let n = (frames - offset).min(max_chunk);
            let in_slice = &reverb_in[offset * 2..(offset + n) * 2];

            let mix_cur = self.zone_mix.current();
            let mix_ramping = self.zone_mix.is_ramping();
            let need_a = self.slot_a.has_ir() && (mix_ramping || mix_cur < 1.0 - 1e-6);
            let need_b = self.slot_b.has_ir() && (mix_ramping || mix_cur > 1e-6);

            if need_a {
                self.slot_a
                    .process_stereo(in_slice, &mut self.buf_a[..n * 2], n);
            } else {
                self.buf_a[..n * 2].fill(0.0);
            }
            if need_b {
                self.slot_b
                    .process_stereo(in_slice, &mut self.buf_b[..n * 2], n);
            } else {
                self.buf_b[..n * 2].fill(0.0);
            }

            for i in 0..n {
                let m = self.zone_mix.next_value();
                let wet = self.wet_level.next_value();
                if wet <= 1e-7 {
                    continue;
                }
                let wa = 1.0 - m;
                let wb = m;
                let l = (self.buf_a[i * 2] * wa + self.buf_b[i * 2] * wb) * wet;
                let r = (self.buf_a[i * 2 + 1] * wa + self.buf_b[i * 2 + 1] * wb) * wet;

                let base = (offset + i) * channels;
                match channels {
                    2 => {
                        master_out[base] += l;
                        master_out[base + 1] += r;
                    }
                    6 => {
                        master_out[base] += l;
                        master_out[base + 1] += r;
                        master_out[base + 4] += l * 0.5;
                        master_out[base + 5] += r * 0.5;
                    }
                    8 => {
                        master_out[base] += l;
                        master_out[base + 1] += r;
                        master_out[base + 4] += l * 0.4;
                        master_out[base + 5] += r * 0.4;
                        master_out[base + 6] += l * 0.4;
                        master_out[base + 7] += r * 0.4;
                    }
                    _ => {
                        for c in 0..channels {
                            master_out[base + c] += if (c & 1) == 0 { l } else { r };
                        }
                    }
                }
            }
            offset += n;
        }
    }
}

/// Computes two half-spectra (`out_l`, `out_r`) from two zero-padded real inputs (`in_l`, `in_r`)
/// using a single `fft_len`-point complex FFT (`z = in_l + i * in_r`).
#[allow(clippy::too_many_arguments)]
#[inline]
fn fft_dual_real_into_half_spectra(
    fft: &Arc<dyn Fft<f32>>,
    in_l: &[f32],
    in_r: &[f32],
    fft_len: usize,
    fft_buf: &mut [Complex32],
    scratch: &mut [Complex32],
    out_l: &mut [Complex32],
    out_r: &mut [Complex32],
) {
    let half_t = in_l.len();
    for i in 0..half_t {
        fft_buf[i] = Complex32::new(in_l[i], in_r[i]);
    }
    fft_buf[half_t..fft_len].fill(Complex32::new(0.0, 0.0));
    fft.process_with_scratch(fft_buf, scratch);

    let half_n = fft_len / 2;
    out_l[0] = Complex32::new(fft_buf[0].re, 0.0);
    out_r[0] = Complex32::new(fft_buf[0].im, 0.0);
    out_l[half_n] = Complex32::new(fft_buf[half_n].re, 0.0);
    out_r[half_n] = Complex32::new(fft_buf[half_n].im, 0.0);
    for k in 1..half_n {
        let a = fft_buf[k];
        let b = fft_buf[fft_len - k];
        out_l[k] = Complex32::new(0.5 * (a.re + b.re), 0.5 * (a.im - b.im));
        out_r[k] = Complex32::new(0.5 * (a.im + b.im), 0.5 * (b.re - a.re));
    }
}

/// Computes two real overlap-add blocks (`ready_l/overlap_l`, `ready_r/overlap_r`) from two
/// Hermitian half-spectra (`spec_l`, `spec_r`) using a single `fft_len`-point complex IFFT.
#[allow(clippy::too_many_arguments)]
#[inline]
fn ifft_dual_half_spectra_overlap_add(
    ifft: &Arc<dyn Fft<f32>>,
    spec_l: &[Complex32],
    spec_r: &[Complex32],
    fft_len: usize,
    fft_buf: &mut [Complex32],
    scratch: &mut [Complex32],
    ready_l: &mut [f32],
    overlap_l: &mut [f32],
    ready_r: &mut [f32],
    overlap_r: &mut [f32],
) {
    let half_n = fft_len / 2;
    fft_buf[0] = Complex32::new(spec_l[0].re, spec_r[0].re);
    fft_buf[half_n] = Complex32::new(spec_l[half_n].re, spec_r[half_n].re);
    for k in 1..half_n {
        let l = spec_l[k];
        let r = spec_r[k];
        // Z[k] = L[k] + i * R[k], Z[N - k] = conj(L[k]) + i * conj(R[k]).
        fft_buf[k] = Complex32::new(l.re - r.im, l.im + r.re);
        fft_buf[fft_len - k] = Complex32::new(l.re + r.im, r.re - l.im);
    }
    ifft.process_with_scratch(fft_buf, scratch);

    for i in 0..half_n {
        let z0 = fft_buf[i];
        let z1 = fft_buf[half_n + i];
        ready_l[i] = overlap_l[i] + z0.re;
        overlap_l[i] = z1.re;
        ready_r[i] = overlap_r[i] + z0.im;
        overlap_r[i] = z1.im;
    }
}

/// Real-to-complex Stage-3 forward FFT (`N = 8192`) using a single `4096`-point complex FFT over
/// even/odd pairs + precomputed twiddle split.
#[inline]
fn fft_real_half_s3(
    fft_half: &Arc<dyn Fft<f32>>,
    twiddles: &[Complex32],
    time_in: &[f32],
    fft_buf: &mut [Complex32],
    scratch: &mut [Complex32],
    out_half: &mut [Complex32],
) {
    const M: usize = S3_HALF_FFT; // 4096
    const M_HALF: usize = M / 2; // 2048

    for m in 0..M_HALF {
        fft_buf[m] = Complex32::new(time_in[m * 2], time_in[m * 2 + 1]);
    }
    fft_buf[M_HALF..M].fill(Complex32::new(0.0, 0.0));
    fft_half.process_with_scratch(&mut fft_buf[..M], scratch);

    let z0 = fft_buf[0];
    out_half[0] = Complex32::new(z0.re + z0.im, 0.0);
    out_half[M] = Complex32::new(z0.re - z0.im, 0.0);
    let zm = fft_buf[M_HALF];
    out_half[M_HALF] = Complex32::new(zm.re, -zm.im);

    for k in 1..M_HALF {
        let a = fft_buf[k];
        let b = fft_buf[M - k];
        let e_re = 0.5 * (a.re + b.re);
        let e_im = 0.5 * (a.im - b.im);
        let o_re = 0.5 * (a.im + b.im);
        let o_im = 0.5 * (b.re - a.re);
        let w = twiddles[k];
        let wo_re = w.re * o_re - w.im * o_im;
        let wo_im = w.re * o_im + w.im * o_re;
        out_half[k] = Complex32::new(e_re + wo_re, e_im + wo_im);
        out_half[M - k] = Complex32::new(e_re - wo_re, wo_im - e_im);
    }
}

/// Complex-to-real Stage-3 inverse FFT + overlap-add (`N = 8192`) using a single `4096`-point
/// complex IFFT. Keeps the factor of 2 in the pre-pass so output matches `1 / 8192` pre-scaling.
#[inline]
fn ifft_real_half_s3_overlap_add(
    ifft_half: &Arc<dyn Fft<f32>>,
    twiddles: &[Complex32],
    half_spec: &[Complex32],
    fft_buf: &mut [Complex32],
    scratch: &mut [Complex32],
    out_ready: &mut [f32],
    out_overlap: &mut [f32],
) {
    const M: usize = S3_HALF_FFT; // 4096
    const M_HALF: usize = M / 2; // 2048

    let x0 = half_spec[0].re;
    let xn = half_spec[M].re;
    fft_buf[0] = Complex32::new(x0 + xn, x0 - xn);
    let xm = half_spec[M_HALF];
    fft_buf[M_HALF] = Complex32::new(2.0 * xm.re, -2.0 * xm.im);

    for k in 1..M_HALF {
        let xk = half_spec[k];
        let xmk = half_spec[M - k];
        let e2_re = xk.re + xmk.re;
        let e2_im = xk.im - xmk.im;
        let d_re = xk.re - xmk.re;
        let d_im = xk.im + xmk.im;
        let w = twiddles[k];
        // conj(w) * d = (w.re * d.re + w.im * d.im) + i * (w.re * d.im - w.im * d.re)
        let o2_re = w.re * d_re + w.im * d_im;
        let o2_im = w.re * d_im - w.im * d_re;
        fft_buf[k] = Complex32::new(e2_re - o2_im, e2_im + o2_re);
        fft_buf[M - k] = Complex32::new(e2_re + o2_im, o2_re - e2_im);
    }

    ifft_half.process_with_scratch(&mut fft_buf[..M], scratch);

    for m in 0..M_HALF {
        let z0 = fft_buf[m];
        let z1 = fft_buf[M_HALF + m];
        let i0 = m * 2;
        out_ready[i0] = out_overlap[i0] + z0.re;
        out_ready[i0 + 1] = out_overlap[i0 + 1] + z0.im;
        out_overlap[i0] = z1.re;
        out_overlap[i0 + 1] = z1.im;
    }
}

fn detect_avx2_fma() -> bool {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        std::arch::is_x86_feature_detected!("avx2") && std::arch::is_x86_feature_detected!("fma")
    }
    #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
    {
        false
    }
}

/// Accumulates `p in p_start..p_end` of `fdl[fdl_idx(p)] * ir[p]` into `acc`, fusing 2 or 4
/// partitions per pass in AVX2 registers to minimize `acc` L1/L2 traffic.
#[allow(clippy::too_many_arguments)]
#[inline]
fn cmac_partitions(
    acc: &mut [Complex32],
    fdl: &[Complex32],
    ir: &[Complex32],
    head: usize,
    cap: usize,
    p_start: usize,
    p_end: usize,
    bins: usize,
    use_avx2: bool,
) {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if use_avx2 {
        let mut p = p_start;
        while p + 4 <= p_end {
            let f0 = (head + cap - p) % cap;
            let f1 = (head + cap - (p + 1)) % cap;
            let f2 = (head + cap - (p + 2)) % cap;
            let f3 = (head + cap - (p + 3)) % cap;
            // SAFETY: `use_avx2` verified AVX2+FMA support and every slice has length `bins`.
            unsafe {
                cmac_add4_avx2(
                    acc,
                    &fdl[f0 * bins..(f0 + 1) * bins],
                    &ir[p * bins..(p + 1) * bins],
                    &fdl[f1 * bins..(f1 + 1) * bins],
                    &ir[(p + 1) * bins..(p + 2) * bins],
                    &fdl[f2 * bins..(f2 + 1) * bins],
                    &ir[(p + 2) * bins..(p + 3) * bins],
                    &fdl[f3 * bins..(f3 + 1) * bins],
                    &ir[(p + 3) * bins..(p + 4) * bins],
                );
            }
            p += 4;
        }
        while p + 2 <= p_end {
            let f0 = (head + cap - p) % cap;
            let f1 = (head + cap - (p + 1)) % cap;
            // SAFETY: `use_avx2` verified AVX2+FMA support and every slice has length `bins`.
            unsafe {
                cmac_add2_avx2(
                    acc,
                    &fdl[f0 * bins..(f0 + 1) * bins],
                    &ir[p * bins..(p + 1) * bins],
                    &fdl[f1 * bins..(f1 + 1) * bins],
                    &ir[(p + 1) * bins..(p + 2) * bins],
                );
            }
            p += 2;
        }
        while p < p_end {
            let f0 = (head + cap - p) % cap;
            // SAFETY: `use_avx2` verified AVX2+FMA support and every slice has length `bins`.
            unsafe {
                cmac_add_avx2(
                    acc,
                    &fdl[f0 * bins..(f0 + 1) * bins],
                    &ir[p * bins..(p + 1) * bins],
                );
            }
            p += 1;
        }
        return;
    }

    let _ = use_avx2;
    for p in p_start..p_end {
        let fdl_idx = (head + cap - p) % cap;
        let x = &fdl[fdl_idx * bins..(fdl_idx + 1) * bins];
        let h = &ir[p * bins..(p + 1) * bins];
        for ((a, xv), hv) in acc.iter_mut().zip(x.iter()).zip(h.iter()) {
            a.re += xv.re * hv.re - xv.im * hv.im;
            a.im += xv.re * hv.im + xv.im * hv.re;
        }
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2,fma")]
unsafe fn cmac_add_avx2(acc: &mut [Complex32], x: &[Complex32], h: &[Complex32]) {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;

    let n = acc.len().min(x.len()).min(h.len());
    let vec_n = n & !3;
    let a_ptr = acc.as_mut_ptr().cast::<f32>();
    let x_ptr = x.as_ptr().cast::<f32>();
    let h_ptr = h.as_ptr().cast::<f32>();
    let sign_even = _mm256_setr_ps(-0.0, 0.0, -0.0, 0.0, -0.0, 0.0, -0.0, 0.0);

    let mut i = 0usize;
    while i < vec_n {
        let off = i * 2;
        // SAFETY: `off + 8 <= n * 2` and `Complex32` is `#[repr(C)] { re: f32, im: f32 }`.
        unsafe {
            let mut va = _mm256_loadu_ps(a_ptr.add(off));
            let vx = _mm256_loadu_ps(x_ptr.add(off));
            let vh = _mm256_loadu_ps(h_ptr.add(off));
            let vh_ns = _mm256_xor_ps(_mm256_permute_ps(vh, 0xB1), sign_even);
            va = _mm256_fmadd_ps(_mm256_moveldup_ps(vx), vh, va);
            va = _mm256_fmadd_ps(_mm256_movehdup_ps(vx), vh_ns, va);
            _mm256_storeu_ps(a_ptr.add(off), va);
        }
        i += 4;
    }
    for k in vec_n..n {
        let xv = x[k];
        let hv = h[k];
        acc[k].re = xv.re.mul_add(hv.re, acc[k].re) - xv.im * hv.im;
        acc[k].im = xv.re.mul_add(hv.im, acc[k].im) + xv.im * hv.re;
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2,fma")]
unsafe fn cmac_add2_avx2(
    acc: &mut [Complex32],
    x0: &[Complex32],
    h0: &[Complex32],
    x1: &[Complex32],
    h1: &[Complex32],
) {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;

    let n = acc
        .len()
        .min(x0.len())
        .min(h0.len())
        .min(x1.len())
        .min(h1.len());
    let vec_n = n & !3;
    let a_ptr = acc.as_mut_ptr().cast::<f32>();
    let x0_ptr = x0.as_ptr().cast::<f32>();
    let h0_ptr = h0.as_ptr().cast::<f32>();
    let x1_ptr = x1.as_ptr().cast::<f32>();
    let h1_ptr = h1.as_ptr().cast::<f32>();
    let sign_even = _mm256_setr_ps(-0.0, 0.0, -0.0, 0.0, -0.0, 0.0, -0.0, 0.0);

    let mut i = 0usize;
    while i < vec_n {
        let off = i * 2;
        // SAFETY: `off + 8 <= n * 2` and `Complex32` is `#[repr(C)] { re: f32, im: f32 }`.
        unsafe {
            let mut va = _mm256_loadu_ps(a_ptr.add(off));
            let vx0 = _mm256_loadu_ps(x0_ptr.add(off));
            let vh0 = _mm256_loadu_ps(h0_ptr.add(off));
            let vx1 = _mm256_loadu_ps(x1_ptr.add(off));
            let vh1 = _mm256_loadu_ps(h1_ptr.add(off));
            let vh0_ns = _mm256_xor_ps(_mm256_permute_ps(vh0, 0xB1), sign_even);
            let vh1_ns = _mm256_xor_ps(_mm256_permute_ps(vh1, 0xB1), sign_even);
            va = _mm256_fmadd_ps(_mm256_moveldup_ps(vx0), vh0, va);
            va = _mm256_fmadd_ps(_mm256_movehdup_ps(vx0), vh0_ns, va);
            va = _mm256_fmadd_ps(_mm256_moveldup_ps(vx1), vh1, va);
            va = _mm256_fmadd_ps(_mm256_movehdup_ps(vx1), vh1_ns, va);
            _mm256_storeu_ps(a_ptr.add(off), va);
        }
        i += 4;
    }
    for k in vec_n..n {
        for (xv, hv) in [(x0[k], h0[k]), (x1[k], h1[k])] {
            acc[k].re = xv.re.mul_add(hv.re, acc[k].re) - xv.im * hv.im;
            acc[k].im = xv.re.mul_add(hv.im, acc[k].im) + xv.im * hv.re;
        }
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2,fma")]
#[allow(clippy::too_many_arguments)]
unsafe fn cmac_add4_avx2(
    acc: &mut [Complex32],
    x0: &[Complex32],
    h0: &[Complex32],
    x1: &[Complex32],
    h1: &[Complex32],
    x2: &[Complex32],
    h2: &[Complex32],
    x3: &[Complex32],
    h3: &[Complex32],
) {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;

    let n = acc
        .len()
        .min(x0.len())
        .min(h0.len())
        .min(x1.len())
        .min(h1.len())
        .min(x2.len())
        .min(h2.len())
        .min(x3.len())
        .min(h3.len());
    let vec_n = n & !3;
    let a_ptr = acc.as_mut_ptr().cast::<f32>();
    let x0_ptr = x0.as_ptr().cast::<f32>();
    let h0_ptr = h0.as_ptr().cast::<f32>();
    let x1_ptr = x1.as_ptr().cast::<f32>();
    let h1_ptr = h1.as_ptr().cast::<f32>();
    let x2_ptr = x2.as_ptr().cast::<f32>();
    let h2_ptr = h2.as_ptr().cast::<f32>();
    let x3_ptr = x3.as_ptr().cast::<f32>();
    let h3_ptr = h3.as_ptr().cast::<f32>();
    let sign_even = _mm256_setr_ps(-0.0, 0.0, -0.0, 0.0, -0.0, 0.0, -0.0, 0.0);

    let mut i = 0usize;
    while i < vec_n {
        let off = i * 2;
        // SAFETY: `off + 8 <= n * 2` and `Complex32` is `#[repr(C)] { re: f32, im: f32 }`.
        unsafe {
            let mut va0 = _mm256_loadu_ps(a_ptr.add(off));
            let mut va1 = _mm256_setzero_ps();

            let vx0 = _mm256_loadu_ps(x0_ptr.add(off));
            let vh0 = _mm256_loadu_ps(h0_ptr.add(off));
            let vx1 = _mm256_loadu_ps(x1_ptr.add(off));
            let vh1 = _mm256_loadu_ps(h1_ptr.add(off));
            va0 = _mm256_fmadd_ps(_mm256_moveldup_ps(vx0), vh0, va0);
            va0 = _mm256_fmadd_ps(
                _mm256_movehdup_ps(vx0),
                _mm256_xor_ps(_mm256_permute_ps(vh0, 0xB1), sign_even),
                va0,
            );
            va1 = _mm256_fmadd_ps(_mm256_moveldup_ps(vx1), vh1, va1);
            va1 = _mm256_fmadd_ps(
                _mm256_movehdup_ps(vx1),
                _mm256_xor_ps(_mm256_permute_ps(vh1, 0xB1), sign_even),
                va1,
            );

            let vx2 = _mm256_loadu_ps(x2_ptr.add(off));
            let vh2 = _mm256_loadu_ps(h2_ptr.add(off));
            let vx3 = _mm256_loadu_ps(x3_ptr.add(off));
            let vh3 = _mm256_loadu_ps(h3_ptr.add(off));
            va0 = _mm256_fmadd_ps(_mm256_moveldup_ps(vx2), vh2, va0);
            va0 = _mm256_fmadd_ps(
                _mm256_movehdup_ps(vx2),
                _mm256_xor_ps(_mm256_permute_ps(vh2, 0xB1), sign_even),
                va0,
            );
            va1 = _mm256_fmadd_ps(_mm256_moveldup_ps(vx3), vh3, va1);
            va1 = _mm256_fmadd_ps(
                _mm256_movehdup_ps(vx3),
                _mm256_xor_ps(_mm256_permute_ps(vh3, 0xB1), sign_even),
                va1,
            );

            _mm256_storeu_ps(a_ptr.add(off), _mm256_add_ps(va0, va1));
        }
        i += 4;
    }
    for k in vec_n..n {
        for (xv, hv) in [
            (x0[k], h0[k]),
            (x1[k], h1[k]),
            (x2[k], h2[k]),
            (x3[k], h3[k]),
        ] {
            acc[k].re = xv.re.mul_add(hv.re, acc[k].re) - xv.im * hv.im;
            acc[k].im = xv.re.mul_add(hv.im, acc[k].im) + xv.im * hv.re;
        }
    }
}

/// 256-tap time-vectorized direct head FIR block (`work.len() >= out.len() + HEAD_LEN - 1`).
#[inline]
fn convolve256_block(work: &[f32], h_rev: &[f32; HEAD_LEN], out: &mut [f32], use_avx2: bool) {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if use_avx2 {
        // SAFETY: `use_avx2` verified AVX2+FMA support.
        unsafe {
            convolve256_block_avx2(work, h_rev, out);
        }
        return;
    }
    let _ = use_avx2;
    convolve256_block_scalar(work, h_rev, out);
}

#[inline]
fn convolve256_dual_block(
    work: &[f32],
    h_a_rev: &[f32; HEAD_LEN],
    h_b_rev: &[f32; HEAD_LEN],
    out_a: &mut [f32],
    out_b: &mut [f32],
    use_avx2: bool,
) {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if use_avx2 {
        // SAFETY: `use_avx2` verified AVX2+FMA support.
        unsafe {
            convolve256_dual_avx2::<false>(work, h_a_rev, h_b_rev, out_a, out_b);
        }
        return;
    }
    let _ = use_avx2;
    convolve256_block_scalar(work, h_a_rev, out_a);
    convolve256_block_scalar(work, h_b_rev, out_b);
}

#[inline]
fn convolve256_dual_add_block(
    work: &[f32],
    h_a_rev: &[f32; HEAD_LEN],
    h_b_rev: &[f32; HEAD_LEN],
    out_a: &mut [f32],
    out_b: &mut [f32],
    use_avx2: bool,
) {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if use_avx2 {
        // SAFETY: `use_avx2` verified AVX2+FMA support.
        unsafe {
            convolve256_dual_avx2::<true>(work, h_a_rev, h_b_rev, out_a, out_b);
        }
        return;
    }
    let _ = use_avx2;
    let mut tmp_a = [0.0_f32; CONVOLVER_BLOCK_FRAMES];
    let mut tmp_b = [0.0_f32; CONVOLVER_BLOCK_FRAMES];
    let n = out_a.len();
    convolve256_block_scalar(work, h_a_rev, &mut tmp_a[..n]);
    convolve256_block_scalar(work, h_b_rev, &mut tmp_b[..n]);
    for i in 0..n {
        out_a[i] += tmp_a[i];
        out_b[i] += tmp_b[i];
    }
}

fn convolve256_block_scalar(work: &[f32], h_rev: &[f32; HEAD_LEN], out: &mut [f32]) {
    let n = out.len();
    let mut t = 0usize;
    while t + 8 <= n {
        let mut acc = [0.0_f32; 8];
        for j in 0..HEAD_LEN {
            let hj = h_rev[j];
            let x = &work[t + j..t + j + 8];
            for lane in 0..8 {
                acc[lane] += x[lane] * hj;
            }
        }
        out[t..t + 8].copy_from_slice(&acc);
        t += 8;
    }
    while t < n {
        let x = &work[t..t + HEAD_LEN];
        let mut sum = 0.0_f32;
        for j in 0..HEAD_LEN {
            sum += x[j] * h_rev[j];
        }
        out[t] = sum;
        t += 1;
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2,fma")]
unsafe fn convolve256_block_avx2(work: &[f32], h_rev: &[f32; HEAD_LEN], out: &mut [f32]) {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;

    let n = out.len();
    debug_assert!(work.len() >= n + HEAD_LEN - 1);
    let w_ptr = work.as_ptr();
    let h_ptr = h_rev.as_ptr();
    let out_ptr = out.as_mut_ptr();

    let mut t = 0usize;
    while t + 32 <= n {
        let mut acc0 = _mm256_setzero_ps();
        let mut acc1 = _mm256_setzero_ps();
        let mut acc2 = _mm256_setzero_ps();
        let mut acc3 = _mm256_setzero_ps();
        for j in 0..HEAD_LEN {
            // SAFETY: `t + 32 <= n` and `j < HEAD_LEN` imply `t + j + 32 <= n + HEAD_LEN - 1 <= work.len()`.
            unsafe {
                let h = _mm256_broadcast_ss(&*h_ptr.add(j));
                acc0 = _mm256_fmadd_ps(_mm256_loadu_ps(w_ptr.add(t + j)), h, acc0);
                acc1 = _mm256_fmadd_ps(_mm256_loadu_ps(w_ptr.add(t + j + 8)), h, acc1);
                acc2 = _mm256_fmadd_ps(_mm256_loadu_ps(w_ptr.add(t + j + 16)), h, acc2);
                acc3 = _mm256_fmadd_ps(_mm256_loadu_ps(w_ptr.add(t + j + 24)), h, acc3);
            }
        }
        // SAFETY: `t + 32 <= n <= out.len()`.
        unsafe {
            _mm256_storeu_ps(out_ptr.add(t), acc0);
            _mm256_storeu_ps(out_ptr.add(t + 8), acc1);
            _mm256_storeu_ps(out_ptr.add(t + 16), acc2);
            _mm256_storeu_ps(out_ptr.add(t + 24), acc3);
        }
        t += 32;
    }
    while t + 8 <= n {
        let mut acc = _mm256_setzero_ps();
        for j in 0..HEAD_LEN {
            // SAFETY: `t + 8 <= n` and `j < HEAD_LEN` imply `t + j + 8 <= work.len()`.
            unsafe {
                let h = _mm256_broadcast_ss(&*h_ptr.add(j));
                acc = _mm256_fmadd_ps(_mm256_loadu_ps(w_ptr.add(t + j)), h, acc);
            }
        }
        // SAFETY: `t + 8 <= n <= out.len()`.
        unsafe {
            _mm256_storeu_ps(out_ptr.add(t), acc);
        }
        t += 8;
    }
    while t < n {
        let x = &work[t..t + HEAD_LEN];
        let mut sum = 0.0_f32;
        for j in 0..HEAD_LEN {
            sum += x[j] * h_rev[j];
        }
        out[t] = sum;
        t += 1;
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2,fma")]
unsafe fn convolve256_dual_avx2<const ADD: bool>(
    work: &[f32],
    h_a_rev: &[f32; HEAD_LEN],
    h_b_rev: &[f32; HEAD_LEN],
    out_a: &mut [f32],
    out_b: &mut [f32],
) {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;

    let n = out_a.len();
    debug_assert!(work.len() >= n + HEAD_LEN - 1 && out_b.len() >= n);
    let w_ptr = work.as_ptr();
    let ha_ptr = h_a_rev.as_ptr();
    let hb_ptr = h_b_rev.as_ptr();
    let oa_ptr = out_a.as_mut_ptr();
    let ob_ptr = out_b.as_mut_ptr();

    let mut t = 0usize;
    while t + 16 <= n {
        let (mut a0, mut a1, mut b0, mut b1) = if ADD {
            // SAFETY: `t + 16 <= n <= out_a.len(), out_b.len()`.
            unsafe {
                (
                    _mm256_loadu_ps(oa_ptr.add(t)),
                    _mm256_loadu_ps(oa_ptr.add(t + 8)),
                    _mm256_loadu_ps(ob_ptr.add(t)),
                    _mm256_loadu_ps(ob_ptr.add(t + 8)),
                )
            }
        } else {
            (
                _mm256_setzero_ps(),
                _mm256_setzero_ps(),
                _mm256_setzero_ps(),
                _mm256_setzero_ps(),
            )
        };
        for j in 0..HEAD_LEN {
            // SAFETY: `t + 16 <= n` and `j < HEAD_LEN` imply `t + j + 16 <= work.len()`.
            unsafe {
                let x0 = _mm256_loadu_ps(w_ptr.add(t + j));
                let x1 = _mm256_loadu_ps(w_ptr.add(t + j + 8));
                let ha = _mm256_broadcast_ss(&*ha_ptr.add(j));
                let hb = _mm256_broadcast_ss(&*hb_ptr.add(j));
                a0 = _mm256_fmadd_ps(x0, ha, a0);
                a1 = _mm256_fmadd_ps(x1, ha, a1);
                b0 = _mm256_fmadd_ps(x0, hb, b0);
                b1 = _mm256_fmadd_ps(x1, hb, b1);
            }
        }
        // SAFETY: `t + 16 <= n <= out_a.len(), out_b.len()`.
        unsafe {
            _mm256_storeu_ps(oa_ptr.add(t), a0);
            _mm256_storeu_ps(oa_ptr.add(t + 8), a1);
            _mm256_storeu_ps(ob_ptr.add(t), b0);
            _mm256_storeu_ps(ob_ptr.add(t + 8), b1);
        }
        t += 16;
    }
    while t < n {
        let x = &work[t..t + HEAD_LEN];
        let mut sa = if ADD { out_a[t] } else { 0.0 };
        let mut sb = if ADD { out_b[t] } else { 0.0 };
        for j in 0..HEAD_LEN {
            let xv = x[j];
            sa += xv * h_a_rev[j];
            sb += xv * h_b_rev[j];
        }
        out_a[t] = sa;
        out_b[t] = sb;
        t += 1;
    }
}
