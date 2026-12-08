//! Linear light, the sRGB transfer, and Khronos PBR Neutral tone mapping.
//!
//! The Lambert path in `raster` never calls this module: it multiplies 8-bit channels and writes them
//! back. Physically based shading does its maths in linear light and encodes to sRGB only at the end.

/// IEC 61966-2-1 sRGB electro-optical transfer. `c` is a display value in 0..=1.
pub fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// The inverse transfer. `c` is linear light.
pub fn linear_to_srgb(c: f32) -> f32 {
    if c <= 0.0031308 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

/// Linear light to an 8-bit sRGB channel, rounded.
pub fn linear_to_srgb_u8(c: f32) -> u8 {
    let s = linear_to_srgb(c.clamp(0.0, 1.0)).clamp(0.0, 1.0);
    (s * 255.0 + 0.5).floor().clamp(0.0, 255.0) as u8
}

/// One sRGB byte decoded to linear light.
pub fn srgb_u8_to_linear(b: u8) -> f32 {
    srgb_to_linear(b as f32 / 255.0)
}

/// Khronos PBR Neutral, the curve shipped with the glTF Sample Renderer (`toneMap_KhronosPbrNeutral`).
/// Input and output are linear Rec.709. Values below the compression start are only shifted; brighter
/// values are compressed toward 1 and slightly desaturated. Negative and non-finite channels become 0.
pub fn tonemap_khronos(color: [f32; 3]) -> [f32; 3] {
    let mut color = [
        finite_nonneg(color[0]),
        finite_nonneg(color[1]),
        finite_nonneg(color[2]),
    ];
    const START: f32 = 0.8 - 0.04;
    const DESAT: f32 = 0.15;
    let x = color[0].min(color[1]).min(color[2]);
    let offset = if x < 0.08 { x - 6.25 * x * x } else { 0.04 };
    color[0] -= offset;
    color[1] -= offset;
    color[2] -= offset;
    let peak = color[0].max(color[1]).max(color[2]);
    if peak < START {
        return color;
    }
    let d = 1.0 - START;
    let new_peak = 1.0 - d * d / (peak + d - START);
    let scale = new_peak / peak;
    color[0] *= scale;
    color[1] *= scale;
    color[2] *= scale;
    let g = 1.0 - 1.0 / (DESAT * (peak - new_peak) + 1.0);
    [
        color[0] * (1.0 - g) + new_peak * g,
        color[1] * (1.0 - g) + new_peak * g,
        color[2] * (1.0 - g) + new_peak * g,
    ]
}

fn finite_nonneg(c: f32) -> f32 {
    if c.is_finite() && c > 0.0 {
        c
    } else {
        0.0
    }
}

/// Tone-map linear light and encode it as `0x00RRGGBB`.
pub fn encode_srgb(linear: [f32; 3], exposure: f32) -> u32 {
    let mapped = tonemap_khronos([
        linear[0] * exposure,
        linear[1] * exposure,
        linear[2] * exposure,
    ]);
    encode_display(mapped)
}

/// Which curve `resolve_display` applies after exposure. All three take scene-referred linear light
/// and return display-referred linear light in about 0..=1. None of them is a captured HDR image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToneMap {
    /// Khronos PBR Neutral. `encode_srgb` uses this curve, so an HDR pixel resolved with it matches
    /// `Renderer::render_pbr` for the same radiance and exposure.
    KhronosNeutral,
    /// Per-channel Reinhard, `c / (1 + c)`. This is the simple channel curve, not the
    /// luminance-preserving photographic operator from Reinhard et al. 2002.
    Reinhard,
    /// The Narkowicz 2016 fit of an ACES filmic curve (a rational polynomial). This is not the
    /// Academy Color Encoding System reference implementation.
    AcesFitted,
}

/// Per-channel Reinhard. Non-finite and negative channels become 0. A huge finite channel approaches 1.
pub fn tonemap_reinhard(color: [f32; 3]) -> [f32; 3] {
    [
        reinhard_channel(color[0]),
        reinhard_channel(color[1]),
        reinhard_channel(color[2]),
    ]
}

/// Narkowicz's fitted ACES curve, applied per channel and clamped to 0..=1.
pub fn tonemap_aces_fitted(color: [f32; 3]) -> [f32; 3] {
    [
        aces_channel(color[0]),
        aces_channel(color[1]),
        aces_channel(color[2]),
    ]
}

/// Exposure, then `op`, then the sRGB transfer. `KhronosNeutral` is `encode_srgb`.
pub fn encode_exposed(linear: [f32; 3], exposure: f32, op: ToneMap) -> u32 {
    match op {
        ToneMap::KhronosNeutral => encode_srgb(linear, exposure),
        ToneMap::Reinhard => encode_display(tonemap_reinhard(scale3(linear, exposure))),
        ToneMap::AcesFitted => encode_display(tonemap_aces_fitted(scale3(linear, exposure))),
    }
}

fn encode_display(mapped: [f32; 3]) -> u32 {
    let r = linear_to_srgb_u8(mapped[0]) as u32;
    let g = linear_to_srgb_u8(mapped[1]) as u32;
    let b = linear_to_srgb_u8(mapped[2]) as u32;
    r << 16 | g << 8 | b
}

fn scale3(c: [f32; 3], s: f32) -> [f32; 3] {
    [c[0] * s, c[1] * s, c[2] * s]
}

fn reinhard_channel(c: f32) -> f32 {
    let c = finite_nonneg(c);
    c / (1.0 + c)
}

fn aces_channel(c: f32) -> f32 {
    // Krzysztof Narkowicz, "ACES Filmic Tone Mapping Curve", 2016.
    // The coefficients are the published fit: (x(ax+b))/(x(cx+d)+e).
    let x = finite_nonneg(c);
    const A: f32 = 2.51;
    const B: f32 = 0.03;
    const C: f32 = 2.43;
    const D: f32 = 0.59;
    const E: f32 = 0.14;
    let y = (x * (A * x + B)) / (x * (C * x + D) + E);
    y.clamp(0.0, 1.0)
}
