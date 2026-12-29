//! Hamilton quaternions in `f32` (`Quat`) and `f64` (`DQuat`).

use crate::mat::{DMat3, DMat4, Mat3, Mat4};
use crate::vec::{DVec3, Vec3};
use core::ops::{Mul, Neg};

macro_rules! impl_quat {
    ($name:ident, $vec3:ident, $mat3:ident, $mat4:ident, $scalar:ty, $dot_thresh:expr, $pi_half:expr) => {
        #[derive(Debug, Clone, Copy, PartialEq)]
        #[repr(C)]
        pub struct $name {
            pub w: $scalar,
            pub x: $scalar,
            pub y: $scalar,
            pub z: $scalar,
        }

        impl Default for $name {
            fn default() -> Self {
                Self::IDENTITY
            }
        }

        impl $name {
            pub const IDENTITY: Self = Self {
                w: 1.0,
                x: 0.0,
                y: 0.0,
                z: 0.0,
            };

            #[inline]
            pub const fn new(w: $scalar, x: $scalar, y: $scalar, z: $scalar) -> Self {
                Self { w, x, y, z }
            }

            /// Construct from `[x, y, z, w]` without normalizing.
            #[inline]
            pub const fn from_xyzw(xyzw: [$scalar; 4]) -> Self {
                Self {
                    w: xyzw[3],
                    x: xyzw[0],
                    y: xyzw[1],
                    z: xyzw[2],
                }
            }

            /// Return components in `[x, y, z, w]` order.
            #[inline]
            pub const fn to_xyzw(self) -> [$scalar; 4] {
                [self.x, self.y, self.z, self.w]
            }

            #[inline]
            pub fn from_axis_angle(axis: $vec3, angle_rad: $scalar) -> Self {
                let n = axis.normalize();
                if n.length_sq() == 0.0 {
                    return Self::IDENTITY;
                }
                let half = 0.5 * angle_rad;
                let (s, c) = half.sin_cos();
                Self::new(c, n.x * s, n.y * s, n.z * s).normalize()
            }

            /// Intrinsic/extrinsic XYZ Euler angles (apply X, then Y, then Z: q = qz * qy * qx).
            pub fn from_euler_xyz(rx: $scalar, ry: $scalar, rz: $scalar) -> Self {
                let (sx, cx) = (0.5 * rx).sin_cos();
                let (sy, cy) = (0.5 * ry).sin_cos();
                let (sz, cz) = (0.5 * rz).sin_cos();
                Self::new(
                    cx * cy * cz + sx * sy * sz,
                    sx * cy * cz - cx * sy * sz,
                    cx * sy * cz + sx * cy * sz,
                    cx * cy * sz - sx * sy * cz,
                )
                .normalize()
            }

            /// The angles that [`Self::from_euler_xyz`] makes this turn of.
            pub fn to_euler_xyz(self) -> ($scalar, $scalar, $scalar) {
                let q = self.normalize();
                let sinr_cosp = 2.0 * (q.w * q.x + q.y * q.z);
                let cosr_cosp = 1.0 - 2.0 * (q.x * q.x + q.y * q.y);
                let rx = sinr_cosp.atan2(cosr_cosp);

                let sinp = (2.0 * (q.w * q.y - q.z * q.x)).clamp(-1.0, 1.0);
                let ry = if sinp.abs() >= 1.0 {
                    sinp.signum() * $pi_half
                } else {
                    sinp.asin()
                };

                let siny_cosp = 2.0 * (q.w * q.z + q.x * q.y);
                let cosy_cosp = 1.0 - 2.0 * (q.y * q.y + q.z * q.z);
                let rz = siny_cosp.atan2(cosy_cosp);

                if sinp.abs() < 1.0 - 1e-5 {
                    return (rx, ry, rz);
                }
                // With y at a right angle, x and z turn around the same line, and the terms above are all close to
                // nothing. These are not. Each pair is the sine and cosine of half of x - z and of half of x + z,
                // times how far y is from -90 and from 90 degrees.
                let (less, more) = ((q.x - q.z, q.w + q.y), (q.x + q.z, q.w - q.y));
                let (below, above) = (less.0.hypot(less.1), more.0.hypot(more.1));
                let ry = 2.0 * below.atan2(above) - $pi_half;
                let [less, more] = [less, more].map(|(sin, cos)| 2.0 * sin.atan2(cos));
                // At the angle itself only one of them says something, and x may do all of it.
                let (rx, rz) = if below.min(above) < 1e-6 {
                    (if above < below { less } else { more }, 0.0)
                } else {
                    (0.5 * (more + less), 0.5 * (more - less))
                };
                // Within half a turn either way, as the angles above.
                let within = |angle: $scalar| {
                    if angle.abs() > 2.0 * $pi_half {
                        angle - (4.0 * $pi_half).copysign(angle)
                    } else {
                        angle
                    }
                };
                (within(rx), ry, within(rz))
            }

            /// Of the two ways to say a turn in angles around X, Y and Z the one with less turning. What stands upright
            /// and faces backwards is turned around Y alone, where [`Self::to_euler_xyz`] turns it over twice.
            pub fn to_least_euler_xyz(self) -> ($scalar, $scalar, $scalar) {
                let half = 2.0 * $pi_half;
                let one = self.to_euler_xyz();
                let around = |angle: $scalar| if angle > 0.0 { angle - half } else { angle + half };
                let other = (around(one.0), half.copysign(one.1) - one.1, around(one.2));
                let much = |(x, y, z): ($scalar, $scalar, $scalar)| x.abs() + y.abs() + z.abs();
                if much(other) < much(one) - 1e-6 { other } else { one }
            }

            pub fn from_mat3(m: $mat3) -> Self {
                let m00 = m.cols[0].x;
                let m10 = m.cols[0].y;
                let m20 = m.cols[0].z;
                let m01 = m.cols[1].x;
                let m11 = m.cols[1].y;
                let m21 = m.cols[1].z;
                let m02 = m.cols[2].x;
                let m12 = m.cols[2].y;
                let m22 = m.cols[2].z;
                let trace = m00 + m11 + m22;
                let q = if trace > 0.0 {
                    let s = (trace + 1.0).sqrt() * 2.0;
                    Self::new(0.25 * s, (m21 - m12) / s, (m02 - m20) / s, (m10 - m01) / s)
                } else if m00 > m11 && m00 > m22 {
                    let s = (1.0 + m00 - m11 - m22).sqrt() * 2.0;
                    Self::new((m21 - m12) / s, 0.25 * s, (m01 + m10) / s, (m02 + m20) / s)
                } else if m11 > m22 {
                    let s = (1.0 + m11 - m00 - m22).sqrt() * 2.0;
                    Self::new((m02 - m20) / s, (m01 + m10) / s, 0.25 * s, (m12 + m21) / s)
                } else {
                    let s = (1.0 + m22 - m00 - m11).sqrt() * 2.0;
                    Self::new((m10 - m01) / s, (m02 + m20) / s, (m12 + m21) / s, 0.25 * s)
                };
                q.normalize()
            }

            #[inline]
            pub fn is_finite(self) -> bool {
                self.w.is_finite()
                    && self.x.is_finite()
                    && self.y.is_finite()
                    && self.z.is_finite()
            }

            #[inline]
            pub fn dot(self, rhs: Self) -> $scalar {
                self.w * rhs.w + self.x * rhs.x + self.y * rhs.y + self.z * rhs.z
            }

            #[inline]
            pub fn norm_sq(self) -> $scalar {
                self.dot(self)
            }

            #[inline]
            pub fn norm(self) -> $scalar {
                self.norm_sq().sqrt()
            }

            #[inline]
            pub fn normalize(self) -> Self {
                let n = self.norm();
                if n > 0.0 {
                    Self::new(self.w / n, self.x / n, self.y / n, self.z / n)
                } else {
                    Self::IDENTITY
                }
            }

            #[inline]
            pub fn try_normalize(self, eps: $scalar) -> Option<Self> {
                let n = self.norm();
                if n.is_finite() && n > eps {
                    Some(Self::new(self.w / n, self.x / n, self.y / n, self.z / n))
                } else {
                    None
                }
            }

            /// Normalize using `1.0 / norm_sq().sqrt()`, returning `IDENTITY` if non-finite or
            /// `norm_sq <= min_norm_sq`.
            #[inline]
            pub fn normalize_or_identity(self, min_norm_sq: $scalar) -> Self {
                let n2 = self.norm_sq();
                if !n2.is_finite() || n2 <= min_norm_sq {
                    Self::IDENTITY
                } else {
                    let inv = 1.0 / n2.sqrt();
                    Self::new(self.w * inv, self.x * inv, self.y * inv, self.z * inv)
                }
            }

            /// Shortest-arc axis-angle `(axis, angle_rad)` in `[0, pi]`.
            #[inline]
            pub fn to_axis_angle(self, min_norm_sq: $scalar) -> ($vec3, $scalar) {
                let mut u = self.normalize_or_identity(min_norm_sq);
                if u.w < 0.0 {
                    u = -u;
                }
                let v = $vec3::new(u.x, u.y, u.z);
                let v_len = v.length();
                let angle = 2.0 * v_len.atan2(u.w);
                if v_len > 1e-14 as $scalar {
                    (v * (1.0 / v_len), angle)
                } else {
                    ($vec3::Y, 0.0)
                }
            }

            /// Unsigned geodesic angular distance in `[0, pi]` between unit orientations.
            #[inline]
            pub fn angular_distance(self, rhs: Self) -> $scalar {
                let d = self.dot(rhs).abs().clamp(0.0, 1.0);
                2.0 * d.acos()
            }

            #[inline]
            pub fn conjugate(self) -> Self {
                Self::new(self.w, -self.x, -self.y, -self.z)
            }

            #[inline]
            pub fn inverse(self) -> Self {
                let n2 = self.norm_sq();
                if n2 > 0.0 {
                    let c = self.conjugate();
                    Self::new(c.w / n2, c.x / n2, c.y / n2, c.z / n2)
                } else {
                    Self::IDENTITY
                }
            }

            #[inline]
            pub fn rotate_vec(self, v: $vec3) -> $vec3 {
                let u = $vec3::new(self.x, self.y, self.z);
                let t = u.cross(v) * 2.0;
                v + t * self.w + u.cross(t)
            }

            pub fn slerp(self, mut rhs: Self, t: $scalar) -> Self {
                let a = self.normalize();
                rhs = rhs.normalize();
                let mut dot = a.dot(rhs);
                if dot < 0.0 {
                    rhs = -rhs;
                    dot = -dot;
                }
                if dot > $dot_thresh {
                    return Self::new(
                        a.w + (rhs.w - a.w) * t,
                        a.x + (rhs.x - a.x) * t,
                        a.y + (rhs.y - a.y) * t,
                        a.z + (rhs.z - a.z) * t,
                    )
                    .normalize();
                }
                let theta = dot.clamp(-1.0, 1.0).acos();
                let sin_theta = theta.sin();
                let s0 = ((1.0 - t) * theta).sin() / sin_theta;
                let s1 = (t * theta).sin() / sin_theta;
                Self::new(
                    a.w * s0 + rhs.w * s1,
                    a.x * s0 + rhs.x * s1,
                    a.y * s0 + rhs.y * s1,
                    a.z * s0 + rhs.z * s1,
                )
                .normalize()
            }

            #[inline]
            pub fn to_mat3(self) -> $mat3 {
                let q = self.normalize();
                let (w, x, y, z) = (q.w, q.x, q.y, q.z);
                let xx = x * x;
                let yy = y * y;
                let zz = z * z;
                let xy = x * y;
                let xz = x * z;
                let yz = y * z;
                let wx = w * x;
                let wy = w * y;
                let wz = w * z;

                $mat3::from_cols(
                    $vec3::new(1.0 - 2.0 * (yy + zz), 2.0 * (xy + wz), 2.0 * (xz - wy)),
                    $vec3::new(2.0 * (xy - wz), 1.0 - 2.0 * (xx + zz), 2.0 * (yz + wx)),
                    $vec3::new(2.0 * (xz + wy), 2.0 * (yz - wx), 1.0 - 2.0 * (xx + yy)),
                )
            }

            #[inline]
            pub fn to_mat4(self) -> $mat4 {
                $mat4::from_mat3_translation(self.to_mat3(), $vec3::ZERO)
            }

            /// Compare orientation equivalence (q and -q represent the same rotation).
            #[inline]
            pub fn approx_eq_rotation(self, rhs: Self, eps: $scalar) -> bool {
                let a = self.normalize();
                let b = rhs.normalize();
                let d_pos = (a.w - b.w).abs().max((a.x - b.x).abs()).max((a.y - b.y).abs()).max((a.z - b.z).abs());
                let d_neg = (a.w + b.w).abs().max((a.x + b.x).abs()).max((a.y + b.y).abs()).max((a.z + b.z).abs());
                d_pos.min(d_neg) <= eps
            }
        }

        impl Mul for $name {
            type Output = Self;
            #[inline]
            fn mul(self, rhs: Self) -> Self {
                Self::new(
                    self.w * rhs.w - self.x * rhs.x - self.y * rhs.y - self.z * rhs.z,
                    self.w * rhs.x + self.x * rhs.w + self.y * rhs.z - self.z * rhs.y,
                    self.w * rhs.y - self.x * rhs.z + self.y * rhs.w + self.z * rhs.x,
                    self.w * rhs.z + self.x * rhs.y - self.y * rhs.x + self.z * rhs.w,
                )
            }
        }

        impl Neg for $name {
            type Output = Self;
            #[inline]
            fn neg(self) -> Self {
                Self::new(-self.w, -self.x, -self.y, -self.z)
            }
        }
    };
}

impl_quat!(Quat, Vec3, Mat3, Mat4, f32, 0.9995_f32, core::f32::consts::FRAC_PI_2);
impl_quat!(DQuat, DVec3, DMat3, DMat4, f64, 0.9999995_f64, core::f64::consts::FRAC_PI_2);

impl Quat {
    /// Construct a unit `Quat` from `[x, y, z, w]` normalizing in `f64` to avoid `f32`
    /// overflow/underflow; returns `None` for zero or non-finite inputs.
    pub fn from_xyzw_f64_normalized(x: f32, y: f32, z: f32, w: f32) -> Option<Self> {
        let values = [x, y, z, w];
        if !values.iter().all(|v| v.is_finite()) {
            return None;
        }
        let length = values
            .iter()
            .map(|&v| f64::from(v).powi(2))
            .sum::<f64>()
            .sqrt();
        if length == 0.0 {
            return None;
        }
        let [nx, ny, nz, nw] = values.map(|v| (f64::from(v) / length) as f32);
        Some(Self::new(nw, nx, ny, nz))
    }
}
