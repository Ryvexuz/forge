use crate::error::AsmError;

pub type Vec2 = [f64; 2];
pub type Vec3 = [f64; 3];
pub type Mat3 = [[f64; 3]; 3];

pub const MAT3_IDENTITY: Mat3 = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

#[inline]
pub fn check_finite_f64(v: f64, context: &str) -> Result<f64, AsmError> {
    if !v.is_finite() {
        return Err(AsmError::NonFinite {
            context: format!("{context}: {v}"),
        });
    }
    Ok(if v == 0.0 { 0.0 } else { v })
}

#[inline]
pub fn check_vec3_finite(v: Vec3, context: &str) -> Result<Vec3, AsmError> {
    Ok([
        check_finite_f64(v[0], context)?,
        check_finite_f64(v[1], context)?,
        check_finite_f64(v[2], context)?,
    ])
}

#[inline]
pub fn dot3(a: Vec3, b: Vec3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
pub fn cross3(a: Vec3, b: Vec3) -> Vec3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[inline]
pub fn add3(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

#[inline]
pub fn sub3(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

#[inline]
pub fn scale3(a: Vec3, s: f64) -> Vec3 {
    [a[0] * s, a[1] * s, a[2] * s]
}

#[inline]
pub fn norm3(a: Vec3) -> f64 {
    dot3(a, a).sqrt()
}

pub fn normalize3(v: Vec3, context: &str) -> Result<Vec3, AsmError> {
    let v = check_vec3_finite(v, context)?;
    let n = norm3(v);
    if !n.is_finite() || n < 1e-12 {
        return Err(AsmError::DegenerateGeometry {
            detail: format!("{context}: zero or near-zero vector norm ({n:.3e})"),
        });
    }
    Ok([v[0] / n, v[1] / n, v[2] / n])
}

pub fn mat3_mul(a: &Mat3, b: &Mat3) -> Mat3 {
    let mut out = [[0.0; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            out[i][j] = a[i][0] * b[0][j] + a[i][1] * b[1][j] + a[i][2] * b[2][j];
        }
    }
    out
}

pub fn mat3_mul_vec(m: &Mat3, v: Vec3) -> Vec3 {
    [
        m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
        m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
        m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
    ]
}

pub fn mat3_transpose(m: &Mat3) -> Mat3 {
    [
        [m[0][0], m[1][0], m[2][0]],
        [m[0][1], m[1][1], m[2][1]],
        [m[0][2], m[1][2], m[2][2]],
    ]
}

pub fn mat3_det(m: &Mat3) -> f64 {
    m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1])
        - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
        + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0])
}

pub fn orthonormalize_mat3(m: &Mat3) -> Result<Mat3, AsmError> {
    let c0 = normalize3([m[0][0], m[1][0], m[2][0]], "orthonormalize col 0")?;
    let c1_raw = [m[0][1], m[1][1], m[2][1]];
    let proj = dot3(c0, c1_raw);
    let c1 = normalize3(sub3(c1_raw, scale3(c0, proj)), "orthonormalize col 1")?;
    let c2 = normalize3(cross3(c0, c1), "orthonormalize col 2")?;
    Ok([
        [c0[0], c1[0], c2[0]],
        [c0[1], c1[1], c2[1]],
        [c0[2], c1[2], c2[2]],
    ])
}

pub fn canonical_tangent_basis(n: Vec3) -> Result<(Vec3, Vec3), AsmError> {
    let n_unit = normalize3(n, "canonical_tangent_basis")?;
    let e = if n_unit[0].abs() < 0.9 {
        [1.0, 0.0, 0.0]
    } else {
        [0.0, 1.0, 0.0]
    };
    let u = normalize3(cross3(n_unit, e), "canonical_tangent_basis u")?;
    let v = normalize3(cross3(n_unit, u), "canonical_tangent_basis v")?;
    Ok((u, v))
}

pub fn rodrigues_rotate(v: Vec3, axis_unit: Vec3, angle_rad: f64) -> Vec3 {
    let c = angle_rad.cos();
    let s = angle_rad.sin();
    let k_cross_v = cross3(axis_unit, v);
    let k_dot_v = dot3(axis_unit, v);
    add3(
        add3(scale3(v, c), scale3(k_cross_v, s)),
        scale3(axis_unit, (1.0 - c) * k_dot_v),
    )
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Se3 {
    pub rotation: Mat3,
    pub translation: Vec3,
}

impl Se3 {
    pub fn identity() -> Self {
        Self {
            rotation: MAT3_IDENTITY,
            translation: [0.0, 0.0, 0.0],
        }
    }

    pub fn from_translation(t: Vec3) -> Self {
        Self {
            rotation: MAT3_IDENTITY,
            translation: t,
        }
    }

    pub fn from_axis_angle(
        axis: Vec3,
        angle_rad: f64,
        translation: Vec3,
    ) -> Result<Self, AsmError> {
        let angle = check_finite_f64(angle_rad, "Se3::from_axis_angle angle_rad")?;
        let t = check_vec3_finite(translation, "Se3::from_axis_angle translation")?;
        let u = normalize3(axis, "Se3::from_axis_angle axis")?;

        let c = angle.cos();
        let s = angle.sin();
        let omc = 1.0 - c;
        let [ux, uy, uz] = u;

        let rot = [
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
        ];
        let rot = orthonormalize_mat3(&rot)?;
        Ok(Self {
            rotation: rot,
            translation: t,
        })
    }

    pub fn exp(twist: [f64; 6]) -> Result<Self, AsmError> {
        for (idx, &val) in twist.iter().enumerate() {
            check_finite_f64(val, &format!("Se3::exp twist[{idx}]"))?;
        }
        let w = [twist[0], twist[1], twist[2]];
        let v = [twist[3], twist[4], twist[5]];
        let theta2 = dot3(w, w);
        let theta = theta2.sqrt();

        let (a, b, c) = if theta < 1e-4 {
            let t2 = theta2;
            let t4 = t2 * t2;
            (
                1.0 - t2 / 6.0 + t4 / 120.0,
                0.5 - t2 / 24.0 + t4 / 720.0,
                1.0 / 6.0 - t2 / 120.0 + t4 / 5040.0,
            )
        } else {
            let s = theta.sin();
            let cs = theta.cos();
            let a = s / theta;
            let b = (1.0 - cs) / theta2;
            let c = (1.0 - a) / theta2;
            (a, b, c)
        };

        let [wx, wy, wz] = w;
        let w_hat = [[0.0, -wz, wy], [wz, 0.0, -wx], [-wy, wx, 0.0]];
        let w_hat2 = mat3_mul(&w_hat, &w_hat);

        let mut rot = MAT3_IDENTITY;
        let mut v_mat = MAT3_IDENTITY;
        for i in 0..3 {
            for j in 0..3 {
                rot[i][j] += a * w_hat[i][j] + b * w_hat2[i][j];
                v_mat[i][j] += b * w_hat[i][j] + c * w_hat2[i][j];
            }
        }
        let rot = orthonormalize_mat3(&rot)?;
        let translation = mat3_mul_vec(&v_mat, v);

        Ok(Self {
            rotation: rot,
            translation,
        })
    }

    pub fn compose(&self, other: &Self) -> Self {
        let rotation = mat3_mul(&self.rotation, &other.rotation);
        let translation = add3(
            mat3_mul_vec(&self.rotation, other.translation),
            self.translation,
        );
        Self {
            rotation,
            translation,
        }
    }

    pub fn inverse(&self) -> Self {
        let rotation = mat3_transpose(&self.rotation);
        let translation = scale3(mat3_mul_vec(&rotation, self.translation), -1.0);
        Self {
            rotation,
            translation,
        }
    }

    pub fn transform_point(&self, p: Vec3) -> Vec3 {
        add3(mat3_mul_vec(&self.rotation, p), self.translation)
    }

    pub fn transform_dir(&self, d: Vec3) -> Vec3 {
        mat3_mul_vec(&self.rotation, d)
    }

    pub fn validate(&self) -> Result<(), AsmError> {
        for (i, row) in self.rotation.iter().enumerate() {
            for (j, &val) in row.iter().enumerate() {
                check_finite_f64(val, &format!("Se3.rotation[{i}][{j}]"))?;
            }
        }
        check_vec3_finite(self.translation, "Se3.translation")?;

        let rt = mat3_transpose(&self.rotation);
        let rtr = mat3_mul(&rt, &self.rotation);
        let mut max_err = 0.0_f64;
        for (i, row) in rtr.iter().enumerate() {
            for (j, &val) in row.iter().enumerate() {
                let target = if i == j { 1.0 } else { 0.0 };
                max_err = max_err.max((val - target).abs());
            }
        }
        if max_err > 1e-9 {
            return Err(AsmError::DegenerateGeometry {
                detail: format!("Se3 rotation is not orthogonal (||R^T R - I||_inf = {max_err:.3e})"),
            });
        }
        let det = mat3_det(&self.rotation);
        if (det - 1.0).abs() > 1e-9 {
            return Err(AsmError::DegenerateGeometry {
                detail: format!("Se3 rotation determinant must be +1, got {det:.6}"),
            });
        }
        Ok(())
    }
}
