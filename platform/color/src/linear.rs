//! Transfer functions (sRGB IEC 61966-2-1, Rec.709, pure gamma) and linear-light alpha compositing.
//!
//! Alpha is ALWAYS linear (never gamma-encoded or decoded).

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

/// Quantizes linear `[0, 1]` channel to sRGB 8-bit display code `[0..=255]`.
#[inline]
#[must_use]
pub fn linear_to_srgb_u8(c: f32) -> u8 {
    let encoded = linear_to_srgb_f64(f64::from(c).clamp(0.0, 1.0));
    (encoded * 255.0).round().clamp(0.0, 255.0) as u8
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
pub fn composite_srgb_over_linear_pipeline(
    fg_srgb: [f32; 4],
    bg_srgb: [f32; 4],
) -> [f32; 4] {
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
