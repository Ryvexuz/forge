//! Transfer functions (sRGB IEC 61966-2-1, Rec.709, pure gamma) and linear-light alpha compositing.
//!
//! Alpha is ALWAYS linear (never gamma-encoded or decoded).

use std::sync::OnceLock;

/// Exact IEC 61966-2-1 sRGB EOTF (display-referred `[0, 1]` -> linear light `[0, 1]`).
#[inline]
#[must_use]
pub fn srgb_to_linear_f64(c: f64) -> f64 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// Exact IEC 61966-2-1 sRGB OETF (linear light `[0, 1]` -> display-referred `[0, 1]`).
#[inline]
#[must_use]
pub fn linear_to_srgb_f64(c: f64) -> f64 {
    if c <= 0.0031308 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

#[inline]
#[must_use]
pub fn srgb_to_linear_f32(c: f32) -> f32 {
    srgb_to_linear_f64(f64::from(c)) as f32
}

#[inline]
#[must_use]
pub fn linear_to_srgb_f32(c: f32) -> f32 {
    linear_to_srgb_f64(f64::from(c)) as f32
}

const SRGB_LUT_BASE_EXP: u32 = 114;
const SRGB_LUT_BASE_BUCKET: usize = (SRGB_LUT_BASE_EXP as usize) << 7;
const SRGB_LUT_BUCKETS: usize = 13 << 7; // exponents 114..=126, 7 mantissa bits each

struct LinearToSrgbU8Lut {
    thresh: [f32; 255],
    bucket: [u8; SRGB_LUT_BUCKETS],
}

#[inline]
fn linear_to_srgb_u8_reference(c: f32) -> u8 {
    let encoded = linear_to_srgb_f64(f64::from(c).clamp(0.0, 1.0));
    (encoded * 255.0).round().clamp(0.0, 255.0) as u8
}

fn build_linear_to_srgb_u8_lut() -> LinearToSrgbU8Lut {
    // Because linear_to_srgb_f64 is strictly increasing on [0, 1], each transition k -> k+1
    // occurs at a unique smallest f32 bit pattern in 0..=1.0_f32.to_bits().
    let mut thresh = [0.0_f32; 255];
    let one_bits = 1.0_f32.to_bits();
    let mut lo_start = 0_u32;
    for (k, slot) in thresh.iter_mut().enumerate() {
        let target = (k + 1) as u8;
        let mut lo = lo_start;
        let mut hi = one_bits;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if linear_to_srgb_u8_reference(f32::from_bits(mid)) >= target {
                hi = mid;
            } else {
                lo = mid + 1;
            }
        }
        *slot = f32::from_bits(lo);
        lo_start = lo;
    }

    let mut bucket = [0_u8; SRGB_LUT_BUCKETS];
    for (i, slot) in bucket.iter_mut().enumerate() {
        let lo_bits = ((SRGB_LUT_BASE_BUCKET + i) as u32) << 16;
        *slot = linear_to_srgb_u8_reference(f32::from_bits(lo_bits));
    }
    LinearToSrgbU8Lut { thresh, bucket }
}

#[inline]
fn linear_to_srgb_u8_lut() -> &'static LinearToSrgbU8Lut {
    static LUT: OnceLock<LinearToSrgbU8Lut> = OnceLock::new();
    LUT.get_or_init(build_linear_to_srgb_u8_lut)
}

/// Exact 256-entry lookup table mapping sRGB `u8` codes `0..=255` to linear `f32`,
/// bit-for-bit identical to `srgb_to_linear_f32(f32::from(v) / 255.0)`.
#[inline]
#[must_use]
pub fn srgb_u8_to_linear_f32_table() -> &'static [f32; 256] {
    static TABLE: OnceLock<[f32; 256]> = OnceLock::new();
    TABLE.get_or_init(|| std::array::from_fn(|i| srgb_to_linear_f32((i as f32) / 255.0)))
}

/// Exact sRGB `u8` to linear `f32` decode, bit-for-bit identical to
/// `srgb_to_linear_f32(f32::from(v) / 255.0)`.
#[inline]
#[must_use]
pub fn srgb_u8_to_linear_f32(v: u8) -> f32 {
    srgb_u8_to_linear_f32_table()[usize::from(v)]
}

/// Quantizes linear `[0, 1]` channel to sRGB 8-bit display code `[0..=255]`.
///
/// Uses an exact 2.7 KB threshold + exponent/mantissa bucket table that produces
/// bit-for-bit identical bytes to the `f64::powf` reference for every `f32` value.
#[inline]
#[must_use]
pub fn linear_to_srgb_u8(c: f32) -> u8 {
    let lut = linear_to_srgb_u8_lut();
    if c < lut.thresh[0] || c.is_nan() {
        return 0;
    }
    if c >= lut.thresh[254] {
        return 255;
    }
    let idx = ((c.to_bits() >> 16) as usize) - SRGB_LUT_BASE_BUCKET;
    let k = lut.bucket[idx];
    k + u8::from(c >= lut.thresh[usize::from(k)])
}

/// ITU-R BT.709 / Rec.709 transfer (OETF inverse / EOTF).
#[inline]
#[must_use]
pub fn rec709_to_linear_f64(v: f64) -> f64 {
    if v < 0.081 {
        v / 4.5
    } else {
        ((v + 0.099) / 1.099).powf(1.0 / 0.45)
    }
}

#[inline]
#[must_use]
pub fn linear_to_rec709_f64(l: f64) -> f64 {
    if l < 0.018 {
        l * 4.5
    } else {
        1.099 * l.powf(0.45) - 0.099
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlphaMode {
    Straight,
    Premultiplied,
}

/// Linear-light Porter-Duff SourceOver over linear RGB + linear alpha (`fg` over `bg`).
/// Both `fg` and `bg` are supplied in scene/linear light; alpha stays strictly linear.
#[inline]
#[must_use]
pub fn compose_over_linear(
    fg: [f32; 4],
    fg_mode: AlphaMode,
    bg: [f32; 4],
    bg_mode: AlphaMode,
) -> [f32; 4] {
    let (fr, fg_c, fb, fa) = match fg_mode {
        AlphaMode::Straight => (fg[0] * fg[3], fg[1] * fg[3], fg[2] * fg[3], fg[3]),
        AlphaMode::Premultiplied => (fg[0], fg[1], fg[2], fg[3]),
    };
    let (br, bg_c, bb, ba) = match bg_mode {
        AlphaMode::Straight => (bg[0] * bg[3], bg[1] * bg[3], bg[2] * bg[3], bg[3]),
        AlphaMode::Premultiplied => (bg[0], bg[1], bg[2], bg[3]),
    };
    let inv_fa = 1.0 - fa;
    let out_r = fr + br * inv_fa;
    let out_g = fg_c + bg_c * inv_fa;
    let out_b = fb + bb * inv_fa;
    let out_a = fa + ba * inv_fa;
    [out_r, out_g, out_b, out_a]
}

/// Full linear-light pipeline: decodes sRGB-encoded straight/premultiplied RGBA to linear,
/// composites `fg` over `bg` in linear light, and encodes RGB back to sRGB ONCE (leaving alpha linear).
#[must_use]
pub fn composite_srgb_over_linear_pipeline(fg_srgb: [f32; 4], bg_srgb: [f32; 4]) -> [f32; 4] {
    let fg_lin = [
        srgb_to_linear_f32(fg_srgb[0]),
        srgb_to_linear_f32(fg_srgb[1]),
        srgb_to_linear_f32(fg_srgb[2]),
        fg_srgb[3],
    ];
    let bg_lin = [
        srgb_to_linear_f32(bg_srgb[0]),
        srgb_to_linear_f32(bg_srgb[1]),
        srgb_to_linear_f32(bg_srgb[2]),
        bg_srgb[3],
    ];
    let out_prem = compose_over_linear(fg_lin, AlphaMode::Straight, bg_lin, AlphaMode::Straight);
    if out_prem[3] <= 0.0 {
        return [0.0, 0.0, 0.0, 0.0];
    }
    let inv_a = 1.0 / out_prem[3];
    [
        linear_to_srgb_f32(out_prem[0] * inv_a),
        linear_to_srgb_f32(out_prem[1] * inv_a),
        linear_to_srgb_f32(out_prem[2] * inv_a),
        out_prem[3],
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linear_to_srgb_u8_matches_reference_across_entire_f32_domain() {
        let lut = linear_to_srgb_u8_lut();
        // Verify special / out-of-range f32 values.
        for c in [
            f32::NAN,
            f32::NEG_INFINITY,
            f32::INFINITY,
            -1.0,
            -0.0,
            0.0,
            f32::from_bits(1),
            f32::MIN_POSITIVE,
            1.0,
            1.0_f32.next_up(),
            2.0,
            1e30,
        ] {
            assert_eq!(
                linear_to_srgb_u8(c),
                linear_to_srgb_u8_reference(c),
                "special f32 mismatch for {c:?}"
            );
        }

        // Verify every threshold boundary (t and t.next_down()) plus every bucket's
        // first and last f32. Because both the reference and the LUT are monotone
        // non-decreasing on [0, 1], this proves bit-exactness for all 2^32 f32 inputs.
        for (k, &t) in lut.thresh.iter().enumerate() {
            let below = t.next_down();
            assert_eq!(linear_to_srgb_u8_reference(below), k as u8);
            assert_eq!(linear_to_srgb_u8(below), k as u8, "below thresh[{k}]");
            assert_eq!(linear_to_srgb_u8_reference(t), (k + 1) as u8);
            assert_eq!(linear_to_srgb_u8(t), (k + 1) as u8, "at thresh[{k}]");
        }
        for i in 0..SRGB_LUT_BUCKETS {
            let lo = f32::from_bits(((SRGB_LUT_BASE_BUCKET + i) as u32) << 16);
            let hi = f32::from_bits((((SRGB_LUT_BASE_BUCKET + i + 1) as u32) << 16) - 1);
            let r_lo = linear_to_srgb_u8_reference(lo);
            let r_hi = linear_to_srgb_u8_reference(hi);
            assert!(
                r_hi <= r_lo.saturating_add(1),
                "bucket {i} spans more than 1 code: {r_lo}..{r_hi}"
            );
            assert_eq!(linear_to_srgb_u8(lo), r_lo);
            assert_eq!(linear_to_srgb_u8(hi), r_hi);
        }
    }

    #[test]
    fn srgb_u8_to_linear_f32_matches_reference_all_256() {
        for v in 0..=255_u8 {
            assert_eq!(
                srgb_u8_to_linear_f32(v).to_bits(),
                srgb_to_linear_f32(f32::from(v) / 255.0).to_bits(),
                "mismatch at u8={v}"
            );
        }
    }
}
