//! Column-major 3x3 and 4x4 matrices in `f32` (`Mat3`, `Mat4`) and `f64` (`DMat3`, `DMat4`).

use crate::quat::Quat;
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
            pub const fn from_rows(rows: [[$scalar; 3]; 3]) -> Self {
                Self::from_cols(
                    $vec3::new(rows[0][0], rows[1][0], rows[2][0]),
                    $vec3::new(rows[0][1], rows[1][1], rows[2][1]),
                    $vec3::new(rows[0][2], rows[1][2], rows[2][2]),
                )
            }

            #[inline]
            pub const fn to_rows(self) -> [[$scalar; 3]; 3] {
                [
                    [self.cols[0].x, self.cols[1].x, self.cols[2].x],
                    [self.cols[0].y, self.cols[1].y, self.cols[2].y],
                    [self.cols[0].z, self.cols[1].z, self.cols[2].z],
                ]
            }

            /// Construct a rotation matrix around unit axis `axis_unit` by `angle_rad` radians.
            pub fn from_axis_angle(axis_unit: $vec3, angle_rad: $scalar) -> Self {
                let (s, c) = angle_rad.sin_cos();
                let omc = 1.0 - c;
                let [ux, uy, uz] = axis_unit.to_array();
                Self::from_rows([
                    [
                        c + ux * ux * omc,
                        ux * uy * omc - uz * s,
                        ux * uz * omc + uy * s,
                    ],
                    [
                        uy * ux * omc + uz * s,
                        c + uy * uy * omc,
                        uy * uz * omc - ux * s,
                    ],
                    [
                        uz * ux * omc - uy * s,
                        uz * uy * omc + ux * s,
                        c + uz * uz * omc,
                    ],
                ])
            }

            /// Gram-Schmidt column orthonormalization; returns `None` if any column collapses.
            pub fn orthonormalize(self, min_norm: $scalar) -> Option<Self> {
                let c0 = self.cols[0].try_normalize(min_norm)?;
                let proj = c0.dot(self.cols[1]);
                let c1 = (self.cols[1] - c0 * proj).try_normalize(min_norm)?;
                let c2 = c0.cross(c1).try_normalize(min_norm)?;
                Some(Self::from_cols(c0, c1, c2))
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
            pub const fn from_rows(rows: [[$scalar; 4]; 4]) -> Self {
                Self::from_cols(
                    $vec4::new(rows[0][0], rows[1][0], rows[2][0], rows[3][0]),
                    $vec4::new(rows[0][1], rows[1][1], rows[2][1], rows[3][1]),
                    $vec4::new(rows[0][2], rows[1][2], rows[2][2], rows[3][2]),
                    $vec4::new(rows[0][3], rows[1][3], rows[2][3], rows[3][3]),
                )
            }

            #[inline]
            pub const fn to_rows(self) -> [[$scalar; 4]; 4] {
                [
                    [self.cols[0].x, self.cols[1].x, self.cols[2].x, self.cols[3].x],
                    [self.cols[0].y, self.cols[1].y, self.cols[2].y, self.cols[3].y],
                    [self.cols[0].z, self.cols[1].z, self.cols[2].z, self.cols[3].z],
                    [self.cols[0].w, self.cols[1].w, self.cols[2].w, self.cols[3].w],
                ]
            }

            /// Right-handed rotation about +Y by `angle` radians (+X turns toward -Z).
            #[inline]
            pub fn rotation_y(angle: $scalar) -> Self {
                let (s, c) = angle.sin_cos();
                Self::from_rows([
                    [c, 0.0, s, 0.0],
                    [0.0, 1.0, 0.0, 0.0],
                    [-s, 0.0, c, 0.0],
                    [0.0, 0.0, 0.0, 1.0],
                ])
            }

            /// Right-handed perspective projection with OpenGL clip-space z in `[-1, 1]`.
            pub fn perspective_rh_no(fov_y_rad: $scalar, aspect: $scalar, z_near: $scalar, z_far: $scalar) -> Self {
                let f = 1.0 / (fov_y_rad * 0.5).tan();
                Self::from_rows([
                    [f / aspect, 0.0, 0.0, 0.0],
                    [0.0, f, 0.0, 0.0],
                    [
                        0.0,
                        0.0,
                        (z_far + z_near) / (z_near - z_far),
                        2.0 * z_far * z_near / (z_near - z_far),
                    ],
                    [0.0, 0.0, -1.0, 0.0],
                ])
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

macro_rules! impl_row_mat3 {
    ($name:ident, $col_mat:ident, $vec3:ident, $scalar:ty) => {
        /// Row-major 3x3 matrix (`m[row][col]`) multiplying column vectors.
        #[derive(Debug, Clone, Copy, PartialEq)]
        #[repr(C)]
        pub struct $name {
            pub m: [[$scalar; 3]; 3],
        }

        impl Default for $name {
            fn default() -> Self {
                Self::IDENTITY
            }
        }

        impl $name {
            pub const IDENTITY: Self = Self {
                m: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            };

            pub const ZERO: Self = Self {
                m: [[0.0; 3]; 3],
            };

            #[inline]
            pub const fn from_rows(m: [[$scalar; 3]; 3]) -> Self {
                Self { m }
            }

            #[inline]
            pub const fn to_rows(self) -> [[$scalar; 3]; 3] {
                self.m
            }

            #[inline]
            pub const fn to_col_major(self) -> $col_mat {
                $col_mat::from_rows(self.m)
            }

            #[inline]
            pub const fn from_col_major(m: $col_mat) -> Self {
                Self { m: m.to_rows() }
            }

            #[inline]
            pub fn mul(&self, o: &Self) -> Self {
                let mut out = [[0.0; 3]; 3];
                for (i, row) in out.iter_mut().enumerate() {
                    for (j, cell) in row.iter_mut().enumerate() {
                        *cell = self.m[i][0] * o.m[0][j]
                            + self.m[i][1] * o.m[1][j]
                            + self.m[i][2] * o.m[2][j];
                    }
                }
                Self { m: out }
            }

            #[inline]
            pub fn mul_vec(&self, v: $vec3) -> $vec3 {
                $vec3::new(
                    self.m[0][0] * v.x + self.m[0][1] * v.y + self.m[0][2] * v.z,
                    self.m[1][0] * v.x + self.m[1][1] * v.y + self.m[1][2] * v.z,
                    self.m[2][0] * v.x + self.m[2][1] * v.y + self.m[2][2] * v.z,
                )
            }

            #[inline]
            pub const fn transpose(&self) -> Self {
                Self {
                    m: [
                        [self.m[0][0], self.m[1][0], self.m[2][0]],
                        [self.m[0][1], self.m[1][1], self.m[2][1]],
                        [self.m[0][2], self.m[1][2], self.m[2][2]],
                    ],
                }
            }

            /// Determinant expanded along the first row.
            #[inline]
            pub fn determinant(&self) -> $scalar {
                let m = &self.m;
                m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1])
                    - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
                    + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0])
            }

            pub fn orthonormalize(&self, min_norm: $scalar) -> Option<Self> {
                let c0 = $vec3::new(self.m[0][0], self.m[1][0], self.m[2][0]).try_normalize(min_norm)?;
                let c1_raw = $vec3::new(self.m[0][1], self.m[1][1], self.m[2][1]);
                let proj = c0.dot(c1_raw);
                let c1 = (c1_raw - c0 * proj).try_normalize(min_norm)?;
                let c2 = c0.cross(c1).try_normalize(min_norm)?;
                Some(Self {
                    m: [
                        [c0.x, c1.x, c2.x],
                        [c0.y, c1.y, c2.y],
                        [c0.z, c1.z, c2.z],
                    ],
                })
            }

            pub fn from_axis_angle(axis_unit: $vec3, angle_rad: $scalar) -> Self {
                Self::from_col_major($col_mat::from_axis_angle(axis_unit, angle_rad))
            }
        }
    };
}

impl_row_mat3!(RowMat3, Mat3, Vec3, f32);
impl_row_mat3!(DRowMat3, DMat3, DVec3, f64);

/// Row-major 4x4 `f32` matrix (`m[row][col]`) multiplying column vectors, preserving exact
/// row-major `f32` evaluation order for right-handed rendering and scene transforms.
#[derive(Debug, Clone, Copy, PartialEq)]
#[repr(C)]
pub struct RowMat4 {
    pub m: [[f32; 4]; 4],
}

impl Default for RowMat4 {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl RowMat4 {
    pub const IDENTITY: Self = Self {
        m: [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ],
    };

    pub const ZERO: Self = Self { m: [[0.0; 4]; 4] };

    #[inline]
    pub const fn from_rows(m: [[f32; 4]; 4]) -> Self {
        Self { m }
    }

    #[inline]
    pub const fn to_rows(self) -> [[f32; 4]; 4] {
        self.m
    }

    #[inline]
    pub const fn to_col_major(self) -> Mat4 {
        Mat4::from_rows(self.m)
    }

    #[inline]
    pub const fn from_col_major(m: Mat4) -> Self {
        Self { m: m.to_rows() }
    }

    /// `self * o`: applying the result applies `o` first, then `self`.
    pub fn mul(&self, o: &Self) -> Self {
        let mut m = [[0.0f32; 4]; 4];
        for (r, row) in m.iter_mut().enumerate() {
            for (c, cell) in row.iter_mut().enumerate() {
                *cell = (0..4).map(|k| self.m[r][k] * o.m[k][c]).sum();
            }
        }
        Self { m }
    }

    #[inline]
    pub fn translation(t: Vec3) -> Self {
        let mut r = Self::IDENTITY;
        r.m[0][3] = t.x;
        r.m[1][3] = t.y;
        r.m[2][3] = t.z;
        r
    }

    /// Rotation about +Y by `angle` radians (right-handed: +X turns toward -Z).
    #[inline]
    pub fn rotation_y(angle: f32) -> Self {
        let (s, c) = angle.sin_cos();
        Self {
            m: [
                [c, 0.0, s, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [-s, 0.0, c, 0.0],
                [0.0, 0.0, 0.0, 1.0],
            ],
        }
    }

    /// Transforms the point `(x, y, z, 1)` and returns `[x, y, z, w]`.
    #[inline]
    pub fn transform_point(&self, p: Vec3) -> [f32; 4] {
        let v = [p.x, p.y, p.z, 1.0];
        let mut out = [0.0f32; 4];
        for (r, o) in out.iter_mut().enumerate() {
            *o = (0..4).map(|k| self.m[r][k] * v[k]).sum();
        }
        out
    }

    /// Transforms a point by an affine matrix (the last row is ignored).
    #[inline]
    pub fn transform_point3(&self, p: Vec3) -> Vec3 {
        let h = self.transform_point(p);
        Vec3::new(h[0], h[1], h[2])
    }

    /// Transforms a direction (translation ignored).
    #[inline]
    pub fn transform_dir(&self, d: Vec3) -> Vec3 {
        let m = &self.m;
        Vec3::new(
            m[0][0] * d.x + m[0][1] * d.y + m[0][2] * d.z,
            m[1][0] * d.x + m[1][1] * d.y + m[1][2] * d.z,
            m[2][0] * d.x + m[2][1] * d.y + m[2][2] * d.z,
        )
    }

    /// View matrix for an eye at `eye` looking at `target`.
    pub fn look_at(eye: Vec3, target: Vec3, up: Vec3) -> Self {
        let f = (target - eye).normalize_recip();
        let s = f.cross(up).normalize_recip();
        let u = s.cross(f);
        Self {
            m: [
                [s.x, s.y, s.z, -s.dot(eye)],
                [u.x, u.y, u.z, -u.dot(eye)],
                [-f.x, -f.y, -f.z, f.dot(eye)],
                [0.0, 0.0, 0.0, 1.0],
            ],
        }
    }

    /// Perspective projection with vertical FOV (radians); clip z runs `-w` (near) to `+w` (far).
    pub fn perspective(fov_y: f32, aspect: f32, near: f32, far: f32) -> Self {
        let f = 1.0 / (fov_y * 0.5).tan();
        Self {
            m: [
                [f / aspect, 0.0, 0.0, 0.0],
                [0.0, f, 0.0, 0.0],
                [
                    0.0,
                    0.0,
                    (far + near) / (near - far),
                    2.0 * far * near / (near - far),
                ],
                [0.0, 0.0, -1.0, 0.0],
            ],
        }
    }

    /// Scale, then rotate, then translate (computed in `f64`). Returns `None` if non-finite.
    pub fn from_trs(t: Vec3, q: Quat, s: Vec3) -> Option<Self> {
        if ![t.x, t.y, t.z, s.x, s.y, s.z].iter().all(|v| v.is_finite()) {
            return None;
        }
        let [x, y, z, w] = q.to_xyzw().map(f64::from);
        if ![x, y, z, w].iter().all(|v| v.is_finite()) {
            return None;
        }
        let rotation = [
            [
                1.0 - 2.0 * (y * y + z * z),
                2.0 * (x * y - z * w),
                2.0 * (x * z + y * w),
            ],
            [
                2.0 * (x * y + z * w),
                1.0 - 2.0 * (x * x + z * z),
                2.0 * (y * z - x * w),
            ],
            [
                2.0 * (x * z - y * w),
                2.0 * (y * z + x * w),
                1.0 - 2.0 * (x * x + y * y),
            ],
        ];
        let mut result = Self::IDENTITY;
        let scales = [s.x, s.y, s.z];
        for (r, row) in rotation.iter().enumerate() {
            for (c, value) in row.iter().enumerate() {
                result.m[r][c] = (value * f64::from(scales[c])) as f32;
            }
        }
        result.m[0][3] = t.x;
        result.m[1][3] = t.y;
        result.m[2][3] = t.z;
        result
            .m
            .iter()
            .flatten()
            .all(|v| v.is_finite())
            .then_some(result)
    }

    /// Inverts the rounded TRS matrix via `f64` Gauss-Jordan elimination; `None` if singular or non-finite.
    pub fn inverse_trs(t: Vec3, q: Quat, s: Vec3) -> Option<Self> {
        let matrix = Self::from_trs(t, q, s)?;
        let mut a = [[0.0_f64; 8]; 4];
        for (r, row) in a.iter_mut().enumerate() {
            for (c, value) in matrix.m[r].iter().enumerate() {
                row[c] = f64::from(*value);
            }
            row[r + 4] = 1.0;
        }
        for c in 0..4 {
            let pivot = (c..4).max_by(|&i, &j| a[i][c].abs().total_cmp(&a[j][c].abs()))?;
            if a[pivot][c] == 0.0 {
                return None;
            }
            a.swap(c, pivot);
            let divisor = a[c][c];
            for value in &mut a[c] {
                *value /= divisor;
            }
            let pivot_row = a[c];
            for (r, row) in a.iter_mut().enumerate() {
                if r != c {
                    let factor = row[c];
                    for (value, pivot_value) in row.iter_mut().zip(pivot_row) {
                        *value -= factor * pivot_value;
                    }
                }
            }
        }
        let mut result = Self::IDENTITY;
        for (row, source) in result.m.iter_mut().zip(a) {
            for (value, source) in row.iter_mut().zip(&source[4..]) {
                *value = *source as f32;
            }
        }
        result
            .m
            .iter()
            .flatten()
            .all(|v| v.is_finite())
            .then_some(result)
    }
}
