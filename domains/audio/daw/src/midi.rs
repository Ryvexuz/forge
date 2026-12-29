//! MIDI piano-roll clip, quantization, transpose, and polyphonic synthesis.

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MidiNote {
    pub pitch: u8,
    pub velocity: u8,
    pub start_tick: u64,
    pub duration_ticks: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MidiError {
    InvalidNote(&'static str),
    InvalidGrid,
}

impl fmt::Display for MidiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidNote(m) => write!(f, "invalid MIDI note: {m}"),
            Self::InvalidGrid => write!(f, "invalid quantize grid step"),
        }
    }
}

impl std::error::Error for MidiError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MidiClip {
    pub ticks_per_beat: u32,
    pub notes: Vec<MidiNote>,
}

impl MidiClip {
    #[must_use]
    pub fn new(ticks_per_beat: u32) -> Self {
        Self {
            ticks_per_beat,
            notes: Vec::new(),
        }
    }

    pub fn add_note(&mut self, note: MidiNote) -> Result<(), MidiError> {
        if note.pitch > 127 || note.velocity == 0 || note.velocity > 127 || note.duration_ticks == 0
        {
            return Err(MidiError::InvalidNote(
                "pitch/velocity/duration out of range",
            ));
        }
        self.notes.push(note);
        Ok(())
    }

    pub fn quantize(&mut self, grid_ticks: u64) -> Result<(), MidiError> {
        if grid_ticks == 0 {
            return Err(MidiError::InvalidGrid);
        }
        for n in &mut self.notes {
            let rem = n.start_tick % grid_ticks;
            n.start_tick = if rem * 2 >= grid_ticks {
                n.start_tick - rem + grid_ticks
            } else {
                n.start_tick - rem
            };
        }
        Ok(())
    }

    /// Tick just past the last sounding note (0 when empty).
    #[must_use]
    pub fn end_tick(&self) -> u64 {
        self.notes
            .iter()
            .map(|n| n.start_tick.saturating_add(n.duration_ticks))
            .max()
            .unwrap_or(0)
    }

    pub fn transpose(&mut self, semitones: i32) {
        for n in &mut self.notes {
            let shifted = (i32::from(n.pitch) + semitones).clamp(0, 127);
            n.pitch = shifted as u8;
        }
    }

    /// Synthesizes polyphonic stereo samples `[L, R]` at `sample_rate` and `bpm`.
    #[must_use]
    pub fn render_stereo(&self, total_frames: usize, sample_rate: u32, bpm: f64) -> Vec<[f64; 2]> {
        let mut out = vec![[0.0_f64; 2]; total_frames];
        let ticks_per_sec = f64::from(self.ticks_per_beat) * (bpm / 60.0);
        let sr = f64::from(sample_rate);
        for n in &self.notes {
            let s0 = ((n.start_tick as f64 / ticks_per_sec) * sr).round() as usize;
            let s1 =
                (((n.start_tick + n.duration_ticks) as f64 / ticks_per_sec) * sr).round() as usize;
            render_note_into(&mut out, s0, s1, n.pitch, n.velocity, sr);
        }
        out
    }
}

/// Shared note synthesizer used by both [`MidiClip::render_stereo`] and
/// [`crate::tempo_map::render_midi_with_tempo_map`] so constant-tempo output stays bit-identical.
///
/// Uses the trig identity `sin(x) + 0.3 * sin(2x) = sin(x) * (1.0 + 0.6 * cos(x))` with a
/// complex phasor re-synced every 256 samples (error < 1e-13) and splits attack/sustain/release.
pub(crate) fn render_note_into(
    out: &mut [[f64; 2]],
    s0: usize,
    s1: usize,
    pitch: u8,
    velocity: u8,
    sr: f64,
) {
    let end = s1.min(out.len());
    if s0 >= end {
        return;
    }
    let freq = 440.0 * 2.0_f64.powf((f64::from(pitch) - 69.0) / 12.0);
    let amp = (f64::from(velocity) / 127.0) * 0.25;
    let scale = 0.77 * amp;
    let len = s1.saturating_sub(s0).max(1);
    let atk = ((sr * 0.005) as usize).max(1);
    let rel = ((sr * 0.015) as usize).max(1);
    let w = std::f64::consts::TAU * freq / sr;
    let count = end - s0;
    let dst = &mut out[s0..end];

    let rel_start = len.saturating_sub(rel);
    let sus_start = atk.min(count);
    let sus_end = rel_start.min(count).max(sus_start);

    // 1. Attack region [0..sus_start) (may overlap release on very short notes)
    if sus_start > 0 {
        render_envelope_region(&mut dst[..sus_start], 0, len, atk, rel, w, scale);
    }

    // 2. Pure sustain region [sus_start..sus_end): env == 1.0
    if sus_end > sus_start {
        #[cfg(target_arch = "x86_64")]
        if std::arch::is_x86_feature_detected!("avx2") && std::arch::is_x86_feature_detected!("fma")
        {
            // SAFETY: Runtime feature check confirmed AVX2 and FMA support.
            unsafe {
                render_sustain_avx2(&mut dst[sus_start..sus_end], sus_start, w, scale);
            }
        } else {
            render_sustain_scalar(&mut dst[sus_start..sus_end], sus_start, w, scale);
        }
        #[cfg(not(target_arch = "x86_64"))]
        render_sustain_scalar(&mut dst[sus_start..sus_end], sus_start, w, scale);
    }

    // 3. Release region [sus_end..count)
    if count > sus_end {
        render_envelope_region(&mut dst[sus_end..count], sus_end, len, atk, rel, w, scale);
    }
}

fn render_envelope_region(
    dst: &mut [[f64; 2]],
    start_idx: usize,
    len: usize,
    atk: usize,
    rel: usize,
    w: f64,
    scale: f64,
) {
    let inv_atk = 1.0 / (atk as f64);
    let inv_rel = 1.0 / (rel as f64);
    let (ds, dc) = w.sin_cos();
    let mut off = 0usize;
    while off < dst.len() {
        let block_end = (off + 256).min(dst.len());
        let (mut s, mut c) = (w * ((start_idx + off) as f64)).sin_cos();
        for (idx, frame) in (start_idx + off..).zip(&mut dst[off..block_end]) {
            let mut env = 1.0_f64;
            if idx < atk {
                env *= (idx as f64) * inv_atk;
            }
            let tail = len.saturating_sub(idx);
            if tail < rel {
                env *= (tail as f64) * inv_rel;
            }
            let sig = s * (1.0 + 0.6 * c) * scale * env;
            frame[0] += sig;
            frame[1] += sig;
            let nc = c * dc - s * ds;
            let ns = s * dc + c * ds;
            c = nc;
            s = ns;
        }
        off = block_end;
    }
}

pub(crate) fn render_sustain_scalar(dst: &mut [[f64; 2]], base_idx: usize, w: f64, scale: f64) {
    let (ds, dc) = w.sin_cos();
    let mut off = 0usize;
    while off < dst.len() {
        let block_end = (off + 256).min(dst.len());
        let (mut s, mut c) = (w * ((base_idx + off) as f64)).sin_cos();
        for frame in &mut dst[off..block_end] {
            let sig = s * (1.0 + 0.6 * c) * scale;
            frame[0] += sig;
            frame[1] += sig;
            let nc = c * dc - s * ds;
            let ns = s * dc + c * ds;
            c = nc;
            s = ns;
        }
        off = block_end;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2", enable = "fma")]
pub(crate) unsafe fn render_sustain_avx2(
    dst: &mut [[f64; 2]],
    base_idx: usize,
    w: f64,
    scale: f64,
) {
    use core::arch::x86_64::{
        _mm256_add_pd, _mm256_fmadd_pd, _mm256_fmsub_pd, _mm256_loadu_pd, _mm256_mul_pd,
        _mm256_permute2f128_pd, _mm256_set_pd, _mm256_set1_pd, _mm256_storeu_pd,
        _mm256_unpackhi_pd, _mm256_unpacklo_pd,
    };
    let (ds4, dc4) = (4.0 * w).sin_cos();
    let v_dc4 = _mm256_set1_pd(dc4);
    let v_ds4 = _mm256_set1_pd(ds4);
    let v_one = _mm256_set1_pd(1.0);
    let v_06 = _mm256_set1_pd(0.6);
    let v_scale = _mm256_set1_pd(scale);

    let len = dst.len();
    let mut off = 0usize;
    while off + 4 <= len {
        let block_end = (off + 256).min(len & !3);
        let i0 = (base_idx + off) as f64;
        let (s0, c0) = (w * i0).sin_cos();
        let (s1, c1) = (w * (i0 + 1.0)).sin_cos();
        let (s2, c2) = (w * (i0 + 2.0)).sin_cos();
        let (s3, c3) = (w * (i0 + 3.0)).sin_cos();
        let mut s_v = _mm256_set_pd(s3, s2, s1, s0);
        let mut c_v = _mm256_set_pd(c3, c2, c1, c0);

        let mut i = off;
        while i < block_end {
            // sig = s * (1.0 + 0.6 * c) * scale = [sig0, sig1, sig2, sig3]
            let sig = _mm256_mul_pd(
                _mm256_mul_pd(s_v, _mm256_fmadd_pd(v_06, c_v, v_one)),
                v_scale,
            );
            // Duplicate each lane to stereo pairs:
            // lo = [sig0, sig0, sig2, sig2], hi = [sig1, sig1, sig3, sig3]
            let lo = _mm256_unpacklo_pd(sig, sig);
            let hi = _mm256_unpackhi_pd(sig, sig);
            // Pair 0..1 = [sig0, sig0, sig1, sig1], Pair 2..3 = [sig2, sig2, sig3, sig3]
            let p01 = _mm256_permute2f128_pd(lo, hi, 0x20);
            let p23 = _mm256_permute2f128_pd(lo, hi, 0x31);

            // SAFETY: `i + 4 <= len`, so `dst[i..i+4]` is 8 contiguous `f64`s (64 bytes).
            let ptr = unsafe { dst.as_mut_ptr().add(i).cast::<f64>() };
            // SAFETY: `ptr` and `ptr.add(4)` each point to 4 valid `f64` elements.
            unsafe {
                let cur01 = _mm256_loadu_pd(ptr);
                let cur23 = _mm256_loadu_pd(ptr.add(4));
                _mm256_storeu_pd(ptr, _mm256_add_pd(cur01, p01));
                _mm256_storeu_pd(ptr.add(4), _mm256_add_pd(cur23, p23));
            }

            let nc = _mm256_fmsub_pd(c_v, v_dc4, _mm256_mul_pd(s_v, v_ds4));
            let ns = _mm256_fmadd_pd(s_v, v_dc4, _mm256_mul_pd(c_v, v_ds4));
            c_v = nc;
            s_v = ns;
            i += 4;
        }
        off = block_end;
    }
    if off < len {
        render_sustain_scalar(&mut dst[off..], base_idx + off, w, scale);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn midi_sustain_avx2_matches_scalar_and_reference() {
        let frames = 2048;
        let sr = 48_000.0;
        let freq = 440.0;
        let w = std::f64::consts::TAU * freq / sr;
        let scale = 0.77 * 0.25;
        let mut scalar_buf = vec![[0.0_f64; 2]; frames];
        render_sustain_scalar(&mut scalar_buf, 240, w, scale);

        let mut max_ref_err = 0.0_f64;
        for (i, frame) in scalar_buf.iter().enumerate() {
            let t = (240 + i) as f64 / sr;
            let expected = ((std::f64::consts::TAU * freq * t).sin()
                + 0.3 * (std::f64::consts::TAU * 2.0 * freq * t).sin())
                * scale;
            max_ref_err = max_ref_err.max((frame[0] - expected).abs());
            assert_eq!(frame[0].to_bits(), frame[1].to_bits());
        }
        assert!(max_ref_err < 1e-12, "scalar err={max_ref_err}");

        #[cfg(target_arch = "x86_64")]
        if std::arch::is_x86_feature_detected!("avx2") && std::arch::is_x86_feature_detected!("fma")
        {
            let mut avx2_buf = vec![[0.0_f64; 2]; frames];
            // SAFETY: Runtime check confirmed AVX2+FMA.
            unsafe {
                render_sustain_avx2(&mut avx2_buf, 240, w, scale);
            }
            let mut max_diff = 0.0_f64;
            for (a, b) in avx2_buf.iter().zip(scalar_buf.iter()) {
                max_diff = max_diff.max((a[0] - b[0]).abs()).max((a[1] - b[1]).abs());
            }
            assert!(max_diff < 1e-12, "avx2 vs scalar diff={max_diff}");
        }
    }
}
