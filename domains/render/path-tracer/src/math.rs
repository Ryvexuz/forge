//! Minimal f64 3D math backed by `foundation`, deterministic RNG, orthonormal bases, and linear/sRGB PPM export.

use std::fmt;

pub use foundation::aabb::DAabb3;
pub use foundation::rng::Rng;
pub use foundation::vec::DVec3 as Vec3;

/// Path-tracer convenience extensions over `foundation::vec::DVec3`.
pub trait Vec3Ext: Sized {
    fn normalize_checked(self) -> Option<Self>;
    fn hadamard(self, rhs: Self) -> Self;
    fn max_component(self) -> f64;
    fn min_component(self) -> f64;
    fn luminance(self) -> f64;
    fn get(self, axis: usize) -> f64;
}

impl Vec3Ext for Vec3 {
    #[inline]
    fn normalize_checked(self) -> Option<Self> {
        let len = self.length();
        if !len.is_finite() || len <= 1e-30 {
            None
        } else {
            let inv = 1.0 / len;
            Some(self * inv)
        }
    }

    #[inline]
    fn hadamard(self, rhs: Self) -> Self {
        self * rhs
    }

    #[inline]
    fn max_component(self) -> f64 {
        self.x.max(self.y).max(self.z)
    }

    #[inline]
    fn min_component(self) -> f64 {
        self.x.min(self.y).min(self.z)
    }

    #[inline]
    fn luminance(self) -> f64 {
        0.2126 * self.x + 0.7152 * self.y + 0.0722 * self.z
    }

    #[inline]
    fn get(self, axis: usize) -> f64 {
        match axis {
            0 => self.x,
            1 => self.y,
            _ => self.z,
        }
    }
}

/// Path-tracer convenience unit-float helper over `foundation::rng::Rng`.
pub trait RngExt {
    fn next_f64(&mut self) -> f64;
}

impl RngExt for Rng {
    #[inline]
    fn next_f64(&mut self) -> f64 {
        self.next_f64_unit()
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

/// Axis-aligned bounding box backed by `foundation::aabb::DAabb3`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Aabb {
    pub min: Vec3,
    pub max: Vec3,
}

impl From<DAabb3> for Aabb {
    #[inline]
    fn from(b: DAabb3) -> Self {
        Self { min: b.min, max: b.max }
    }
}

impl From<Aabb> for DAabb3 {
    #[inline]
    fn from(b: Aabb) -> Self {
        Self::new(b.min, b.max)
    }
}

impl Aabb {
    pub const EMPTY: Self = Self {
        min: DAabb3::EMPTY.min,
        max: DAabb3::EMPTY.max,
    };

    #[inline]
    const fn to_daabb3(self) -> DAabb3 {
        DAabb3::new(self.min, self.max)
    }

    #[inline]
    pub fn expand_point(&mut self, p: Vec3) {
        let next = self.to_daabb3().expand_point(p);
        self.min = next.min;
        self.max = next.max;
    }

    #[inline]
    #[must_use]
    pub fn union(self, rhs: Self) -> Self {
        Self::from(self.to_daabb3().union(rhs.to_daabb3()))
    }

    #[inline]
    #[must_use]
    pub fn centroid(&self) -> Vec3 {
        self.to_daabb3().center()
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
    pub fn surface_area(&self) -> f64 {
        let dx = (self.max.x - self.min.x).max(0.0);
        let dy = (self.max.y - self.min.y).max(0.0);
        let dz = (self.max.z - self.min.z).max(0.0);
        2.0 * (dx * dy + dy * dz + dz * dx)
    }

    #[inline(always)]
    #[must_use]
    pub fn hit_finite(&self, origin: Vec3, inv_dir: Vec3, t_min: f64, t_max: f64) -> Option<f64> {
        let tx0 = (self.min.x - origin.x) * inv_dir.x;
        let tx1 = (self.max.x - origin.x) * inv_dir.x;
        let t0 = t_min.max(tx0.min(tx1));
        let t1 = t_max.min(tx0.max(tx1));

        let ty0 = (self.min.y - origin.y) * inv_dir.y;
        let ty1 = (self.max.y - origin.y) * inv_dir.y;
        let t0 = t0.max(ty0.min(ty1));
        let t1 = t1.min(ty0.max(ty1));

        let tz0 = (self.min.z - origin.z) * inv_dir.z;
        let tz1 = (self.max.z - origin.z) * inv_dir.z;
        let t0 = t0.max(tz0.min(tz1));
        let t1 = t1.min(tz0.max(tz1));

        (t1 >= t0).then_some(t0)
    }

    #[inline]
    #[must_use]
    pub fn hit(&self, origin: Vec3, inv_dir: Vec3, mut t_min: f64, mut t_max: f64) -> Option<f64> {
        if inv_dir.x.is_finite() && inv_dir.y.is_finite() && inv_dir.z.is_finite() {
            return self.hit_finite(origin, inv_dir, t_min, t_max);
        }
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
