//! 2D, 3D, and 4D Euclidean vectors in `f32` (`Vec*`) and `f64` (`DVec*`).

use core::ops::{Add, AddAssign, Div, DivAssign, Mul, MulAssign, Neg, Sub, SubAssign};

macro_rules! impl_vec_common {
    ($name:ident, $scalar:ty, [$first:ident $(, $rest:ident)+], [$($idx:tt),+], $dim:expr) => {
        #[derive(Debug, Clone, Copy, PartialEq, Default)]
        #[repr(C)]
        pub struct $name {
            pub $first: $scalar,
            $(pub $rest: $scalar,)+
        }

        impl $name {
            pub const ZERO: Self = Self { $first: 0.0, $($rest: 0.0,)+ };
            pub const ONE: Self = Self { $first: 1.0, $($rest: 1.0,)+ };

            #[inline]
            pub const fn new($first: $scalar, $($rest: $scalar),+) -> Self {
                Self { $first, $($rest,)+ }
            }

            #[inline]
            pub const fn splat(v: $scalar) -> Self {
                Self { $first: v, $($rest: v,)+ }
            }

            #[inline]
            pub const fn to_array(self) -> [$scalar; $dim] {
                [self.$first $(, self.$rest)+]
            }

            #[inline]
            pub const fn from_array(a: [$scalar; $dim]) -> Self {
                Self::from_array_inner(a)
            }

            #[inline]
            pub fn dot(self, rhs: Self) -> $scalar {
                self.$first * rhs.$first $(+ self.$rest * rhs.$rest)+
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
            pub fn distance(self, rhs: Self) -> $scalar {
                (self - rhs).length()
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

            /// Normalize by multiplying by `1.0 / length`, preserving exact reciprocal-multiply order.
            #[inline]
            pub fn normalize_recip(self) -> Self {
                let len = self.length();
                if len > 0.0 {
                    self * (1.0 / len)
                } else {
                    Self::ZERO
                }
            }

            /// Scale by largest absolute component before taking Euclidean length so huge/tiny finite
            /// vectors do not overflow or underflow; returns `None` if zero or non-finite.
            #[inline]
            pub fn try_normalize_scaled(self) -> Option<Self> {
                let finite = self.is_finite();
                let m = self.$first.abs()$(.max(self.$rest.abs()))+;
                if !(finite && m > 0.0) {
                    return None;
                }
                let s = self / m;
                Some(s * (1.0 / s.length()))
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
                Self { $first: self.$first.min(rhs.$first), $($rest: self.$rest.min(rhs.$rest),)+ }
            }

            #[inline]
            pub fn max(self, rhs: Self) -> Self {
                Self { $first: self.$first.max(rhs.$first), $($rest: self.$rest.max(rhs.$rest),)+ }
            }

            #[inline]
            pub fn abs(self) -> Self {
                Self { $first: self.$first.abs(), $($rest: self.$rest.abs(),)+ }
            }

            #[inline]
            pub fn approx_eq(self, rhs: Self, eps: $scalar) -> bool {
                (self.$first - rhs.$first).abs() <= eps $(&& (self.$rest - rhs.$rest).abs() <= eps)+
            }

            #[inline]
            pub fn is_finite(self) -> bool {
                self.$first.is_finite() $(&& self.$rest.is_finite())+
            }
        }

        impl Add for $name {
            type Output = Self;
            #[inline]
            fn add(self, rhs: Self) -> Self {
                Self { $first: self.$first + rhs.$first, $($rest: self.$rest + rhs.$rest,)+ }
            }
        }

        impl AddAssign for $name {
            #[inline]
            fn add_assign(&mut self, rhs: Self) {
                self.$first += rhs.$first;
                $(self.$rest += rhs.$rest;)+
            }
        }

        impl Sub for $name {
            type Output = Self;
            #[inline]
            fn sub(self, rhs: Self) -> Self {
                Self { $first: self.$first - rhs.$first, $($rest: self.$rest - rhs.$rest,)+ }
            }
        }

        impl SubAssign for $name {
            #[inline]
            fn sub_assign(&mut self, rhs: Self) {
                self.$first -= rhs.$first;
                $(self.$rest -= rhs.$rest;)+
            }
        }

        impl Mul<$scalar> for $name {
            type Output = Self;
            #[inline]
            fn mul(self, rhs: $scalar) -> Self {
                Self { $first: self.$first * rhs, $($rest: self.$rest * rhs,)+ }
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
                self.$first *= rhs;
                $(self.$rest *= rhs;)+
            }
        }

        impl Mul<$name> for $name {
            type Output = Self;
            #[inline]
            fn mul(self, rhs: Self) -> Self {
                Self { $first: self.$first * rhs.$first, $($rest: self.$rest * rhs.$rest,)+ }
            }
        }

        impl Div<$scalar> for $name {
            type Output = Self;
            #[inline]
            fn div(self, rhs: $scalar) -> Self {
                Self { $first: self.$first / rhs, $($rest: self.$rest / rhs,)+ }
            }
        }

        impl DivAssign<$scalar> for $name {
            #[inline]
            fn div_assign(&mut self, rhs: $scalar) {
                self.$first /= rhs;
                $(self.$rest /= rhs;)+
            }
        }

        impl Neg for $name {
            type Output = Self;
            #[inline]
            fn neg(self) -> Self {
                Self { $first: -self.$first, $($rest: -self.$rest,)+ }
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
            const fn from_array_inner(a: [$scalar; 2]) -> Self {
                Self::new(a[0], a[1])
            }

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
            const fn from_array_inner(a: [$scalar; 3]) -> Self {
                Self::new(a[0], a[1], a[2])
            }

            #[inline]
            pub fn cross(self, rhs: Self) -> Self {
                Self::new(
                    self.y * rhs.z - self.z * rhs.y,
                    self.z * rhs.x - self.x * rhs.z,
                    self.x * rhs.y - self.y * rhs.x,
                )
            }

            /// Overflow/underflow-resistant Euclidean norm via chained `hypot`.
            #[inline]
            pub fn length_hypot(self) -> $scalar {
                self.x.hypot(self.y).hypot(self.z)
            }

            /// Scale by largest absolute component then divide by `length_hypot`; zero maps to zero.
            #[inline]
            pub fn normalize_scaled_hypot(self) -> Self {
                let scale = self.x.abs().max(self.y.abs()).max(self.z.abs());
                if scale == 0.0 {
                    return Self::ZERO;
                }
                let scaled = Self::new(self.x / scale, self.y / scale, self.z / scale);
                let length = scaled.length_hypot();
                Self::new(scaled.x / length, scaled.y / length, scaled.z / length)
            }

            /// Construct an orthonormal pair `(u, v)` perpendicular to `self` (assumed unit).
            #[inline]
            pub fn orthonormal_perp_pair(self, x_threshold: $scalar) -> (Self, Self) {
                let cand = if self.x.abs() < x_threshold {
                    Self::X
                } else {
                    Self::Y
                };
                let u = self.cross(cand).normalize();
                let v = self.cross(u).normalize();
                (u, v)
            }

            /// Rodrigues rotation of `self` around unit axis `axis_unit` by `angle_rad` radians.
            #[inline]
            pub fn rodrigues_rotate(self, axis_unit: Self, angle_rad: $scalar) -> Self {
                let c = angle_rad.cos();
                let s = angle_rad.sin();
                let k_cross_v = axis_unit.cross(self);
                let k_dot_v = axis_unit.dot(self);
                (self * c + k_cross_v * s) + axis_unit * ((1.0 - c) * k_dot_v)
            }

            #[inline]
            pub fn extend(self, w: $scalar) -> $vec4 {
                $vec4::new(self.x, self.y, self.z, w)
            }
        }
    };
}

macro_rules! impl_vec4_extra {
    ($name:ident, $vec3:ident, $scalar:ty) => {
        impl $name {
            pub const X: Self = Self::new(1.0, 0.0, 0.0, 0.0);
            pub const Y: Self = Self::new(0.0, 1.0, 0.0, 0.0);
            pub const Z: Self = Self::new(0.0, 0.0, 1.0, 0.0);
            pub const W: Self = Self::new(0.0, 0.0, 0.0, 1.0);

            #[inline]
            const fn from_array_inner(a: [$scalar; 4]) -> Self {
                Self::new(a[0], a[1], a[2], a[3])
            }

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
impl_vec4_extra!(Vec4, Vec3, f32);
impl_vec4_extra!(DVec4, DVec3, f64);

impl DVec3 {
    #[inline]
    pub fn from_f32_array(p: [f32; 3]) -> Self {
        Self::new(f64::from(p[0]), f64::from(p[1]), f64::from(p[2]))
    }

    #[inline]
    pub fn to_f32_array(self) -> [f32; 3] {
        [self.x as f32, self.y as f32, self.z as f32]
    }
}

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
