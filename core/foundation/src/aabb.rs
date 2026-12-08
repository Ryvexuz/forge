//! Axis-aligned bounding boxes (`Aabb3`, `DAabb3`).

use crate::mat::{DMat4, Mat4};
use crate::vec::{DVec3, Vec3};

macro_rules! impl_aabb3 {
    ($name:ident, $vec3:ident, $mat4:ident, $scalar:ty, $inf:expr) => {
        #[derive(Debug, Clone, Copy, PartialEq)]
        pub struct $name {
            pub min: $vec3,
            pub max: $vec3,
        }

        impl Default for $name {
            fn default() -> Self {
                Self::EMPTY
            }
        }

        impl $name {
            pub const EMPTY: Self = Self {
                min: $vec3::splat($inf),
                max: $vec3::splat(-$inf),
            };

            #[inline]
            pub const fn new(min: $vec3, max: $vec3) -> Self {
                Self { min, max }
            }

            #[inline]
            pub fn from_center_half_extents(center: $vec3, half_extents: $vec3) -> Self {
                Self {
                    min: center - half_extents,
                    max: center + half_extents,
                }
            }

            pub fn from_points(points: &[$vec3]) -> Self {
                let mut box3 = Self::EMPTY;
                for &p in points {
                    box3 = box3.expand_point(p);
                }
                box3
            }

            #[inline]
            pub fn is_finite(self) -> bool {
                self.min.is_finite() && self.max.is_finite()
            }

            #[inline]
            pub fn is_valid(self) -> bool {
                self.is_finite()
                    && self.min.x <= self.max.x
                    && self.min.y <= self.max.y
                    && self.min.z <= self.max.z
            }

            #[inline]
            pub fn is_empty(self) -> bool {
                self.min.x > self.max.x || self.min.y > self.max.y || self.min.z > self.max.z
            }

            #[inline]
            pub fn expand_point(self, p: $vec3) -> Self {
                Self {
                    min: self.min.min(p),
                    max: self.max.max(p),
                }
            }

            #[inline]
            pub fn expand(self, margin: $scalar) -> Self {
                let m = $vec3::splat(margin);
                Self {
                    min: self.min - m,
                    max: self.max + m,
                }
            }

            #[inline]
            pub fn union(self, rhs: Self) -> Self {
                Self {
                    min: self.min.min(rhs.min),
                    max: self.max.max(rhs.max),
                }
            }

            #[inline]
            pub fn merge(self, other: Self) -> Self {
                self.union(other)
            }

            /// Inclusive coordinate overlap check (assumes valid non-empty boxes).
            #[inline]
            pub fn overlaps(self, other: Self) -> bool {
                self.min.x <= other.max.x
                    && self.max.x >= other.min.x
                    && self.min.y <= other.max.y
                    && self.max.y >= other.min.y
                    && self.min.z <= other.max.z
                    && self.max.z >= other.min.z
            }

            #[inline]
            pub fn intersects(self, rhs: Self) -> bool {
                !self.is_empty()
                    && !rhs.is_empty()
                    && self.min.x <= rhs.max.x
                    && self.max.x >= rhs.min.x
                    && self.min.y <= rhs.max.y
                    && self.max.y >= rhs.min.y
                    && self.min.z <= rhs.max.z
                    && self.max.z >= rhs.min.z
            }

            #[inline]
            pub fn contains_point(self, p: $vec3) -> bool {
                !self.is_empty()
                    && p.x >= self.min.x
                    && p.x <= self.max.x
                    && p.y >= self.min.y
                    && p.y <= self.max.y
                    && p.z >= self.min.z
                    && p.z <= self.max.z
            }

            #[inline]
            pub fn center(self) -> $vec3 {
                (self.min + self.max) * 0.5
            }

            #[inline]
            pub fn extents(self) -> $vec3 {
                (self.max - self.min) * 0.5
            }

            #[inline]
            pub fn size(self) -> $vec3 {
                self.max - self.min
            }

            #[inline]
            pub fn surface_area(self) -> $scalar {
                if self.is_empty() {
                    return 0.0;
                }
                let d = self.max - self.min;
                2.0 * (d.x * d.y + d.y * d.z + d.z * d.x)
            }

            pub fn transform(self, m: $mat4) -> Self {
                if self.is_empty() {
                    return Self::EMPTY;
                }
                let c = self.center();
                let e = self.extents();
                let new_center = m.transform_point(c);
                let u = m.upper_mat3();
                let abs_e = $vec3::new(
                    u.cols[0].x.abs() * e.x + u.cols[1].x.abs() * e.y + u.cols[2].x.abs() * e.z,
                    u.cols[0].y.abs() * e.x + u.cols[1].y.abs() * e.y + u.cols[2].y.abs() * e.z,
                    u.cols[0].z.abs() * e.x + u.cols[1].z.abs() * e.y + u.cols[2].z.abs() * e.z,
                );
                Self::new(new_center - abs_e, new_center + abs_e)
            }
        }
    };
}

impl_aabb3!(Aabb3, Vec3, Mat4, f32, f32::INFINITY);
impl_aabb3!(DAabb3, DVec3, DMat4, f64, f64::INFINITY);
