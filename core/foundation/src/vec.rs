//! 2D, 3D, and 4D Euclidean vectors in `f32` (`Vec*`) and `f64` (`DVec*`).

use core::ops::{Add, AddAssign, Div, DivAssign, Mul, MulAssign, Neg, Sub, SubAssign};

macro_rules! impl_vec_common {
    ($name:ident, $scalar:ty, [$($field:ident),+], [$($idx:tt),+], $dim:expr) => {
        #[derive(Debug, Clone, Copy, PartialEq, Default)]
        #[repr(C)]
        pub struct $name {
            $(pub $field: $scalar,)+
        }

        impl $name {
            pub const ZERO: Self = Self { $($field: 0.0,)+ };
            pub const ONE: Self = Self { $($field: 1.0,)+ };

            #[inline]
            pub const fn new($($field: $scalar),+) -> Self {
                Self { $($field,)+ }
            }

            #[inline]
            pub const fn splat(v: $scalar) -> Self {
                Self { $($field: v,)+ }
            }

            #[inline]
            pub const fn to_array(self) -> [$scalar; $dim] {
                [$(self.$field),+]
            }

            #[inline]
            pub const fn from_array(a: [$scalar; $dim]) -> Self {
                Self { $($field: a[$idx],)+ }
            }

            #[inline]
            pub fn dot(self, rhs: Self) -> $scalar {
                0.0 $(+ self.$field * rhs.$field)+
            }

            #[inline]
            pub fn length_sq(self) -> $scalar {
                self.dot(self)
            }

            #[inline]
            pub fn length(self) -> $scalar {
                self.length_sq().sqrt()
            }

            #[inline]
            pub fn normalize(self) -> Self {
                let len = self.length();
                if len > 0.0 {
                    self / len
                } else {
                    Self::ZERO
                }
            }

            #[inline]
            pub fn try_normalize(self, eps: $scalar) -> Option<Self> {
                let len = self.length();
                if len > eps && len.is_finite() {
                    Some(self / len)
                } else {
                    None
                }
            }

            #[inline]
            pub fn lerp(self, rhs: Self, t: $scalar) -> Self {
                self + (rhs - self) * t
            }

            #[inline]
            pub fn min(self, rhs: Self) -> Self {
                Self { $($field: self.$field.min(rhs.$field),)+ }
            }

            #[inline]
            pub fn max(self, rhs: Self) -> Self {
                Self { $($field: self.$field.max(rhs.$field),)+ }
            }

            #[inline]
            pub fn abs(self) -> Self {
                Self { $($field: self.$field.abs(),)+ }
            }

            #[inline]
            pub fn approx_eq(self, rhs: Self, eps: $scalar) -> bool {
                true $(&& (self.$field - rhs.$field).abs() <= eps)+
            }

            #[inline]
            pub fn is_finite(self) -> bool {
                true $(&& self.$field.is_finite())+
            }
        }

        impl Add for $name {
            type Output = Self;
            #[inline]
            fn add(self, rhs: Self) -> Self {
                Self { $($field: self.$field + rhs.$field,)+ }
            }
        }

        impl AddAssign for $name {
            #[inline]
            fn add_assign(&mut self, rhs: Self) {
                $(self.$field += rhs.$field;)+
            }
        }

        impl Sub for $name {
            type Output = Self;
            #[inline]
            fn sub(self, rhs: Self) -> Self {
                Self { $($field: self.$field - rhs.$field,)+ }
            }
        }

        impl SubAssign for $name {
            #[inline]
            fn sub_assign(&mut self, rhs: Self) {
                $(self.$field -= rhs.$field;)+
            }
        }

        impl Mul<$scalar> for $name {
            type Output = Self;
            #[inline]
            fn mul(self, rhs: $scalar) -> Self {
                Self { $($field: self.$field * rhs,)+ }
            }
        }

        impl Mul<$name> for $scalar {
            type Output = $name;
            #[inline]
            fn mul(self, rhs: $name) -> $name {
                rhs * self
            }
        }

        impl MulAssign<$scalar> for $name {
            #[inline]
            fn mul_assign(&mut self, rhs: $scalar) {
                $(self.$field *= rhs;)+
            }
        }

        impl Mul<$name> for $name {
            type Output = Self;
            #[inline]
            fn mul(self, rhs: Self) -> Self {
                Self { $($field: self.$field * rhs.$field,)+ }
            }
        }

        impl Div<$scalar> for $name {
            type Output = Self;
            #[inline]
            fn div(self, rhs: $scalar) -> Self {
                Self { $($field: self.$field / rhs,)+ }
            }
        }

        impl DivAssign<$scalar> for $name {
            #[inline]
            fn div_assign(&mut self, rhs: $scalar) {
                $(self.$field /= rhs;)+
            }
        }

        impl Neg for $name {
            type Output = Self;
            #[inline]
            fn neg(self) -> Self {
                Self { $($field: -self.$field,)+ }
            }
        }
    };
}

impl_vec_common!(Vec2, f32, [x, y], [0, 1], 2);
impl_vec_common!(DVec2, f64, [x, y], [0, 1], 2);
impl_vec_common!(Vec3, f32, [x, y, z], [0, 1, 2], 3);
impl_vec_common!(DVec3, f64, [x, y, z], [0, 1, 2], 3);
impl_vec_common!(Vec4, f32, [x, y, z, w], [0, 1, 2, 3], 4);
impl_vec_common!(DVec4, f64, [x, y, z, w], [0, 1, 2, 3], 4);

macro_rules! impl_vec2_extra {
    ($name:ident, $scalar:ty) => {
        impl $name {
            pub const X: Self = Self::new(1.0, 0.0);
            pub const Y: Self = Self::new(0.0, 1.0);

            #[inline]
            pub fn perp_dot(self, rhs: Self) -> $scalar {
                self.x * rhs.y - self.y * rhs.x
            }
        }
    };
}

macro_rules! impl_vec3_extra {
    ($name:ident, $vec4:ident, $scalar:ty) => {
        impl $name {
            pub const X: Self = Self::new(1.0, 0.0, 0.0);
            pub const Y: Self = Self::new(0.0, 1.0, 0.0);
            pub const Z: Self = Self::new(0.0, 0.0, 1.0);

            #[inline]
            pub fn cross(self, rhs: Self) -> Self {
                Self::new(
                    self.y * rhs.z - self.z * rhs.y,
                    self.z * rhs.x - self.x * rhs.z,
                    self.x * rhs.y - self.y * rhs.x,
                )
            }

            #[inline]
            pub fn extend(self, w: $scalar) -> $vec4 {
                $vec4::new(self.x, self.y, self.z, w)
            }
        }
    };
}

macro_rules! impl_vec4_extra {
    ($name:ident, $vec3:ident) => {
        impl $name {
            pub const X: Self = Self::new(1.0, 0.0, 0.0, 0.0);
            pub const Y: Self = Self::new(0.0, 1.0, 0.0, 0.0);
            pub const Z: Self = Self::new(0.0, 0.0, 1.0, 0.0);
            pub const W: Self = Self::new(0.0, 0.0, 0.0, 1.0);

            #[inline]
            pub fn truncate(self) -> $vec3 {
                $vec3::new(self.x, self.y, self.z)
            }
        }
    };
}

impl_vec2_extra!(Vec2, f32);
impl_vec2_extra!(DVec2, f64);
impl_vec3_extra!(Vec3, Vec4, f32);
impl_vec3_extra!(DVec3, DVec4, f64);
impl_vec4_extra!(Vec4, Vec3);
impl_vec4_extra!(DVec4, DVec3);

impl From<Vec3> for DVec3 {
    #[inline]
    fn from(v: Vec3) -> Self {
        Self::new(v.x as f64, v.y as f64, v.z as f64)
    }
}

impl From<DVec3> for Vec3 {
    #[inline]
    fn from(v: DVec3) -> Self {
        Self::new(v.x as f32, v.y as f32, v.z as f32)
    }
}
