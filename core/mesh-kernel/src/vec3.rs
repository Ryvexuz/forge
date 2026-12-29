//! Double-precision vector arithmetic backed by `foundation::vec::DVec3`.
//!
//! Arithmetic follows IEEE 754 (including overflow and non-finite operands).
//! Mesh construction separately requires finite positions. Dot and cross
//! products are intended for operands whose intermediate products fit in f64.

use foundation::vec::DVec3;
use std::ops::{Add, Mul, Neg, Sub};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct Vec3 {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

impl Vec3 {
    #[inline]
    pub const fn new(x: f64, y: f64, z: f64) -> Self {
        Self { x, y, z }
    }

    #[inline]
    pub const fn from_dvec3(v: DVec3) -> Self {
        Self {
            x: v.x,
            y: v.y,
            z: v.z,
        }
    }

    #[inline]
    pub const fn to_dvec3(self) -> DVec3 {
        DVec3::new(self.x, self.y, self.z)
    }

    #[inline]
    pub fn dot(self, rhs: Self) -> f64 {
        self.to_dvec3().dot(rhs.to_dvec3())
    }

    #[inline]
    pub fn cross(self, rhs: Self) -> Self {
        Self::from_dvec3(self.to_dvec3().cross(rhs.to_dvec3()))
    }

    #[inline]
    pub fn length(self) -> f64 {
        let sq = self.x * self.x + self.y * self.y + self.z * self.z;
        if sq > 1e-200 && sq < 1e200 {
            sq.sqrt()
        } else {
            self.to_dvec3().length_hypot()
        }
    }

    /// Scale first so finite nonzero vectors, including subnormals, normalize
    /// without squaring overflow or underflow. Zero maps to zero.
    #[inline]
    pub fn normalized(self) -> Self {
        let sq = self.x * self.x + self.y * self.y + self.z * self.z;
        if sq > 1e-200 && sq < 1e200 {
            let len = sq.sqrt();
            Self {
                x: self.x / len,
                y: self.y / len,
                z: self.z / len,
            }
        } else {
            Self::from_dvec3(self.to_dvec3().normalize_scaled_hypot())
        }
    }
}

impl From<DVec3> for Vec3 {
    #[inline]
    fn from(v: DVec3) -> Self {
        Self::from_dvec3(v)
    }
}

impl From<Vec3> for DVec3 {
    #[inline]
    fn from(v: Vec3) -> Self {
        v.to_dvec3()
    }
}

impl Add for Vec3 {
    type Output = Self;
    #[inline]
    fn add(self, rhs: Self) -> Self {
        Self::from_dvec3(self.to_dvec3() + rhs.to_dvec3())
    }
}

impl Sub for Vec3 {
    type Output = Self;
    #[inline]
    fn sub(self, rhs: Self) -> Self {
        Self::from_dvec3(self.to_dvec3() - rhs.to_dvec3())
    }
}

impl Mul<f64> for Vec3 {
    type Output = Self;
    #[inline]
    fn mul(self, rhs: f64) -> Self {
        Self::from_dvec3(self.to_dvec3() * rhs)
    }
}

impl Mul<Vec3> for f64 {
    type Output = Vec3;
    #[inline]
    fn mul(self, rhs: Vec3) -> Vec3 {
        rhs * self
    }
}

impl Neg for Vec3 {
    type Output = Self;
    #[inline]
    fn neg(self) -> Self {
        Self::from_dvec3(-self.to_dvec3())
    }
}
