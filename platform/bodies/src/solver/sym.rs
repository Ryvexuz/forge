//! Symmetric matrices: a turned inertia needs six numbers, not nine.

use crate::math::{Mat3, Vec3};

#[derive(Debug, Clone, Copy, PartialEq, Default)]
#[repr(C)]
pub struct Sym {
    pub xx: f32,
    pub xy: f32,
    pub xz: f32,
    pub yy: f32,
    pub yz: f32,
    pub zz: f32,
}

impl Sym {
    /// The upper half of `m`, which must be symmetric but for rounding.
    #[inline]
    pub fn of(m: &Mat3) -> Self {
        Self {
            xx: m.cols[0].x,
            xy: m.cols[1].x,
            xz: m.cols[2].x,
            yy: m.cols[1].y,
            yz: m.cols[2].y,
            zz: m.cols[2].z,
        }
    }

    #[inline]
    pub fn whole(&self) -> Mat3 {
        Mat3::from_cols(
            Vec3::new(self.xx, self.xy, self.xz),
            Vec3::new(self.xy, self.yy, self.yz),
            Vec3::new(self.xz, self.yz, self.zz),
        )
    }

    #[inline]
    pub fn times(&self, v: Vec3) -> Vec3 {
        Vec3::new(
            self.xx * v.x + self.xy * v.y + self.xz * v.z,
            self.xy * v.x + self.yy * v.y + self.yz * v.z,
            self.xz * v.x + self.yz * v.y + self.zz * v.z,
        )
    }

    #[inline]
    pub fn plus(&self, o: &Self) -> Self {
        Self {
            xx: self.xx + o.xx,
            xy: self.xy + o.xy,
            xz: self.xz + o.xz,
            yy: self.yy + o.yy,
            yz: self.yz + o.yz,
            zz: self.zz + o.zz,
        }
    }

    /// Zero if there is none.
    #[inline]
    pub fn inverse(&self) -> Self {
        let xx = self.yy * self.zz - self.yz * self.yz;
        let xy = self.xz * self.yz - self.xy * self.zz;
        let xz = self.xy * self.yz - self.xz * self.yy;
        let det = self.xx * xx + self.xy * xy + self.xz * xz;
        if det.abs() <= SMALLEST {
            return Self::default();
        }
        let s = 1.0 / det;
        Self {
            xx: s * xx,
            xy: s * xy,
            xz: s * xz,
            yy: s * (self.xx * self.zz - self.xz * self.xz),
            yz: s * (self.xy * self.xz - self.xx * self.yz),
            zz: s * (self.xx * self.yy - self.xy * self.xy),
        }
    }
}

/// Determinants up to this are zero.
pub const SMALLEST: f32 = 1000.0 * f32::MIN_POSITIVE;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_inverse_undoes_it() {
        let m = Sym {
            xx: 3.0,
            xy: 0.5,
            xz: -0.2,
            yy: 2.0,
            yz: 0.7,
            zz: 1.5,
        };
        let v = Vec3::new(1.0, -2.0, 3.0);
        assert!(m.inverse().times(m.times(v)).approx_eq(v, 1e-5));
        assert_eq!(Sym::default().inverse(), Sym::default());
    }
}
