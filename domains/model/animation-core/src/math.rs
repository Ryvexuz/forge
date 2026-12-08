//! 3D math primitives for skeletal animation: vectors, quaternions, transforms, and 4x4 matrices.

use crate::AnimError;

/// Three-component 64-bit floating-point vector.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Vec3 {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

impl Vec3 {
    pub const ZERO: Self = Self {
        x: 0.0,
        y: 0.0,
        z: 0.0,
    };
    pub const ONE: Self = Self {
        x: 1.0,
        y: 1.0,
        z: 1.0,
    };

    pub const fn new(x: f64, y: f64, z: f64) -> Self {
        Self { x, y, z }
    }

    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite() && self.z.is_finite()
    }

    pub fn dot(self, other: Self) -> f64 {
        self.x * other.x + self.y * other.y + self.z * other.z
    }

    pub fn cross(self, other: Self) -> Self {
        Self {
            x: self.y * other.z - self.z * other.y,
            y: self.z * other.x - self.x * other.z,
            z: self.x * other.y - self.y * other.x,
        }
    }

    pub fn length_sq(self) -> f64 {
        self.dot(self)
    }

    pub fn length(self) -> f64 {
        self.length_sq().sqrt()
    }

    pub fn distance(self, other: Self) -> f64 {
        (self - other).length()
    }

    pub fn normalized_or(self, fallback: Self) -> Self {
        let len = self.length();
        if len > 1e-12 {
            self / len
        } else {
            fallback
        }
    }

    pub fn lerp(self, other: Self, t: f64) -> Self {
        Self {
            x: self.x + (other.x - self.x) * t,
            y: self.y + (other.y - self.y) * t,
            z: self.z + (other.z - self.z) * t,
        }
    }
}

impl std::ops::Add for Vec3 {
    type Output = Self;
    fn add(self, rhs: Self) -> Self {
        Self::new(self.x + rhs.x, self.y + rhs.y, self.z + rhs.z)
    }
}

impl std::ops::Sub for Vec3 {
    type Output = Self;
    fn sub(self, rhs: Self) -> Self {
        Self::new(self.x - rhs.x, self.y - rhs.y, self.z - rhs.z)
    }
}

impl std::ops::Neg for Vec3 {
    type Output = Self;
    fn neg(self) -> Self {
        Self::new(-self.x, -self.y, -self.z)
    }
}

impl std::ops::Mul<f64> for Vec3 {
    type Output = Self;
    fn mul(self, rhs: f64) -> Self {
        Self::new(self.x * rhs, self.y * rhs, self.z * rhs)
    }
}

impl std::ops::Div<f64> for Vec3 {
    type Output = Self;
    fn div(self, rhs: f64) -> Self {
        Self::new(self.x / rhs, self.y / rhs, self.z / rhs)
    }
}

/// Unit quaternion stored in `[x, y, z, w]` layout (matching glTF).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Quat {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub w: f64,
}

impl Quat {
    pub const IDENTITY: Self = Self {
        x: 0.0,
        y: 0.0,
        z: 0.0,
        w: 1.0,
    };

    pub const fn new(x: f64, y: f64, z: f64, w: f64) -> Self {
        Self { x, y, z, w }
    }

    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite() && self.z.is_finite() && self.w.is_finite()
    }

    pub fn dot(self, other: Self) -> f64 {
        self.x * other.x + self.y * other.y + self.z * other.z + self.w * other.w
    }

    pub fn length(self) -> f64 {
        self.dot(self).sqrt()
    }

    pub fn normalized(self) -> Self {
        let len = self.length();
        if len > 1e-12 {
            Self::new(self.x / len, self.y / len, self.z / len, self.w / len)
        } else {
            Self::IDENTITY
        }
    }

    pub fn conjugate(self) -> Self {
        Self::new(-self.x, -self.y, -self.z, self.w)
    }

    pub fn negated(self) -> Self {
        Self::new(-self.x, -self.y, -self.z, -self.w)
    }

    pub fn mul_quat(self, rhs: Self) -> Self {
        Self {
            x: self.w * rhs.x + self.x * rhs.w + self.y * rhs.z - self.z * rhs.y,
            y: self.w * rhs.y - self.x * rhs.z + self.y * rhs.w + self.z * rhs.x,
            z: self.w * rhs.z + self.x * rhs.y - self.y * rhs.x + self.z * rhs.w,
            w: self.w * rhs.w - self.x * rhs.x - self.y * rhs.y - self.z * rhs.z,
        }
    }

    pub fn rotate_vec3(self, v: Vec3) -> Vec3 {
        let u = Vec3::new(self.x, self.y, self.z);
        let s = self.w;
        u * (2.0 * u.dot(v)) + v * (s * s - u.dot(u)) + u.cross(v) * (2.0 * s)
    }

    pub fn from_axis_angle(axis: Vec3, angle_rad: f64) -> Self {
        let unit = axis.normalized_or(Vec3::new(0.0, 0.0, 1.0));
        let half = 0.5 * angle_rad;
        let (s, c) = half.sin_cos();
        Self::new(unit.x * s, unit.y * s, unit.z * s, c).normalized()
    }

    /// Returns the shortest rotation mapping unit direction `from` onto unit direction `to`.
    pub fn from_rotation_arc(from: Vec3, to: Vec3) -> Self {
        let a = from.normalized_or(Vec3::new(0.0, 1.0, 0.0));
        let b = to.normalized_or(Vec3::new(0.0, 1.0, 0.0));
        let d = a.dot(b);
        if d > 0.999_999_999 {
            return Self::IDENTITY;
        }
        if d < -0.999_999_999 {
            let ortho = if a.x.abs() < 0.9 {
                Vec3::new(1.0, 0.0, 0.0)
            } else {
                Vec3::new(0.0, 1.0, 0.0)
            };
            let axis = a.cross(ortho).normalized_or(Vec3::new(0.0, 0.0, 1.0));
            return Self::from_axis_angle(axis, std::f64::consts::PI);
        }
        let c = a.cross(b);
        Self::new(c.x, c.y, c.z, 1.0 + d).normalized()
    }

    /// Shortest-path spherical linear interpolation between normalized quaternions.
    pub fn slerp(a: Self, b: Self, t: f64) -> Self {
        let mut q0 = a.normalized();
        let mut q1 = b.normalized();
        let mut dot = q0.dot(q1);
        if dot < 0.0 {
            q1 = q1.negated();
            dot = -dot;
        }
        dot = dot.min(1.0);
        if t <= 0.0 {
            return q0;
        }
        if t >= 1.0 {
            return q1;
        }
        if dot > 0.999_995 {
            return Self::new(
                q0.x + (q1.x - q0.x) * t,
                q0.y + (q1.y - q0.y) * t,
                q0.z + (q1.z - q0.z) * t,
                q0.w + (q1.w - q0.w) * t,
            )
            .normalized();
        }
        let theta = dot.acos();
        let sin_theta = theta.sin();
        let w0 = ((1.0 - t) * theta).sin() / sin_theta;
        let w1 = (t * theta).sin() / sin_theta;
        q0 = Self::new(
            q0.x * w0 + q1.x * w1,
            q0.y * w0 + q1.y * w1,
            q0.z * w0 + q1.z * w1,
            q0.w * w0 + q1.w * w1,
        );
        q0.normalized()
    }

    /// Unsigned geodesic angle between two unit orientations in `[0, pi]` radians.
    pub fn angle_between(self, other: Self) -> f64 {
        let a = self.normalized();
        let b = other.normalized();
        2.0 * a.dot(b).abs().min(1.0).acos()
    }
}

impl std::ops::Mul for Quat {
    type Output = Self;
    fn mul(self, rhs: Self) -> Self {
        self.mul_quat(rhs)
    }
}

/// Column-major 4x4 affine/homogeneous transform matrix.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Mat4 {
    pub cols: [[f64; 4]; 4],
}

impl Mat4 {
    pub const IDENTITY: Self = Self {
        cols: [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ],
    };

    pub fn from_trs(t: Vec3, r: Quat, s: Vec3) -> Self {
        let q = r.normalized();
        let xx = q.x * q.x;
        let yy = q.y * q.y;
        let zz = q.z * q.z;
        let xy = q.x * q.y;
        let xz = q.x * q.z;
        let yz = q.y * q.z;
        let wx = q.w * q.x;
        let wy = q.w * q.y;
        let wz = q.w * q.z;

        Self {
            cols: [
                [
                    (1.0 - 2.0 * (yy + zz)) * s.x,
                    2.0 * (xy + wz) * s.x,
                    2.0 * (xz - wy) * s.x,
                    0.0,
                ],
                [
                    2.0 * (xy - wz) * s.y,
                    (1.0 - 2.0 * (xx + zz)) * s.y,
                    2.0 * (yz + wx) * s.y,
                    0.0,
                ],
                [
                    2.0 * (xz + wy) * s.z,
                    2.0 * (yz - wx) * s.z,
                    (1.0 - 2.0 * (xx + yy)) * s.z,
                    0.0,
                ],
                [t.x, t.y, t.z, 1.0],
            ],
        }
    }

    pub fn mul_mat(self, rhs: Self) -> Self {
        let mut out = [[0.0; 4]; 4];
        for (c, out_col) in out.iter_mut().enumerate() {
            for r in 0..4 {
                out_col[r] = self.cols[0][r] * rhs.cols[c][0]
                    + self.cols[1][r] * rhs.cols[c][1]
                    + self.cols[2][r] * rhs.cols[c][2]
                    + self.cols[3][r] * rhs.cols[c][3];
            }
        }
        Self { cols: out }
    }

    pub fn transform_point(self, p: Vec3) -> Vec3 {
        Vec3::new(
            self.cols[0][0] * p.x + self.cols[1][0] * p.y + self.cols[2][0] * p.z + self.cols[3][0],
            self.cols[0][1] * p.x + self.cols[1][1] * p.y + self.cols[2][1] * p.z + self.cols[3][1],
            self.cols[0][2] * p.x + self.cols[1][2] * p.y + self.cols[2][2] * p.z + self.cols[3][2],
        )
    }

    pub fn translation(self) -> Vec3 {
        Vec3::new(self.cols[3][0], self.cols[3][1], self.cols[3][2])
    }

    /// Extracts rotation quaternion assuming uniform/positive basis axes.
    pub fn to_rotation_quat(self) -> Quat {
        let c0 = Vec3::new(self.cols[0][0], self.cols[0][1], self.cols[0][2])
            .normalized_or(Vec3::new(1.0, 0.0, 0.0));
        let c1 = Vec3::new(self.cols[1][0], self.cols[1][1], self.cols[1][2])
            .normalized_or(Vec3::new(0.0, 1.0, 0.0));
        let c2 = Vec3::new(self.cols[2][0], self.cols[2][1], self.cols[2][2])
            .normalized_or(Vec3::new(0.0, 0.0, 1.0));
        let trace = c0.x + c1.y + c2.z;
        if trace > 0.0 {
            let s = 2.0 * (trace + 1.0).sqrt();
            Quat::new((c1.z - c2.y) / s, (c2.x - c0.z) / s, (c0.y - c1.x) / s, 0.25 * s)
                .normalized()
        } else if c0.x > c1.y && c0.x > c2.z {
            let s = 2.0 * (1.0 + c0.x - c1.y - c2.z).sqrt();
            Quat::new(0.25 * s, (c1.x + c0.y) / s, (c2.x + c0.z) / s, (c1.z - c2.y) / s)
                .normalized()
        } else if c1.y > c2.z {
            let s = 2.0 * (1.0 + c1.y - c0.x - c2.z).sqrt();
            Quat::new((c1.x + c0.y) / s, 0.25 * s, (c2.y + c1.z) / s, (c2.x - c0.z) / s)
                .normalized()
        } else {
            let s = 2.0 * (1.0 + c2.z - c0.x - c1.y).sqrt();
            Quat::new((c2.x + c0.z) / s, (c2.y + c1.z) / s, 0.25 * s, (c0.y - c1.x) / s)
                .normalized()
        }
    }

    pub fn inverse(self) -> Result<Self, AnimError> {
        let mut aug = [[0.0f64; 8]; 4];
        for r in 0..4 {
            for c in 0..4 {
                aug[r][c] = self.cols[c][r];
            }
            aug[r][4 + r] = 1.0;
        }
        for col in 0..4 {
            let mut pivot = col;
            let mut best = aug[col][col].abs();
            for (r, row) in aug.iter().enumerate().skip(col + 1) {
                if row[col].abs() > best {
                    best = row[col].abs();
                    pivot = r;
                }
            }
            if best < 1e-14 || !best.is_finite() {
                return Err(AnimError::InvalidInput("singular transform matrix".into()));
            }
            aug.swap(col, pivot);
            let inv_diag = 1.0 / aug[col][col];
            for entry in &mut aug[col] {
                *entry *= inv_diag;
            }
            let pivot_row = aug[col];
            for (r, row) in aug.iter_mut().enumerate() {
                if r == col {
                    continue;
                }
                let factor = row[col];
                for (dst, &src) in row.iter_mut().zip(pivot_row.iter()) {
                    *dst -= factor * src;
                }
            }
        }
        let mut out = [[0.0f64; 4]; 4];
        for c in 0..4 {
            for r in 0..4 {
                out[c][r] = aug[r][4 + c];
            }
        }
        Ok(Self { cols: out })
    }
}

impl std::ops::Mul for Mat4 {
    type Output = Self;
    fn mul(self, rhs: Self) -> Self {
        self.mul_mat(rhs)
    }
}

/// Decomposed local joint transform (translation, unit rotation, scale).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Transform {
    pub translation: Vec3,
    pub rotation: Quat,
    pub scale: Vec3,
}

impl Default for Transform {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Transform {
    pub const IDENTITY: Self = Self {
        translation: Vec3::ZERO,
        rotation: Quat::IDENTITY,
        scale: Vec3::ONE,
    };

    pub fn to_matrix(self) -> Mat4 {
        Mat4::from_trs(self.translation, self.rotation, self.scale)
    }

    pub fn lerp(self, other: Self, t: f64) -> Self {
        Self {
            translation: self.translation.lerp(other.translation, t),
            rotation: Quat::slerp(self.rotation, other.rotation, t),
            scale: self.scale.lerp(other.scale, t),
        }
    }
}
