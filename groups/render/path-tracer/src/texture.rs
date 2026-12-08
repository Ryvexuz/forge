//! 2D texture decoding (1/3/4-channel sRGB & linear), bilinear/trilinear mip sampling,
//! and tangent-space normal-map perturbation.

use std::fmt;

use crate::math::{Vec3, onb_frisvad};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WrapMode {
    ClampToEdge,
    Repeat,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextureError {
    InvalidDimensions,
    InvalidChannelCount(u8),
    BufferSizeMismatch { expected: usize, actual: usize },
}

impl fmt::Display for TextureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidDimensions => write!(f, "texture width and height must be > 0"),
            Self::InvalidChannelCount(c) => write!(f, "unsupported channel count {c} (expected 1, 3, or 4)"),
            Self::BufferSizeMismatch { expected, actual } => {
                write!(f, "texture buffer size {actual} != expected {expected}")
            }
        }
    }
}

impl std::error::Error for TextureError {}

/// Exact IEC 61966-2-1 sRGB EOTF (`[0, 1]` -> linear `[0, 1]`).
#[inline]
#[must_use]
pub fn srgb_to_linear_f64(c: f64) -> f64 {
    let x = c.clamp(0.0, 1.0);
    if x <= 0.04045 {
        x / 12.92
    } else {
        ((x + 0.055) / 1.055).powf(2.4)
    }
}

/// Exact IEC 61966-2-1 sRGB OETF (linear `[0, 1]` -> sRGB `[0, 1]`).
#[inline]
#[must_use]
pub fn linear_to_srgb_f64(c: f64) -> f64 {
    let x = c.clamp(0.0, 1.0);
    if x <= 0.003_130_8 {
        x * 12.92
    } else {
        1.055 * x.powf(1.0 / 2.4) - 0.055
    }
}

/// Generates a 256-entry lookup table for fast 8-bit sRGB -> linear `f32` decoding.
fn srgb_lut() -> &'static [f32; 256] {
    static LUT: std::sync::OnceLock<[f32; 256]> = std::sync::OnceLock::new();
    LUT.get_or_init(|| {
        let mut table = [0.0_f32; 256];
        for (i, slot) in table.iter_mut().enumerate() {
            *slot = srgb_to_linear_f64((i as f64) / 255.0) as f32;
        }
        table
    })
}

#[inline]
#[must_use]
pub fn decode_u8_channel(byte: u8, is_srgb: bool) -> f32 {
    if is_srgb {
        srgb_lut()[byte as usize]
    } else {
        f32::from(byte) * (1.0 / 255.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextureMip {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

/// Compact 8-bit-backed 2D texture supporting 1/3/4 channels, linear/sRGB decoding,
/// bilinear filtering, optional mipmaps (trilinear), and tangent-space normal mapping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Texture2D {
    pub width: u32,
    pub height: u32,
    pub channels: u8,
    pub is_srgb: bool,
    pub default_wrap: WrapMode,
    pub data: Vec<u8>,
    pub mips: Vec<TextureMip>,
}

impl Texture2D {
    pub fn from_raw(
        width: u32,
        height: u32,
        channels: u8,
        is_srgb: bool,
        data: Vec<u8>,
    ) -> Result<Self, TextureError> {
        if width == 0 || height == 0 {
            return Err(TextureError::InvalidDimensions);
        }
        if !matches!(channels, 1 | 3 | 4) {
            return Err(TextureError::InvalidChannelCount(channels));
        }
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(usize::from(channels)))
            .ok_or(TextureError::InvalidDimensions)?;
        if data.len() != expected {
            return Err(TextureError::BufferSizeMismatch {
                expected,
                actual: data.len(),
            });
        }
        Ok(Self {
            width,
            height,
            channels,
            is_srgb,
            default_wrap: WrapMode::ClampToEdge,
            data,
            mips: Vec::new(),
        })
    }

    #[must_use]
    pub fn with_wrap(mut self, wrap: WrapMode) -> Self {
        self.default_wrap = wrap;
        self
    }

    /// Generates a full box-filtered mip chain in linear light (alpha remains strictly linear).
    #[must_use]
    pub fn with_mipmaps(mut self) -> Self {
        self.mips.clear();
        let ch = usize::from(self.channels);
        let mut prev_w = self.width;
        let mut prev_h = self.height;
        let mut prev_data = &self.data;

        while prev_w > 1 || prev_h > 1 {
            let next_w = (prev_w / 2).max(1);
            let next_h = (prev_h / 2).max(1);
            let mut next_data = vec![0_u8; (next_w as usize) * (next_h as usize) * ch];

            for y in 0..next_h {
                let sy0 = (y * 2).min(prev_h - 1);
                let sy1 = (y * 2 + 1).min(prev_h - 1);
                for x in 0..next_w {
                    let sx0 = (x * 2).min(prev_w - 1);
                    let sx1 = (x * 2 + 1).min(prev_w - 1);
                    let dst_base = ((y * next_w + x) as usize) * ch;
                    let coords = [(sx0, sy0), (sx1, sy0), (sx0, sy1), (sx1, sy1)];

                    for c in 0..ch {
                        let is_srgb_ch = self.is_srgb && c < 3;
                        let mut sum = 0.0_f64;
                        for &(sx, sy) in &coords {
                            let sidx = ((sy * prev_w + sx) as usize) * ch + c;
                            sum += f64::from(decode_u8_channel(prev_data[sidx], is_srgb_ch));
                        }
                        let avg = (sum * 0.25).clamp(0.0, 1.0);
                        let encoded = if is_srgb_ch {
                            linear_to_srgb_f64(avg)
                        } else {
                            avg
                        };
                        next_data[dst_base + c] = (encoded * 255.0).round().clamp(0.0, 255.0) as u8;
                    }
                }
            }

            self.mips.push(TextureMip {
                width: next_w,
                height: next_h,
                data: next_data,
            });
            let last = self.mips.last().expect("pushed mip");
            prev_w = last.width;
            prev_h = last.height;
            prev_data = &last.data;
        }
        self
    }

    #[must_use]
    pub fn mip_count(&self) -> usize {
        1 + self.mips.len()
    }

    #[must_use]
    pub fn memory_bytes(&self) -> usize {
        self.data.len() + self.mips.iter().map(|m| m.data.len()).sum::<usize>()
    }

    #[inline]
    fn level_slice(&self, level: usize) -> (u32, u32, &[u8]) {
        if level == 0 || self.mips.is_empty() {
            (self.width, self.height, &self.data)
        } else {
            let idx = (level - 1).min(self.mips.len() - 1);
            let m = &self.mips[idx];
            (m.width, m.height, &m.data)
        }
    }

    #[inline]
    fn fetch_texel(&self, level_data: &[u8], w: u32, x: u32, y: u32) -> [f32; 4] {
        let ch = usize::from(self.channels);
        let base = ((y * w + x) as usize) * ch;
        match self.channels {
            1 => {
                let v = decode_u8_channel(level_data[base], self.is_srgb);
                [v, v, v, 1.0]
            }
            3 => [
                decode_u8_channel(level_data[base], self.is_srgb),
                decode_u8_channel(level_data[base + 1], self.is_srgb),
                decode_u8_channel(level_data[base + 2], self.is_srgb),
                1.0,
            ],
            4 => [
                decode_u8_channel(level_data[base], self.is_srgb),
                decode_u8_channel(level_data[base + 1], self.is_srgb),
                decode_u8_channel(level_data[base + 2], self.is_srgb),
                decode_u8_channel(level_data[base + 3], false), // alpha is always linear
            ],
            _ => [0.0, 0.0, 0.0, 1.0],
        }
    }

    #[inline]
    fn wrap_coord(i: i64, size: u32, wrap: WrapMode) -> u32 {
        let s = i64::from(size);
        match wrap {
            WrapMode::ClampToEdge => i.clamp(0, s - 1) as u32,
            WrapMode::Repeat => i.rem_euclid(s) as u32,
        }
    }

    #[inline]
    fn wrap_uv(t: f32, wrap: WrapMode) -> f32 {
        let v = if t.is_finite() { t } else { 0.0 };
        match wrap {
            WrapMode::ClampToEdge => v.clamp(0.0, 1.0),
            WrapMode::Repeat => v.rem_euclid(1.0),
        }
    }

    #[must_use]
    pub fn sample_nearest(&self, u: f32, v: f32, wrap: WrapMode) -> [f32; 4] {
        let uu = Self::wrap_uv(u, wrap);
        let vv = Self::wrap_uv(v, wrap);
        let x = ((uu * (self.width as f32)).floor() as i64).clamp(0, i64::from(self.width) - 1) as u32;
        let y = ((vv * (self.height as f32)).floor() as i64).clamp(0, i64::from(self.height) - 1) as u32;
        self.fetch_texel(&self.data, self.width, x, y)
    }

    #[must_use]
    fn sample_bilinear_level(&self, level: usize, u: f32, v: f32, wrap: WrapMode) -> [f32; 4] {
        let (w, h, data) = self.level_slice(level);
        let uu = Self::wrap_uv(u, wrap);
        let vv = Self::wrap_uv(v, wrap);

        let fx = uu * (w as f32) - 0.5;
        let fy = vv * (h as f32) - 0.5;
        let ix0 = fx.floor() as i64;
        let iy0 = fy.floor() as i64;
        let tx = fx - (ix0 as f32);
        let ty = fy - (iy0 as f32);

        let x0 = Self::wrap_coord(ix0, w, wrap);
        let x1 = Self::wrap_coord(ix0 + 1, w, wrap);
        let y0 = Self::wrap_coord(iy0, h, wrap);
        let y1 = Self::wrap_coord(iy0 + 1, h, wrap);

        let c00 = self.fetch_texel(data, w, x0, y0);
        let c10 = self.fetch_texel(data, w, x1, y0);
        let c01 = self.fetch_texel(data, w, x0, y1);
        let c11 = self.fetch_texel(data, w, x1, y1);

        let mut out = [0.0_f32; 4];
        for i in 0..4 {
            let a = c00[i] + (c10[i] - c00[i]) * tx;
            let b = c01[i] + (c11[i] - c01[i]) * tx;
            out[i] = a + (b - a) * ty;
        }
        out
    }

    #[must_use]
    pub fn sample_bilinear(&self, u: f32, v: f32, wrap: WrapMode) -> [f32; 4] {
        self.sample_bilinear_level(0, u, v, wrap)
    }

    #[must_use]
    pub fn sample_trilinear(&self, u: f32, v: f32, lod: f32, wrap: WrapMode) -> [f32; 4] {
        if self.mips.is_empty() || !lod.is_finite() || lod <= 0.0 {
            return self.sample_bilinear_level(0, u, v, wrap);
        }
        let max_lvl = self.mips.len() as f32;
        let clamped = lod.clamp(0.0, max_lvl);
        let l0 = clamped.floor() as usize;
        let l1 = (l0 + 1).min(self.mips.len());
        let frac = clamped - (l0 as f32);
        if l0 == l1 || frac <= 1e-6 {
            return self.sample_bilinear_level(l0, u, v, wrap);
        }
        let a = self.sample_bilinear_level(l0, u, v, wrap);
        let b = self.sample_bilinear_level(l1, u, v, wrap);
        [
            a[0] + (b[0] - a[0]) * frac,
            a[1] + (b[1] - a[1]) * frac,
            a[2] + (b[2] - a[2]) * frac,
            a[3] + (b[3] - a[3]) * frac,
        ]
    }

    #[inline]
    #[must_use]
    pub fn sample_rgb_f64(&self, u: f32, v: f32) -> Vec3 {
        let s = self.sample_bilinear(u, v, self.default_wrap);
        Vec3::new(f64::from(s[0]), f64::from(s[1]), f64::from(s[2]))
    }

    #[inline]
    #[must_use]
    pub fn sample_scalar(&self, u: f32, v: f32) -> f32 {
        self.sample_bilinear(u, v, self.default_wrap)[0]
    }

    #[inline]
    #[must_use]
    pub fn sample_alpha(&self, u: f32, v: f32) -> f32 {
        let s = self.sample_bilinear(u, v, self.default_wrap);
        if self.channels == 4 {
            s[3]
        } else if self.channels == 1 {
            s[0]
        } else {
            1.0
        }
    }
}

/// Decodes an unsigned `[0..1]` normal-map texel into a unit tangent-space vector `[-1..1]`.
#[inline]
#[must_use]
pub fn decode_tangent_normal(texel: [f32; 4]) -> [f32; 3] {
    let x = 2.0 * texel[0] - 1.0;
    let y = 2.0 * texel[1] - 1.0;
    let z = 2.0 * texel[2] - 1.0;
    let len_sq = x * x + y * y + z * z;
    if !len_sq.is_finite() || len_sq <= 1e-12 {
        return [0.0, 0.0, 1.0];
    }
    let inv = 1.0 / len_sq.sqrt();
    [x * inv, y * inv, z * inv]
}

/// Builds an orthonormal right-handed/handedness-aware tangent frame `(T, B, N)` from
/// a unit shading normal `normal` and a vertex `tangent = [tx, ty, tz, w]`.
#[must_use]
pub fn build_orthonormal_tangent_frame(normal: Vec3, tangent: [f32; 4]) -> (Vec3, Vec3, Vec3) {
    let n = normal.normalize_checked().unwrap_or(Vec3::new(0.0, 1.0, 0.0));
    let raw_t = Vec3::new(f64::from(tangent[0]), f64::from(tangent[1]), f64::from(tangent[2]));
    let ortho_t = if raw_t.is_finite() {
        (raw_t - n * n.dot(raw_t)).normalize_checked()
    } else {
        None
    };
    match ortho_t {
        Some(t) => {
            let sign = if tangent[3] < 0.0 { -1.0 } else { 1.0 };
            let b = n.cross(t) * sign;
            (t, b, n)
        }
        None => {
            let (t, b) = onb_frisvad(n);
            (t, b, n)
        }
    }
}

/// Perturbs `shading_normal` using a decoded tangent-space normal `map_normal` and `tangent`
/// `[tx, ty, tz, handedness]`, blended by `strength in [0, inf)` (typically `1.0`).
#[must_use]
pub fn perturb_normal_tangent_space(
    shading_normal: Vec3,
    tangent: [f32; 4],
    map_normal: [f32; 3],
    strength: f64,
) -> Vec3 {
    let (t, b, n) = build_orthonormal_tangent_frame(shading_normal, tangent);
    let s = if strength.is_finite() { strength.max(0.0) } else { 1.0 };
    let mx = f64::from(map_normal[0]) * s;
    let my = f64::from(map_normal[1]) * s;
    let mz = f64::from(map_normal[2]).max(1e-4);
    let world = (t * mx + b * my + n * mz).normalize_checked().unwrap_or(n);
    if world.dot(n) < 0.0 {
        n
    } else {
        world
    }
}
