use foundation::mat::DRowMat3;
use foundation::transform::DSe3;
use foundation::vec::DVec3;

use crate::error::AsmError;

pub type Vec2 = [f64; 2];
pub type Vec3 = [f64; 3];
pub type Mat3 = [[f64; 3]; 3];

pub const MAT3_IDENTITY: Mat3 = DRowMat3::IDENTITY.m;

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
    DVec3::from_array(a).dot(DVec3::from_array(b))
}

#[inline]
pub fn cross3(a: Vec3, b: Vec3) -> Vec3 {
    DVec3::from_array(a)
        .cross(DVec3::from_array(b))
        .to_array()
}

#[inline]
pub fn add3(a: Vec3, b: Vec3) -> Vec3 {
    (DVec3::from_array(a) + DVec3::from_array(b)).to_array()
}

#[inline]
pub fn sub3(a: Vec3, b: Vec3) -> Vec3 {
    (DVec3::from_array(a) - DVec3::from_array(b)).to_array()
}

#[inline]
pub fn scale3(a: Vec3, s: f64) -> Vec3 {
    (DVec3::from_array(a) * s).to_array()
}

#[inline]
pub fn norm3(a: Vec3) -> f64 {
    DVec3::from_array(a).length()
}

pub fn normalize3(v: Vec3, context: &str) -> Result<Vec3, AsmError> {
    let v = check_vec3_finite(v, context)?;
    let dv = DVec3::from_array(v);
    let n = dv.length();
    if !n.is_finite() || n < 1e-12 {
        return Err(AsmError::DegenerateGeometry {
            detail: format!("{context}: zero or near-zero vector norm ({n:.3e})"),
        });
    }
    Ok((dv / n).to_array())
}

pub fn mat3_mul(a: &Mat3, b: &Mat3) -> Mat3 {
    DRowMat3::from_rows(*a)
        .mul(&DRowMat3::from_rows(*b))
        .to_rows()
}

pub fn mat3_mul_vec(m: &Mat3, v: Vec3) -> Vec3 {
    DRowMat3::from_rows(*m)
        .mul_vec(DVec3::from_array(v))
        .to_array()
}

pub fn mat3_transpose(m: &Mat3) -> Mat3 {
    DRowMat3::from_rows(*m).transpose().to_rows()
}

pub fn mat3_det(m: &Mat3) -> f64 {
    DRowMat3::from_rows(*m).determinant()
}

pub fn orthonormalize_mat3(m: &Mat3) -> Result<Mat3, AsmError> {
    for (i, row) in m.iter().enumerate() {
        check_vec3_finite(*row, &format!("orthonormalize row {i}"))?;
    }
    if let Some(ortho) = DRowMat3::from_rows(*m).orthonormalize(1e-12) {
        return Ok(ortho.to_rows());
    }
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
    let (u, v) = DVec3::from_array(n_unit).orthonormal_perp_pair(0.9);
    let u_arr = check_vec3_finite(u.to_array(), "canonical_tangent_basis u")?;
    let v_arr = check_vec3_finite(v.to_array(), "canonical_tangent_basis v")?;
    if norm3(u_arr) < 1e-12 || norm3(v_arr) < 1e-12 {
        return Err(AsmError::DegenerateGeometry {
            detail: "canonical_tangent_basis: degenerate tangent basis".to_string(),
        });
    }
    Ok((u_arr, v_arr))
}

pub fn rodrigues_rotate(v: Vec3, axis_unit: Vec3, angle_rad: f64) -> Vec3 {
    DVec3::from_array(v)
        .rodrigues_rotate(DVec3::from_array(axis_unit), angle_rad)
        .to_array()
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Se3 {
    pub rotation: Mat3,
    pub translation: Vec3,
}

impl Se3 {
    #[inline]
    fn to_dse3(self) -> DSe3 {
        DSe3 {
            rotation: DRowMat3::from_rows(self.rotation),
            translation: DVec3::from_array(self.translation),
        }
    }

    #[inline]
    fn from_dse3(se3: DSe3) -> Self {
        Self {
            rotation: se3.rotation.to_rows(),
            translation: se3.translation.to_array(),
        }
    }

    pub fn identity() -> Self {
        Self::from_dse3(DSe3::IDENTITY)
    }

    pub fn from_translation(t: Vec3) -> Self {
        Self::from_dse3(DSe3::from_translation(DVec3::from_array(t)))
    }

    pub fn from_axis_angle(
        axis: Vec3,
        angle_rad: f64,
        translation: Vec3,
    ) -> Result<Self, AsmError> {
        let angle = check_finite_f64(angle_rad, "Se3::from_axis_angle angle_rad")?;
        let t = check_vec3_finite(translation, "Se3::from_axis_angle translation")?;
        let u = normalize3(axis, "Se3::from_axis_angle axis")?;
        let se3 = DSe3::from_axis_angle(DVec3::from_array(u), angle, DVec3::from_array(t))
            .map_err(|err| AsmError::DegenerateGeometry {
                detail: format!("Se3::from_axis_angle: {err}"),
            })?;
        Ok(Self::from_dse3(se3))
    }

    pub fn exp(twist: [f64; 6]) -> Result<Self, AsmError> {
        for (idx, &val) in twist.iter().enumerate() {
            check_finite_f64(val, &format!("Se3::exp twist[{idx}]"))?;
        }
        let se3 = DSe3::exp(twist).map_err(|err| AsmError::DegenerateGeometry {
            detail: format!("Se3::exp: {err}"),
        })?;
        Ok(Self::from_dse3(se3))
    }

    pub fn compose(&self, other: &Self) -> Self {
        Self::from_dse3(self.to_dse3().compose(&other.to_dse3()))
    }

    pub fn inverse(&self) -> Self {
        Self::from_dse3(self.to_dse3().inverse())
    }

    pub fn transform_point(&self, p: Vec3) -> Vec3 {
        self.to_dse3()
            .transform_point(DVec3::from_array(p))
            .to_array()
    }

    pub fn transform_dir(&self, d: Vec3) -> Vec3 {
        self.to_dse3()
            .transform_dir(DVec3::from_array(d))
            .to_array()
    }

    pub fn validate(&self) -> Result<(), AsmError> {
        for (i, row) in self.rotation.iter().enumerate() {
            for (j, &val) in row.iter().enumerate() {
                check_finite_f64(val, &format!("Se3.rotation[{i}][{j}]"))?;
            }
        }
        check_vec3_finite(self.translation, "Se3.translation")?;
        self.to_dse3()
            .validate(1e-9)
            .map_err(|err| AsmError::DegenerateGeometry {
                detail: format!("Se3 validation failed: {err}"),
            })
    }
}
