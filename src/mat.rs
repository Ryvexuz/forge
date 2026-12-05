//! Column-major 3x3 and 4x4 matrices in `f32` (`Mat3`, `Mat4`) and `f64` (`DMat3`, `DMat4`).

use crate::vec::{DVec3, DVec4, Vec3, Vec4};
use core::ops::Mul;

macro_rules! impl_mat3 {
    ($name:ident, $vec3:ident, $scalar:ty, $det_eps:expr) => {
        #[derive(Debug, Clone, Copy, PartialEq)]
        #[repr(C)]
        pub struct $name {
            pub cols: [$vec3; 3],
        }

        impl Default for $name {
            fn default() -> Self {
                Self::IDENTITY
            }
        }

        impl $name {
            pub const IDENTITY: Self = Self {
                cols: [
                    $vec3::new(1.0, 0.0, 0.0),
                    $vec3::new(0.0, 1.0, 0.0),
                    $vec3::new(0.0, 0.0, 1.0),
                ],
            };

            pub const ZERO: Self = Self {
                cols: [$vec3::ZERO, $vec3::ZERO, $vec3::ZERO],
            };

            #[inline]
            pub const fn from_cols(c0: $vec3, c1: $vec3, c2: $vec3) -> Self {
                Self { cols: [c0, c1, c2] }
            }

            #[inline]
            pub fn from_cols_array(a: &[$scalar; 9]) -> Self {
                Self::from_cols(
                    $vec3::new(a[0], a[1], a[2]),
                    $vec3::new(a[3], a[4], a[5]),
                    $vec3::new(a[6], a[7], a[8]),
                )
            }

            #[inline]
            pub fn to_cols_array(self) -> [$scalar; 9] {
                [
                    self.cols[0].x,
                    self.cols[0].y,
                    self.cols[0].z,
                    self.cols[1].x,
                    self.cols[1].y,
                    self.cols[1].z,
                    self.cols[2].x,
                    self.cols[2].y,
                    self.cols[2].z,
                ]
            }

            #[inline]
            pub fn from_diagonal(d: $vec3) -> Self {
                Self::from_cols(
                    $vec3::new(d.x, 0.0, 0.0),
                    $vec3::new(0.0, d.y, 0.0),
                    $vec3::new(0.0, 0.0, d.z),
                )
            }

            #[inline]
            pub fn transpose(self) -> Self {
                Self::from_cols(
                    $vec3::new(self.cols[0].x, self.cols[1].x, self.cols[2].x),
                    $vec3::new(self.cols[0].y, self.cols[1].y, self.cols[2].y),
                    $vec3::new(self.cols[0].z, self.cols[1].z, self.cols[2].z),
                )
            }

            #[inline]
            pub fn determinant(self) -> $scalar {
                self.cols[0].dot(self.cols[1].cross(self.cols[2]))
            }

            pub fn inverse(self) -> Option<Self> {
                let c0 = self.cols[0];
                let c1 = self.cols[1];
                let c2 = self.cols[2];
                let r0 = c1.cross(c2);
                let det = c0.dot(r0);
                if det.abs() <= $det_eps || !det.is_finite() {
                    return None;
                }
                let inv_det = 1.0 / det;
                let r1 = c2.cross(c0);
                let r2 = c0.cross(c1);
                Some(Self::from_cols(r0 * inv_det, r1 * inv_det, r2 * inv_det).transpose())
            }

            #[inline]
            pub fn mul_vec3(self, v: $vec3) -> $vec3 {
                self.cols[0] * v.x + self.cols[1] * v.y + self.cols[2] * v.z
            }

            #[inline]
            pub fn approx_eq(self, rhs: Self, eps: $scalar) -> bool {
                self.cols[0].approx_eq(rhs.cols[0], eps)
                    && self.cols[1].approx_eq(rhs.cols[1], eps)
                    && self.cols[2].approx_eq(rhs.cols[2], eps)
            }
        }

        impl Mul for $name {
            type Output = Self;
            #[inline]
            fn mul(self, rhs: Self) -> Self {
                Self::from_cols(
                    self.mul_vec3(rhs.cols[0]),
                    self.mul_vec3(rhs.cols[1]),
                    self.mul_vec3(rhs.cols[2]),
                )
            }
        }

        impl Mul<$vec3> for $name {
            type Output = $vec3;
            #[inline]
            fn mul(self, rhs: $vec3) -> $vec3 {
                self.mul_vec3(rhs)
            }
        }
    };
}

macro_rules! impl_mat4 {
    ($name:ident, $mat3:ident, $vec3:ident, $vec4:ident, $scalar:ty, $det_eps:expr) => {
        #[derive(Debug, Clone, Copy, PartialEq)]
        #[repr(C)]
        pub struct $name {
            pub cols: [$vec4; 4],
        }

        impl Default for $name {
            fn default() -> Self {
                Self::IDENTITY
            }
        }

        impl $name {
            pub const IDENTITY: Self = Self {
                cols: [
                    $vec4::new(1.0, 0.0, 0.0, 0.0),
                    $vec4::new(0.0, 1.0, 0.0, 0.0),
                    $vec4::new(0.0, 0.0, 1.0, 0.0),
                    $vec4::new(0.0, 0.0, 0.0, 1.0),
                ],
            };

            pub const ZERO: Self = Self {
                cols: [$vec4::ZERO, $vec4::ZERO, $vec4::ZERO, $vec4::ZERO],
            };

            #[inline]
            pub const fn from_cols(c0: $vec4, c1: $vec4, c2: $vec4, c3: $vec4) -> Self {
                Self { cols: [c0, c1, c2, c3] }
            }

            #[inline]
            pub fn from_cols_array(a: &[$scalar; 16]) -> Self {
                Self::from_cols(
                    $vec4::new(a[0], a[1], a[2], a[3]),
                    $vec4::new(a[4], a[5], a[6], a[7]),
                    $vec4::new(a[8], a[9], a[10], a[11]),
                    $vec4::new(a[12], a[13], a[14], a[15]),
                )
            }

            #[inline]
            pub fn to_cols_array(self) -> [$scalar; 16] {
                [
                    self.cols[0].x, self.cols[0].y, self.cols[0].z, self.cols[0].w,
                    self.cols[1].x, self.cols[1].y, self.cols[1].z, self.cols[1].w,
                    self.cols[2].x, self.cols[2].y, self.cols[2].z, self.cols[2].w,
                    self.cols[3].x, self.cols[3].y, self.cols[3].z, self.cols[3].w,
                ]
            }

            #[inline]
            pub fn from_translation(t: $vec3) -> Self {
                Self::from_cols(
                    $vec4::X,
                    $vec4::Y,
                    $vec4::Z,
                    $vec4::new(t.x, t.y, t.z, 1.0),
                )
            }

            #[inline]
            pub fn from_scale(s: $vec3) -> Self {
                Self::from_cols(
                    $vec4::new(s.x, 0.0, 0.0, 0.0),
                    $vec4::new(0.0, s.y, 0.0, 0.0),
                    $vec4::new(0.0, 0.0, s.z, 0.0),
                    $vec4::W,
                )
            }

            #[inline]
            pub fn from_mat3_translation(m: $mat3, t: $vec3) -> Self {
                Self::from_cols(
                    m.cols[0].extend(0.0),
                    m.cols[1].extend(0.0),
                    m.cols[2].extend(0.0),
                    t.extend(1.0),
                )
            }

            #[inline]
            pub fn upper_mat3(self) -> $mat3 {
                $mat3::from_cols(
                    self.cols[0].truncate(),
                    self.cols[1].truncate(),
                    self.cols[2].truncate(),
                )
            }

            pub fn look_at_rh(eye: $vec3, target: $vec3, up: $vec3) -> Self {
                let f = (target - eye).normalize();
                let s = f.cross(up).normalize();
                let u = s.cross(f);
                Self::from_cols(
                    $vec4::new(s.x, u.x, -f.x, 0.0),
                    $vec4::new(s.y, u.y, -f.y, 0.0),
                    $vec4::new(s.z, u.z, -f.z, 0.0),
                    $vec4::new(-s.dot(eye), -u.dot(eye), f.dot(eye), 1.0),
                )
            }

            /// Right-handed perspective projection with clip-space z in `[0, 1]`.
            pub fn perspective_rh(fov_y_rad: $scalar, aspect: $scalar, z_near: $scalar, z_far: $scalar) -> Self {
                let f = 1.0 / (0.5 * fov_y_rad).tan();
                let nf = 1.0 / (z_near - z_far);
                Self::from_cols(
                    $vec4::new(f / aspect, 0.0, 0.0, 0.0),
                    $vec4::new(0.0, f, 0.0, 0.0),
                    $vec4::new(0.0, 0.0, z_far * nf, -1.0),
                    $vec4::new(0.0, 0.0, z_near * z_far * nf, 0.0),
                )
            }

            #[inline]
            pub fn transpose(self) -> Self {
                Self::from_cols(
                    $vec4::new(self.cols[0].x, self.cols[1].x, self.cols[2].x, self.cols[3].x),
                    $vec4::new(self.cols[0].y, self.cols[1].y, self.cols[2].y, self.cols[3].y),
                    $vec4::new(self.cols[0].z, self.cols[1].z, self.cols[2].z, self.cols[3].z),
                    $vec4::new(self.cols[0].w, self.cols[1].w, self.cols[2].w, self.cols[3].w),
                )
            }

            pub fn determinant(self) -> $scalar {
                let (c0, c1, c2, c3) = (self.cols[0], self.cols[1], self.cols[2], self.cols[3]);
                let s0 = c0.x * c1.y - c1.x * c0.y;
                let s1 = c0.x * c2.y - c2.x * c0.y;
                let s2 = c0.x * c3.y - c3.x * c0.y;
                let s3 = c1.x * c2.y - c2.x * c1.y;
                let s4 = c1.x * c3.y - c3.x * c1.y;
                let s5 = c2.x * c3.y - c3.x * c2.y;

                let c5 = c2.z * c3.w - c3.z * c2.w;
                let c4 = c1.z * c3.w - c3.z * c1.w;
                let c3v = c1.z * c2.w - c2.z * c1.w;
                let c2v = c0.z * c3.w - c3.z * c0.w;
                let c1v = c0.z * c2.w - c2.z * c0.w;
                let c0v = c0.z * c1.w - c1.z * c0.w;

                s0 * c5 - s1 * c4 + s2 * c3v + s3 * c2v - s4 * c1v + s5 * c0v
            }

            pub fn inverse(self) -> Option<Self> {
                let (c0, c1, c2, c3) = (self.cols[0], self.cols[1], self.cols[2], self.cols[3]);
                let s0 = c0.x * c1.y - c1.x * c0.y;
                let s1 = c0.x * c2.y - c2.x * c0.y;
                let s2 = c0.x * c3.y - c3.x * c0.y;
                let s3 = c1.x * c2.y - c2.x * c1.y;
                let s4 = c1.x * c3.y - c3.x * c1.y;
                let s5 = c2.x * c3.y - c3.x * c2.y;

                let c5 = c2.z * c3.w - c3.z * c2.w;
                let c4 = c1.z * c3.w - c3.z * c1.w;
                let c3v = c1.z * c2.w - c2.z * c1.w;
                let c2v = c0.z * c3.w - c3.z * c0.w;
                let c1v = c0.z * c2.w - c2.z * c0.w;
                let c0v = c0.z * c1.w - c1.z * c0.w;

                let det = s0 * c5 - s1 * c4 + s2 * c3v + s3 * c2v - s4 * c1v + s5 * c0v;
                if det.abs() <= $det_eps || !det.is_finite() {
                    return None;
                }
                let inv_det = 1.0 / det;

                let row0 = $vec4::new(
                    (c1.y * c5 - c2.y * c4 + c3.y * c3v) * inv_det,
                    (-c1.x * c5 + c2.x * c4 - c3.x * c3v) * inv_det,
                    (c1.w * s5 - c2.w * s4 + c3.w * s3) * inv_det,
                    (-c1.z * s5 + c2.z * s4 - c3.z * s3) * inv_det,
                );
                let row1 = $vec4::new(
                    (-c0.y * c5 + c2.y * c2v - c3.y * c1v) * inv_det,
                    (c0.x * c5 - c2.x * c2v + c3.x * c1v) * inv_det,
                    (-c0.w * s5 + c2.w * s2 - c3.w * s1) * inv_det,
                    (c0.z * s5 - c2.z * s2 + c3.z * s1) * inv_det,
                );
                let row2 = $vec4::new(
                    (c0.y * c4 - c1.y * c2v + c3.y * c0v) * inv_det,
                    (-c0.x * c4 + c1.x * c2v - c3.x * c0v) * inv_det,
                    (c0.w * s4 - c1.w * s2 + c3.w * s0) * inv_det,
                    (-c0.z * s4 + c1.z * s2 - c3.z * s0) * inv_det,
                );
                let row3 = $vec4::new(
                    (-c0.y * c3v + c1.y * c1v - c2.y * c0v) * inv_det,
                    (c0.x * c3v - c1.x * c1v + c2.x * c0v) * inv_det,
                    (-c0.w * s3 + c1.w * s1 - c2.w * s0) * inv_det,
                    (c0.z * s3 - c1.z * s1 + c2.z * s0) * inv_det,
                );

                // row* vectors were computed as rows of the inverse, so transpose gives columns.
                Some(Self::from_cols(row0, row1, row2, row3).transpose())
            }

            #[inline]
            pub fn mul_vec4(self, v: $vec4) -> $vec4 {
                self.cols[0] * v.x + self.cols[1] * v.y + self.cols[2] * v.z + self.cols[3] * v.w
            }

            #[inline]
            pub fn transform_point(self, p: $vec3) -> $vec3 {
                let r = self.mul_vec4(p.extend(1.0));
                if r.w != 0.0 && r.w != 1.0 {
                    r.truncate() / r.w
                } else {
                    r.truncate()
                }
            }

            #[inline]
            pub fn transform_vec(self, v: $vec3) -> $vec3 {
                (self.cols[0] * v.x + self.cols[1] * v.y + self.cols[2] * v.z).truncate()
            }

            #[inline]
            pub fn approx_eq(self, rhs: Self, eps: $scalar) -> bool {
                self.cols[0].approx_eq(rhs.cols[0], eps)
                    && self.cols[1].approx_eq(rhs.cols[1], eps)
                    && self.cols[2].approx_eq(rhs.cols[2], eps)
                    && self.cols[3].approx_eq(rhs.cols[3], eps)
            }
        }

        impl Mul for $name {
            type Output = Self;
            #[inline]
            fn mul(self, rhs: Self) -> Self {
                Self::from_cols(
                    self.mul_vec4(rhs.cols[0]),
                    self.mul_vec4(rhs.cols[1]),
                    self.mul_vec4(rhs.cols[2]),
                    self.mul_vec4(rhs.cols[3]),
                )
            }
        }

        impl Mul<$vec4> for $name {
            type Output = $vec4;
            #[inline]
            fn mul(self, rhs: $vec4) -> $vec4 {
                self.mul_vec4(rhs)
            }
        }
    };
}

impl_mat3!(Mat3, Vec3, f32, 1e-12_f32);
impl_mat3!(DMat3, DVec3, f64, 1e-24_f64);
impl_mat4!(Mat4, Mat3, Vec3, Vec4, f32, 1e-12_f32);
impl_mat4!(DMat4, DMat3, DVec3, DVec4, f64, 1e-24_f64);
