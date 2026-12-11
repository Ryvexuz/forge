//! Pure-`std` IEEE-754 binary16 (`f16`) encode/decode helpers.

/// Decodes IEEE-754 binary16 (`f16`) bits into IEEE-754 binary32 (`f32`).
#[inline]
#[must_use]
pub fn f16_to_f32(bits: u16) -> f32 {
    let sign = ((bits & 0x8000) as u32) << 16;
    let exp = ((bits >> 10) & 0x1f) as u32;
    let frac = (bits & 0x03ff) as u32;

    if exp == 0 {
        if frac == 0 {
            return f32::from_bits(sign);
        }
        let mut e = 127 - 15 + 1;
        let mut m = frac;
        while (m & 0x0400) == 0 {
            m <<= 1;
            e -= 1;
        }
        m &= 0x03ff;
        return f32::from_bits(sign | (e << 23) | (m << 13));
    }
    if exp == 0x1f {
        let f_bits = if frac == 0 {
            0x7f80_0000
        } else {
            0x7fc0_0000 | (frac << 13)
        };
        return f32::from_bits(sign | f_bits);
    }
    let f_exp = exp + (127 - 15);
    f32::from_bits(sign | (f_exp << 23) | (frac << 13))
}

/// Encodes an `f32` to IEEE-754 binary16 (`f16`) with round-to-nearest-even.
#[inline]
#[must_use]
pub fn f32_to_f16(v: f32) -> u16 {
    let bits = v.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xff) as i32;
    let frac = bits & 0x007f_ffff;

    if exp == 255 {
        return sign | if frac == 0 { 0x7c00 } else { 0x7e00 | ((frac >> 13) as u16).max(1) };
    }
    let new_exp = exp - 127 + 15;
    if new_exp >= 31 {
        return sign | 0x7c00;
    }
    if new_exp <= 0 {
        if new_exp < -10 {
            return sign;
        }
        let mant = (frac | 0x0080_0000) >> (1 - new_exp + 13);
        return sign | (mant as u16);
    }
    let rounded = frac + 0x0000_0fff + ((frac >> 13) & 1);
    if (rounded & 0x0080_0000) != 0 {
        let e = (new_exp + 1) as u16;
        if e >= 31 {
            sign | 0x7c00
        } else {
            sign | (e << 10)
        }
    } else {
        sign | ((new_exp as u16) << 10) | ((rounded >> 13) as u16)
    }
}
