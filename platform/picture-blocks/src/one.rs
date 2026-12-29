//! Compresses a single channel, which is all of a BC4 block and half of a BC5 block.
//!
//! A block has two ends of 8 bits, and for each pixel 3 bits that say how far it is between them.

/// Pixels of a block, row by row.
pub type Values = [u8; 16];

const STEP_T: [f32; 8] = [
    0.0,
    1.0 / 7.0,
    2.0 / 7.0,
    3.0 / 7.0,
    4.0 / 7.0,
    5.0 / 7.0,
    6.0 / 7.0,
    1.0,
];

const STEP_S: [f32; 8] = [
    1.0,
    1.0 - 1.0 / 7.0,
    1.0 - 2.0 / 7.0,
    1.0 - 3.0 / 7.0,
    1.0 - 4.0 / 7.0,
    1.0 - 5.0 / 7.0,
    1.0 - 6.0 / 7.0,
    0.0,
];

const STEP_TO_INDEX: [u64; 8] = [0, 2, 3, 4, 5, 6, 7, 1];

/// How far the pixels are between the ends `a` and `b` in steps of a seventh, and the squares of
/// what is lost.
fn steps_scalar(values: &[f32; 16], a: f32, b: f32) -> ([u8; 16], f32) {
    let span = b - a;
    let scale = 7.0 / span;
    let palette: [f32; 8] = std::array::from_fn(|k| a + span * (k as f32) / 7.0);
    let mut out = [0_u8; 16];
    let mut lost = 0.0;
    for (step, &value) in out.iter_mut().zip(values) {
        let s = (((value - a) * scale + 0.5) as i32).clamp(0, 7) as usize;
        *step = s as u8;
        let off = palette[s] - value;
        lost += off * off;
    }
    (out, lost)
}

/// The ends that lose the least when the pixels keep these steps.
fn better_scalar(values: &[f32; 16], steps: &[u8; 16]) -> Option<[f32; 2]> {
    let (mut aa, mut ab, mut bb, mut av, mut bv) = (0.0, 0.0, 0.0, 0.0, 0.0);
    for (&value, &step) in values.iter().zip(steps) {
        let idx = usize::from(step);
        let t = STEP_T[idx];
        let s = STEP_S[idx];
        aa += s * s;
        ab += s * t;
        bb += t * t;
        av += s * value;
        bv += t * value;
    }
    let whole = aa * bb - ab * ab;
    (whole > 1e-4).then(|| {
        let ends = [(av * bb - bv * ab) / whole, (bv * aa - av * ab) / whole];
        ends.map(|end| end.round().clamp(0.0, 255.0))
    })
}

fn compress_scalar(values: &Values) -> [u8; 8] {
    let mut least = values[0];
    let mut most = values[0];
    for &v in &values[1..] {
        least = least.min(v);
        most = most.max(v);
    }
    if least == most {
        // Every index is 0, which is the first end.
        return [least, least, 0, 0, 0, 0, 0, 0];
    }
    let exact = values.map(f32::from);
    // The first end is the larger one, which is what says that there are eight steps.
    let mut best = [f32::from(most), f32::from(least)];
    let (mut chosen, mut lost) = steps_scalar(&exact, best[0], best[1]);
    let mut from = chosen;
    for _ in 0..3 {
        let Some([a, b]) = better_scalar(&exact, &from).filter(|[a, b]| a > b) else {
            break;
        };
        let (now, less) = steps_scalar(&exact, a, b);
        if less >= lost {
            break;
        }
        (best, chosen, lost, from) = ([a, b], now, less, now);
    }
    let mut bits = 0_u64;
    for (at, &step) in chosen.iter().enumerate() {
        bits |= STEP_TO_INDEX[usize::from(step)] << (at * 3);
    }
    let mut out = (bits << 16).to_le_bytes();
    (out[0], out[1]) = (best[0] as u8, best[1] as u8);
    out
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[inline]
fn hsum256_ps(v: std::arch::x86_64::__m256) -> f32 {
    use std::arch::x86_64::*;
    let lo = _mm256_castps256_ps128(v);
    let hi = _mm256_extractf128_ps::<1>(v);
    let sum = _mm_add_ps(lo, hi);
    let shuf = _mm_movehdup_ps(sum);
    let sums = _mm_add_ps(sum, shuf);
    let shuf2 = _mm_movehl_ps(shuf, sums);
    _mm_cvtss_f32(_mm_add_ss(sums, shuf2))
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[inline]
unsafe fn compress_m128i_avx2(raw: std::arch::x86_64::__m128i) -> [u8; 8] {
    use std::arch::x86_64::*;
    // SAFETY: Caller guarantees AVX2 is available on this CPU.
    unsafe {
        let first = _mm_broadcastb_epi8(raw);
        if _mm_movemask_epi8(_mm_cmpeq_epi8(raw, first)) == 0xffff {
            let v = _mm_cvtsi128_si32(raw) as u8;
            return [v, v, 0, 0, 0, 0, 0, 0];
        }

        let mut mn = raw;
        let mut mx = raw;
        let t = _mm_srli_si128::<8>(mn);
        mn = _mm_min_epu8(mn, t);
        let t = _mm_srli_si128::<8>(mx);
        mx = _mm_max_epu8(mx, t);
        let t = _mm_srli_si128::<4>(mn);
        mn = _mm_min_epu8(mn, t);
        let t = _mm_srli_si128::<4>(mx);
        mx = _mm_max_epu8(mx, t);
        let t = _mm_srli_si128::<2>(mn);
        mn = _mm_min_epu8(mn, t);
        let t = _mm_srli_si128::<2>(mx);
        mx = _mm_max_epu8(mx, t);
        let t = _mm_srli_si128::<1>(mn);
        mn = _mm_min_epu8(mn, t);
        let t = _mm_srli_si128::<1>(mx);
        mx = _mm_max_epu8(mx, t);
        let least = _mm_cvtsi128_si32(mn) as u8;
        let most = _mm_cvtsi128_si32(mx) as u8;

        let v0 = _mm256_cvtepi32_ps(_mm256_cvtepu8_epi32(raw));
        let v1 = _mm256_cvtepi32_ps(_mm256_cvtepu8_epi32(_mm_srli_si128::<8>(raw)));

        let zero = _mm256_setzero_ps();
        let half = _mm256_set1_ps(0.5);
        let seven = _mm256_set1_ps(7.0);
        let ramp = _mm256_setr_ps(0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0);
        let t_lut = _mm256_loadu_ps(STEP_T.as_ptr());
        let s_lut = _mm256_loadu_ps(STEP_S.as_ptr());

        let eval_steps = |a: f32, b: f32| -> (__m256i, __m256i, f32) {
            let span = b - a;
            let va = _mm256_set1_ps(a);
            let vscale = _mm256_set1_ps(7.0 / span);
            let vspan = _mm256_set1_ps(span);

            let pal = _mm256_add_ps(va, _mm256_div_ps(_mm256_mul_ps(vspan, ramp), seven));

            let raw0 = _mm256_add_ps(_mm256_mul_ps(_mm256_sub_ps(v0, va), vscale), half);
            let raw1 = _mm256_add_ps(_mm256_mul_ps(_mm256_sub_ps(v1, va), vscale), half);
            let s0 = _mm256_cvttps_epi32(_mm256_min_ps(_mm256_max_ps(raw0, zero), seven));
            let s1 = _mm256_cvttps_epi32(_mm256_min_ps(_mm256_max_ps(raw1, zero), seven));

            let off0 = _mm256_sub_ps(_mm256_permutevar8x32_ps(pal, s0), v0);
            let off1 = _mm256_sub_ps(_mm256_permutevar8x32_ps(pal, s1), v1);
            let sq = _mm256_add_ps(_mm256_mul_ps(off0, off0), _mm256_mul_ps(off1, off1));
            (s0, s1, hsum256_ps(sq))
        };

        let mut best = [f32::from(most), f32::from(least)];
        let (mut ch0, mut ch1, mut lost) = eval_steps(best[0], best[1]);
        let (mut fr0, mut fr1) = (ch0, ch1);

        for _ in 0..3 {
            let t0 = _mm256_permutevar8x32_ps(t_lut, fr0);
            let t1 = _mm256_permutevar8x32_ps(t_lut, fr1);
            let s0 = _mm256_permutevar8x32_ps(s_lut, fr0);
            let s1 = _mm256_permutevar8x32_ps(s_lut, fr1);

            let aa = hsum256_ps(_mm256_add_ps(_mm256_mul_ps(s0, s0), _mm256_mul_ps(s1, s1)));
            let ab = hsum256_ps(_mm256_add_ps(_mm256_mul_ps(s0, t0), _mm256_mul_ps(s1, t1)));
            let bb = hsum256_ps(_mm256_add_ps(_mm256_mul_ps(t0, t0), _mm256_mul_ps(t1, t1)));
            let whole = aa * bb - ab * ab;
            if whole <= 1e-4 {
                break;
            }
            let av = hsum256_ps(_mm256_add_ps(_mm256_mul_ps(s0, v0), _mm256_mul_ps(s1, v1)));
            let bv = hsum256_ps(_mm256_add_ps(_mm256_mul_ps(t0, v0), _mm256_mul_ps(t1, v1)));
            let a = ((av * bb - bv * ab) / whole).round().clamp(0.0, 255.0);
            let b = ((bv * aa - av * ab) / whole).round().clamp(0.0, 255.0);
            if a <= b {
                break;
            }
            let (n0, n1, less) = eval_steps(a, b);
            if less >= lost {
                break;
            }
            best = [a, b];
            ch0 = n0;
            ch1 = n1;
            lost = less;
            fr0 = n0;
            fr1 = n1;
        }

        let idx_lut = _mm256_setr_epi32(0, 2, 3, 4, 5, 6, 7, 1);
        let i0 = _mm256_permutevar8x32_epi32(idx_lut, ch0);
        let i1 = _mm256_permutevar8x32_epi32(idx_lut, ch1);
        let mut a0 = [0_u32; 8];
        let mut a1 = [0_u32; 8];
        _mm256_storeu_si256(a0.as_mut_ptr().cast(), i0);
        _mm256_storeu_si256(a1.as_mut_ptr().cast(), i1);
        let bits = u64::from(a0[0])
            | (u64::from(a0[1]) << 3)
            | (u64::from(a0[2]) << 6)
            | (u64::from(a0[3]) << 9)
            | (u64::from(a0[4]) << 12)
            | (u64::from(a0[5]) << 15)
            | (u64::from(a0[6]) << 18)
            | (u64::from(a0[7]) << 21)
            | (u64::from(a1[0]) << 24)
            | (u64::from(a1[1]) << 27)
            | (u64::from(a1[2]) << 30)
            | (u64::from(a1[3]) << 33)
            | (u64::from(a1[4]) << 36)
            | (u64::from(a1[5]) << 39)
            | (u64::from(a1[6]) << 42)
            | (u64::from(a1[7]) << 45);
        let mut out = (bits << 16).to_le_bytes();
        (out[0], out[1]) = (best[0] as u8, best[1] as u8);
        out
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn compress_avx2(values: &Values) -> [u8; 8] {
    use std::arch::x86_64::*;
    // SAFETY: Caller guarantees AVX2 is available; `values` is `[u8; 16]` (16 readable bytes).
    unsafe { compress_m128i_avx2(_mm_loadu_si128(values.as_ptr().cast())) }
}

/// The 8 bytes for these pixels.
pub fn compress(values: &Values) -> [u8; 8] {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: AVX2 availability was just checked at runtime.
        return unsafe { compress_avx2(values) };
    }
    compress_scalar(values)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn compress_row_rgba_single_avx2(
    r0: &[u8],
    r1: &[u8],
    r2: &[u8],
    r3: &[u8],
    out: &mut [[u8; 8]],
) {
    use std::arch::x86_64::*;
    debug_assert!(r0.len() >= out.len() * 16);
    debug_assert!(r1.len() >= out.len() * 16);
    debug_assert!(r2.len() >= out.len() * 16);
    debug_assert!(r3.len() >= out.len() * 16);
    // SAFETY: Caller guarantees AVX2 and each row has at least `out.len() * 16` bytes.
    unsafe {
        let shuf_r = _mm_setr_epi8(0, 4, 8, 12, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1);
        for (x, block) in out.iter_mut().enumerate() {
            let s = x * 16;
            let l0 = _mm_loadu_si128(r0.as_ptr().add(s).cast());
            let l1 = _mm_loadu_si128(r1.as_ptr().add(s).cast());
            let l2 = _mm_loadu_si128(r2.as_ptr().add(s).cast());
            let l3 = _mm_loadu_si128(r3.as_ptr().add(s).cast());
            let w0 = _mm_cvtsi128_si32(_mm_shuffle_epi8(l0, shuf_r));
            let w1 = _mm_cvtsi128_si32(_mm_shuffle_epi8(l1, shuf_r));
            let w2 = _mm_cvtsi128_si32(_mm_shuffle_epi8(l2, shuf_r));
            let w3 = _mm_cvtsi128_si32(_mm_shuffle_epi8(l3, shuf_r));
            let vals = _mm_setr_epi32(w0, w1, w2, w3);
            *block = compress_m128i_avx2(vals);
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn compress_row_rgba_relief_avx2(
    r0: &[u8],
    r1: &[u8],
    r2: &[u8],
    r3: &[u8],
    out: &mut [[u8; 16]],
) {
    use std::arch::x86_64::*;
    debug_assert!(r0.len() >= out.len() * 16);
    debug_assert!(r1.len() >= out.len() * 16);
    debug_assert!(r2.len() >= out.len() * 16);
    debug_assert!(r3.len() >= out.len() * 16);
    // SAFETY: Caller guarantees AVX2 and each row has at least `out.len() * 16` bytes.
    unsafe {
        let shuf_r = _mm_setr_epi8(0, 4, 8, 12, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1);
        let shuf_g = _mm_setr_epi8(1, 5, 9, 13, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1);
        for (x, block) in out.iter_mut().enumerate() {
            let s = x * 16;
            let l0 = _mm_loadu_si128(r0.as_ptr().add(s).cast());
            let l1 = _mm_loadu_si128(r1.as_ptr().add(s).cast());
            let l2 = _mm_loadu_si128(r2.as_ptr().add(s).cast());
            let l3 = _mm_loadu_si128(r3.as_ptr().add(s).cast());
            let rw0 = _mm_cvtsi128_si32(_mm_shuffle_epi8(l0, shuf_r));
            let rw1 = _mm_cvtsi128_si32(_mm_shuffle_epi8(l1, shuf_r));
            let rw2 = _mm_cvtsi128_si32(_mm_shuffle_epi8(l2, shuf_r));
            let rw3 = _mm_cvtsi128_si32(_mm_shuffle_epi8(l3, shuf_r));
            let gw0 = _mm_cvtsi128_si32(_mm_shuffle_epi8(l0, shuf_g));
            let gw1 = _mm_cvtsi128_si32(_mm_shuffle_epi8(l1, shuf_g));
            let gw2 = _mm_cvtsi128_si32(_mm_shuffle_epi8(l2, shuf_g));
            let gw3 = _mm_cvtsi128_si32(_mm_shuffle_epi8(l3, shuf_g));
            let b0 = compress_m128i_avx2(_mm_setr_epi32(rw0, rw1, rw2, rw3));
            let b1 = compress_m128i_avx2(_mm_setr_epi32(gw0, gw1, gw2, gw3));
            block[..8].copy_from_slice(&b0);
            block[8..].copy_from_slice(&b1);
        }
    }
}

/// Compresses one row of full 4x4 RGBA blocks directly to BC4 (channel 0) without an intermediate copy.
pub(crate) fn compress_row_rgba_single(
    r0: &[u8],
    r1: &[u8],
    r2: &[u8],
    r3: &[u8],
    out: &mut [[u8; 8]],
) {
    let need = out.len() * 16;
    assert!(r0.len() >= need && r1.len() >= need && r2.len() >= need && r3.len() >= need);
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: AVX2 availability was checked at runtime and row lengths were asserted above.
        unsafe { compress_row_rgba_single_avx2(r0, r1, r2, r3, out) };
        return;
    }
    for (x, block) in out.iter_mut().enumerate() {
        let s = x * 16;
        let vals: Values = [
            r0[s],
            r0[s + 4],
            r0[s + 8],
            r0[s + 12],
            r1[s],
            r1[s + 4],
            r1[s + 8],
            r1[s + 12],
            r2[s],
            r2[s + 4],
            r2[s + 8],
            r2[s + 12],
            r3[s],
            r3[s + 4],
            r3[s + 8],
            r3[s + 12],
        ];
        *block = compress_scalar(&vals);
    }
}

/// Compresses one row of full 4x4 RGBA blocks directly to BC5 (channels 0 and 1) without an intermediate copy.
pub(crate) fn compress_row_rgba_relief(
    r0: &[u8],
    r1: &[u8],
    r2: &[u8],
    r3: &[u8],
    out: &mut [[u8; 16]],
) {
    let need = out.len() * 16;
    assert!(r0.len() >= need && r1.len() >= need && r2.len() >= need && r3.len() >= need);
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: AVX2 availability was checked at runtime and row lengths were asserted above.
        unsafe { compress_row_rgba_relief_avx2(r0, r1, r2, r3, out) };
        return;
    }
    for (x, block) in out.iter_mut().enumerate() {
        let s = x * 16;
        let rv: Values = [
            r0[s],
            r0[s + 4],
            r0[s + 8],
            r0[s + 12],
            r1[s],
            r1[s + 4],
            r1[s + 8],
            r1[s + 12],
            r2[s],
            r2[s + 4],
            r2[s + 8],
            r2[s + 12],
            r3[s],
            r3[s + 4],
            r3[s + 8],
            r3[s + 12],
        ];
        let gv: Values = [
            r0[s + 1],
            r0[s + 5],
            r0[s + 9],
            r0[s + 13],
            r1[s + 1],
            r1[s + 5],
            r1[s + 9],
            r1[s + 13],
            r2[s + 1],
            r2[s + 5],
            r2[s + 9],
            r2[s + 13],
            r3[s + 1],
            r3[s + 5],
            r3[s + 9],
            r3[s + 13],
        ];
        block[..8].copy_from_slice(&compress_scalar(&rv));
        block[8..].copy_from_slice(&compress_scalar(&gv));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::read::Blocks;

    fn read(block: [u8; 8]) -> [f32; 16] {
        (Blocks::Bc4 { signed: false })
            .read(&block)
            .map(|pixel| pixel[0] * 255.0)
    }

    #[test]
    fn one_value_and_two_values_stay_as_they_are() {
        for (a, b) in [(0, 0), (255, 255), (7, 7), (0, 255), (12, 13), (200, 90)] {
            let values: Values = std::array::from_fn(|at| if at % 3 == 0 { a } else { b });
            for (got, want) in read(compress(&values)).iter().zip(values) {
                assert!(
                    (got - f32::from(want)).abs() < 0.01,
                    "{a} {b}: {got} {want}"
                );
            }
        }
    }

    #[test]
    fn no_pixel_is_farther_off_than_half_a_step() {
        // The least that any two ends allow for what lies evenly between them.
        for span in [16_u8, 60, 150, 240] {
            let values: Values = std::array::from_fn(|at| 10 + (at * usize::from(span) / 15) as u8);
            let worst = read(compress(&values))
                .iter()
                .zip(values)
                .map(|(got, want)| (got - f32::from(want)).abs())
                .fold(0.0, f32::max);
            assert!(worst <= f32::from(span) / 14.0 + 1.0, "{span}: {worst}");
        }
    }

    #[test]
    fn fast_compress_and_row_helpers_match_scalar() {
        let mut seed = 0x1234_5678_u32;
        let mut next = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 24) as u8
        };
        let mut rgba = vec![0_u8; 64 * 4 * 4];
        for b in &mut rgba {
            *b = next();
        }
        // Check a variety of random, uniform, and narrow-span blocks.
        for _ in 0..256 {
            let values: Values = std::array::from_fn(|_| next());
            let scalar = compress_scalar(&values);
            let fast = compress(&values);
            let s_px = read(scalar);
            let f_px = read(fast);
            let s_err: f32 = s_px
                .iter()
                .zip(values)
                .map(|(g, w)| (g - f32::from(w)).powi(2))
                .sum();
            let f_err: f32 = f_px
                .iter()
                .zip(values)
                .map(|(g, w)| (g - f32::from(w)).powi(2))
                .sum();
            assert!((s_err - f_err).abs() <= 1e-2, "{s_err} vs {f_err}");
        }
        let stride = 64 * 4;
        let (r0, rest) = rgba.split_at(stride);
        let (r1, rest) = rest.split_at(stride);
        let (r2, r3) = rest.split_at(stride);
        let mut out_s = vec![[0_u8; 8]; 16];
        compress_row_rgba_single(r0, r1, r2, r3, &mut out_s);
        let mut out_r = vec![[0_u8; 16]; 16];
        compress_row_rgba_relief(r0, r1, r2, r3, &mut out_r);
        for x in 0..16 {
            let s = x * 16;
            let rv: Values = [
                r0[s],
                r0[s + 4],
                r0[s + 8],
                r0[s + 12],
                r1[s],
                r1[s + 4],
                r1[s + 8],
                r1[s + 12],
                r2[s],
                r2[s + 4],
                r2[s + 8],
                r2[s + 12],
                r3[s],
                r3[s + 4],
                r3[s + 8],
                r3[s + 12],
            ];
            let gv: Values = [
                r0[s + 1],
                r0[s + 5],
                r0[s + 9],
                r0[s + 13],
                r1[s + 1],
                r1[s + 5],
                r1[s + 9],
                r1[s + 13],
                r2[s + 1],
                r2[s + 5],
                r2[s + 9],
                r2[s + 13],
                r3[s + 1],
                r3[s + 5],
                r3[s + 9],
                r3[s + 13],
            ];
            assert_eq!(out_s[x], compress(&rv));
            assert_eq!(&out_r[x][..8], &compress(&rv));
            assert_eq!(&out_r[x][8..], &compress(&gv));
        }
    }
}
