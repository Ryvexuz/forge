//! Symmetric matrices: a turned inertia needs six numbers, not nine.

use crate::math::{Mat3, SINGULAR, Vec3, near_one};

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

    /// The same for an inertia of which only how uneven it is matters: how something tumbles by itself does
    /// not depend on how heavy it is, and with a ship or a grain the products would not fit into numbers.
    #[inline]
    pub fn uneven(inertia: &Mat3) -> Self {
        let cols = &inertia.cols;
        let near = near_one(cols[0].x + cols[1].y + cols[2].z);
        Self::of(&Mat3::from_cols(
            cols[0] * near,
            cols[1] * near,
            cols[2] * near,
        ))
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
        let near = near_one(self.xx + self.yy + self.zz);
        let m = Self {
            xx: self.xx * near,
            xy: self.xy * near,
            xz: self.xz * near,
            yy: self.yy * near,
            yz: self.yz * near,
            zz: self.zz * near,
        };
        let xx = m.yy * m.zz - m.yz * m.yz;
        let xy = m.xz * m.yz - m.xy * m.zz;
        let xz = m.xy * m.yz - m.xz * m.yy;
        let det = m.xx * xx + m.xy * xy + m.xz * xz;
        if det.abs() <= SMALLEST {
            return Self::default();
        }
        let s = near * (1.0 / det);
        Self {
            xx: s * xx,
            xy: s * xy,
            xz: s * xz,
            yy: s * (m.xx * m.zz - m.xz * m.xz),
            yz: s * (m.xy * m.xz - m.xx * m.yz),
            zz: s * (m.xx * m.yy - m.xy * m.xy),
        }
    }
}

/// Determinants up to this are zero, of a matrix whose diagonal is about one.
pub const SMALLEST: f32 = SINGULAR;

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
