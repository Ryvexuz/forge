//! Minimal f64 3D math, deterministic RNG, orthonormal bases, and linear/sRGB PPM export.

use std::fmt;
use std::ops::{Add, AddAssign, Div, Mul, Neg, Sub};

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Vec3 {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

impl Vec3 {
    pub const ZERO: Self = Self { x: 0.0, y: 0.0, z: 0.0 };
    pub const ONE: Self = Self { x: 1.0, y: 1.0, z: 1.0 };

    #[inline]
    #[must_use]
    pub const fn new(x: f64, y: f64, z: f64) -> Self {
        Self { x, y, z }
    }

    #[inline]
    #[must_use]
    pub const fn splat(v: f64) -> Self {
        Self { x: v, y: v, z: v }
    }

    #[inline]
    #[must_use]
    pub fn dot(self, rhs: Self) -> f64 {
        self.x * rhs.x + self.y * rhs.y + self.z * rhs.z
    }

    #[inline]
    #[must_use]
    pub fn cross(self, rhs: Self) -> Self {
        Self {
            x: self.y * rhs.z - self.z * rhs.y,
            y: self.z * rhs.x - self.x * rhs.z,
            z: self.x * rhs.y - self.y * rhs.x,
        }
    }

    #[inline]
    #[must_use]
    pub fn length_sq(self) -> f64 {
        self.dot(self)
    }

    #[inline]
    #[must_use]
    pub fn length(self) -> f64 {
        self.length_sq().sqrt()
    }

    #[inline]
    #[must_use]
    pub fn normalize_checked(self) -> Option<Self> {
        let len = self.length();
        if !len.is_finite() || len <= 1e-30 {
            None
        } else {
            let inv = 1.0 / len;
            Some(self * inv)
        }
    }

    #[inline]
    #[must_use]
    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite() && self.z.is_finite()
    }

    #[inline]
    #[must_use]
    pub fn min(self, rhs: Self) -> Self {
        Self {
            x: self.x.min(rhs.x),
            y: self.y.min(rhs.y),
            z: self.z.min(rhs.z),
        }
    }

    #[inline]
    #[must_use]
    pub fn max(self, rhs: Self) -> Self {
        Self {
            x: self.x.max(rhs.x),
            y: self.y.max(rhs.y),
            z: self.z.max(rhs.z),
        }
    }

    #[inline]
    #[must_use]
    pub fn lerp(self, rhs: Self, t: f64) -> Self {
        self * (1.0 - t) + rhs * t
    }

    #[inline]
    #[must_use]
    pub fn hadamard(self, rhs: Self) -> Self {
        Self {
            x: self.x * rhs.x,
            y: self.y * rhs.y,
            z: self.z * rhs.z,
        }
    }

    #[inline]
    #[must_use]
    pub fn max_component(self) -> f64 {
        self.x.max(self.y).max(self.z)
    }

    #[inline]
    #[must_use]
    pub fn min_component(self) -> f64 {
        self.x.min(self.y).min(self.z)
    }

    #[inline]
    #[must_use]
    pub fn luminance(self) -> f64 {
        0.2126 * self.x + 0.7152 * self.y + 0.0722 * self.z
    }

    #[inline]
    #[must_use]
    pub fn get(self, axis: usize) -> f64 {
        match axis {
            0 => self.x,
            1 => self.y,
            _ => self.z,
        }
    }
}

impl Add for Vec3 {
    type Output = Self;
    #[inline]
    fn add(self, rhs: Self) -> Self {
        Self::new(self.x + rhs.x, self.y + rhs.y, self.z + rhs.z)
    }
}

impl AddAssign for Vec3 {
    #[inline]
    fn add_assign(&mut self, rhs: Self) {
        self.x += rhs.x;
        self.y += rhs.y;
        self.z += rhs.z;
    }
}

impl Sub for Vec3 {
    type Output = Self;
    #[inline]
    fn sub(self, rhs: Self) -> Self {
        Self::new(self.x - rhs.x, self.y - rhs.y, self.z - rhs.z)
    }
}

impl Mul<f64> for Vec3 {
    type Output = Self;
    #[inline]
    fn mul(self, rhs: f64) -> Self {
        Self::new(self.x * rhs, self.y * rhs, self.z * rhs)
    }
}

impl Div<f64> for Vec3 {
    type Output = Self;
    #[inline]
    fn div(self, rhs: f64) -> Self {
        let inv = 1.0 / rhs;
        Self::new(self.x * inv, self.y * inv, self.z * inv)
    }
}

impl Neg for Vec3 {
    type Output = Self;
    #[inline]
    fn neg(self) -> Self {
        Self::new(-self.x, -self.y, -self.z)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ray {
    pub origin: Vec3,
    pub dir: Vec3,
    pub t_min: f64,
    pub t_max: f64,
}

impl Ray {
    pub fn new(origin: Vec3, dir: Vec3, t_min: f64, t_max: f64) -> Option<Self> {
        if !origin.is_finite() || !dir.is_finite() || !t_min.is_finite() || !t_max.is_finite() {
            return None;
        }
        if t_min < 0.0 || t_max < t_min {
            return None;
        }
        let unit = dir.normalize_checked()?;
        Some(Self {
            origin,
            dir: unit,
            t_min,
            t_max,
        })
    }

    #[inline]
    #[must_use]
    pub fn at(&self, t: f64) -> Vec3 {
        self.origin + self.dir * t
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Aabb {
    pub min: Vec3,
    pub max: Vec3,
}

impl Aabb {
    pub const EMPTY: Self = Self {
        min: Vec3::splat(f64::INFINITY),
        max: Vec3::splat(f64::NEG_INFINITY),
    };

    #[inline]
    pub fn expand_point(&mut self, p: Vec3) {
        self.min = self.min.min(p);
        self.max = self.max.max(p);
    }

    #[inline]
    #[must_use]
    pub fn union(self, rhs: Self) -> Self {
        Self {
            min: self.min.min(rhs.min),
            max: self.max.max(rhs.max),
        }
    }

    #[inline]
    #[must_use]
    pub fn centroid(&self) -> Vec3 {
        (self.min + self.max) * 0.5
    }

    #[inline]
    #[must_use]
    pub fn longest_axis(&self) -> usize {
        let e = self.max - self.min;
        if e.x >= e.y && e.x >= e.z {
            0
        } else if e.y >= e.z {
            1
        } else {
            2
        }
    }

    #[inline]
    #[must_use]
    pub fn hit(&self, origin: Vec3, inv_dir: Vec3, mut t_min: f64, mut t_max: f64) -> Option<f64> {
        for axis in 0..3 {
            let o = origin.get(axis);
            let inv = inv_dir.get(axis);
            let mut t0 = (self.min.get(axis) - o) * inv;
            let mut t1 = (self.max.get(axis) - o) * inv;
            if inv < 0.0 {
                std::mem::swap(&mut t0, &mut t1);
            }
            // Handle 0 * inf -> NaN gracefully by treating Slab on axis as full line only if within bounds.
            if t0.is_nan() || t1.is_nan() {
                if o < self.min.get(axis) || o > self.max.get(axis) {
                    return None;
                }
                continue;
            }
            t_min = t_min.max(t0);
            t_max = t_max.min(t1);
            if t_max < t_min {
                return None;
            }
        }
        Some(t_min)
    }
}

/// Builds a right-handed orthonormal basis around unit normal `n`.
#[inline]
#[must_use]
pub fn onb_frisvad(n: Vec3) -> (Vec3, Vec3) {
    if n.z < -0.999_999_9 {
        (Vec3::new(0.0, -1.0, 0.0), Vec3::new(-1.0, 0.0, 0.0))
    } else {
        let a = 1.0 / (1.0 + n.z);
        let b = -n.x * n.y * a;
        let t = Vec3::new(1.0 - n.x * n.x * a, b, -n.x);
        let s = Vec3::new(b, 1.0 - n.y * n.y * a, -n.y);
        (t, s)
    }
}

#[inline]
#[must_use]
pub fn local_to_world(local: Vec3, n: Vec3) -> Vec3 {
    let (t, b) = onb_frisvad(n);
    t * local.x + b * local.y + n * local.z
}

#[inline]
#[must_use]
pub fn world_to_local(world: Vec3, n: Vec3) -> Vec3 {
    let (t, b) = onb_frisvad(n);
    Vec3::new(world.dot(t), world.dot(b), world.dot(n))
}

/// Deterministic SplitMix64 PRNG for path seeds & pixel stratification.
#[derive(Debug, Clone)]
pub struct Rng {
    state: u64,
}

impl Rng {
    #[must_use]
    pub const fn new(seed: u64) -> Self {
        Self {
            state: seed ^ 0x9E37_79B9_7F4A_7C15,
        }
    }

    #[inline]
    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    #[inline]
    pub fn next_f64(&mut self) -> f64 {
        let mant = self.next_u64() >> 11;
        (mant as f64) * (1.0 / ((1_u64 << 53) as f64))
    }
}

#[inline]
#[must_use]
pub fn seed_for_pixel(base_seed: u64, x: u32, y: u32, sample: u32) -> u64 {
    let mut h = base_seed
        ^ u64::from(x).wrapping_mul(0xD6E8_FEB8_6659_FD93)
        ^ u64::from(y).wrapping_mul(0xA076_1D64_78BD_642F)
        ^ u64::from(sample).wrapping_mul(0xE703_7ED1_A0B4_28DB);
    h = (h ^ (h >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    h ^ (h >> 27)
}

/// Encodes one linear `[0, inf)` light value using exact IEC 61966-2-1 sRGB transfer.
#[inline]
#[must_use]
pub fn linear_to_srgb_u8(v: f64) -> u8 {
    let c = v.clamp(0.0, 1.0);
    let enc = if c <= 0.003_130_8 {
        12.92 * c
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    };
    (enc * 255.0).round().clamp(0.0, 255.0) as u8
}

/// Converts linear HDR pixels to a binary PPM (P6) byte buffer for visual display inspection.
pub fn encode_linear_as_srgb_ppm(width: u32, height: u32, pixels: &[Vec3]) -> Result<Vec<u8>, ImageError> {
    let expected = (width as usize).checked_mul(height as usize).ok_or(ImageError::DimensionOverflow)?;
    if pixels.len() != expected || width == 0 || height == 0 {
        return Err(ImageError::InvalidDimensions);
    }
    let mut out = Vec::with_capacity(32 + expected * 3);
    out.extend_from_slice(format!("P6\n{width} {height}\n255\n").as_bytes());
    for &px in pixels {
        if !px.is_finite() {
            return Err(ImageError::NonFinitePixel);
        }
        out.push(linear_to_srgb_u8(px.x));
        out.push(linear_to_srgb_u8(px.y));
        out.push(linear_to_srgb_u8(px.z));
    }
    Ok(out)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageError {
    DimensionOverflow,
    InvalidDimensions,
    NonFinitePixel,
}

impl fmt::Display for ImageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DimensionOverflow => write!(f, "image dimensions overflow"),
            Self::InvalidDimensions => write!(f, "invalid image dimensions or buffer size"),
            Self::NonFinitePixel => write!(f, "image buffer contains NaN or Inf"),
        }
    }
}

impl std::error::Error for ImageError {}
