use crate::error::CadError;

pub type Vec3 = [f64; 3];
pub type Mat3 = [[f64; 3]; 3];

/// 16-point Gauss-Legendre quadrature nodes on [-1, 1].
pub const GL16_NODES: [f64; 16] = [
    -0.989_400_934_991_649_9,
    -0.944_575_023_073_232_6,
    -0.865_631_202_387_831_8,
    -0.755_404_408_355_003,
    -0.617_876_244_402_643_8,
    -0.458_016_777_657_227_37,
    -0.281_603_550_779_258_9,
    -0.095_012_509_837_637_44,
    0.095_012_509_837_637_44,
    0.281_603_550_779_258_9,
    0.458_016_777_657_227_37,
    0.617_876_244_402_643_8,
    0.755_404_408_355_003,
    0.865_631_202_387_831_8,
    0.944_575_023_073_232_6,
    0.989_400_934_991_649_9,
];

/// 16-point Gauss-Legendre quadrature weights on [-1, 1].
pub const GL16_WEIGHTS: [f64; 16] = [
    0.027_152_459_411_754_095,
    0.062_253_523_938_647_89,
    0.095_158_511_682_492_79,
    0.124_628_971_255_533_87,
    0.149_595_988_816_576_73,
    0.169_156_519_395_002_54,
    0.182_603_415_044_923_58,
    0.189_450_610_455_068_5,
    0.189_450_610_455_068_5,
    0.182_603_415_044_923_58,
    0.169_156_519_395_002_54,
    0.149_595_988_816_576_73,
    0.124_628_971_255_533_87,
    0.095_158_511_682_492_79,
    0.062_253_523_938_647_89,
    0.027_152_459_411_754_095,
];

#[inline]
pub fn check_finite_f64(val: f64, context: &str) -> Result<f64, CadError> {
    if !val.is_finite() {
        return Err(CadError::non_finite(format!(
            "{context}: non-finite f64 ({val})"
        )));
    }
    Ok(if val == 0.0 { 0.0 } else { val })
}

#[inline]
pub fn check_non_subnormal_f64(val: f64, field: &str) -> Result<f64, CadError> {
    let v = check_finite_f64(val, field)?;
    if v != 0.0 && v.abs() < f64::MIN_POSITIVE {
        return Err(CadError::out_of_band(
            field,
            format!("subnormal {field} ({v}) rejected"),
        ));
    }
    Ok(v)
}

#[inline]
pub fn check_bounded_f64(
    val: f64,
    min_val: f64,
    max_val: f64,
    field: &str,
) -> Result<f64, CadError> {
    let v = check_non_subnormal_f64(val, field)?;
    if v < min_val || v > max_val {
        return Err(CadError::out_of_band(
            field,
            format!("{field}={v} outside [{min_val}, {max_val}]"),
        ));
    }
    Ok(v)
}

pub fn check_vec3_bounded(
    v: Vec3,
    abs_max: f64,
    context: &str,
) -> Result<Vec3, CadError> {
    let mut out = [0.0; 3];
    for i in 0..3 {
        let c = check_non_subnormal_f64(v[i], context)?;
        if c.abs() > abs_max {
            return Err(CadError::out_of_band(
                context,
                format!("{context}[{i}]={c} exceeds abs_max={abs_max}"),
            ));
        }
        out[i] = c;
    }
    Ok(out)
}

pub fn check_vec3_finite(v: Vec3, context: &str) -> Result<Vec3, CadError> {
    Ok([
        check_finite_f64(v[0], context)?,
        check_finite_f64(v[1], context)?,
        check_finite_f64(v[2], context)?,
    ])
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
pub fn norm_sq3(a: Vec3) -> f64 {
    dot3(a, a)
}

#[inline]
pub fn norm3(a: Vec3) -> f64 {
    norm_sq3(a).sqrt()
}

#[inline]
pub fn dist3(a: Vec3, b: Vec3) -> f64 {
    norm3(sub3(a, b))
}

#[inline]
pub fn dist_sq3(a: Vec3, b: Vec3) -> f64 {
    norm_sq3(sub3(a, b))
}

pub fn normalize3(a: Vec3, context: &str) -> Result<Vec3, CadError> {
    let _ = check_vec3_finite(a, context)?;
    let n = norm3(a);
    if !n.is_finite() || n <= 1e-15 {
        return Err(CadError::invalid_input(
            context,
            format!("zero or degenerate vector magnitude {n}"),
        ));
    }
    Ok([a[0] / n, a[1] / n, a[2] / n])
}

/// Validates and returns an orthonormal right-handed basis `(u_axis, v_axis, normal)`
/// from a normal and reference direction (`normal x ref_dir` yields `v_axis` after
/// Gram-Schmidt orthogonalization of `ref_dir`).
pub fn orthonormal_frame(
    normal: Vec3,
    ref_dir: Vec3,
    context: &str,
) -> Result<(Vec3, Vec3, Vec3), CadError> {
    let n = normalize3(normal, context)?;
    let r_raw = check_vec3_finite(ref_dir, context)?;
    let proj = dot3(r_raw, n);
    let r_perp = sub3(r_raw, scale3(n, proj));
    let u = normalize3(r_perp, context)?;
    let v = normalize3(cross3(n, u), context)?;
    Ok((u, v, n))
}

/// Picks an arbitrary deterministic unit vector orthogonal to unit vector `n`.
pub fn default_ortho_ref(n: Vec3) -> Vec3 {
    let candidate = if n[0].abs() < 0.9 {
        [1.0, 0.0, 0.0]
    } else {
        [0.0, 1.0, 0.0]
    };
    let proj = dot3(candidate, n);
    let perp = sub3(candidate, scale3(n, proj));
    let len = norm3(perp);
    if len <= 1e-15 {
        [0.0, 0.0, 1.0]
    } else {
        [perp[0] / len, perp[1] / len, perp[2] / len]
    }
}

pub fn mat3_mul_vec3(m: Mat3, v: Vec3) -> Vec3 {
    [
        dot3(m[0], v),
        dot3(m[1], v),
        dot3(m[2], v),
    ]
}

/// Returns `true` iff both `actual` and `reference` are finite and
/// `|actual - reference| <= abs_tol + rel_tol * |reference|`.
pub fn within_tol(
    actual: f64,
    reference: f64,
    abs_tol: f64,
    rel_tol: f64,
) -> Result<bool, CadError> {
    let a = check_finite_f64(actual, "within_tol.actual")?;
    let r = check_finite_f64(reference, "within_tol.reference")?;
    let at = check_finite_f64(abs_tol, "within_tol.abs_tol")?;
    let rt = check_finite_f64(rel_tol, "within_tol.rel_tol")?;
    if at < 0.0 || rt < 0.0 {
        return Err(CadError::out_of_band(
            "tolerance",
            "tolerances must be non-negative",
        ));
    }
    let diff = (a - r).abs();
    let budget = at + rt * r.abs();
    Ok(diff <= budget)
}

/// Integrates `f(x)` over `[a, b]` using 16-point Gauss-Legendre quadrature.
pub fn gauss_legendre_16<F>(a: f64, b: f64, mut f: F) -> f64
where
    F: FnMut(f64) -> f64,
{
    let mid = 0.5 * (a + b);
    let half = 0.5 * (b - a);
    let mut sum = 0.0;
    for i in 0..16 {
        let x = mid + half * GL16_NODES[i];
        sum += GL16_WEIGHTS[i] * f(x);
    }
    half * sum
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gauss_legendre_16_integrates_polynomials_exactly() {
        // Integral of x^10 on [0, 2] = 2^11 / 11
        let val = gauss_legendre_16(0.0, 2.0, |x| x.powi(10));
        let exact = 2048.0 / 11.0;
        assert!((val - exact).abs() < 1e-12);
    }

    #[test]
    fn orthonormal_frame_constructs_right_handed_basis() {
        let (u, v, n) = orthonormal_frame([0.0, 0.0, 2.0], [1.0, 0.0, 0.5], "test").unwrap();
        assert!((norm3(u) - 1.0).abs() < 1e-14);
        assert!((norm3(v) - 1.0).abs() < 1e-14);
        assert!((norm3(n) - 1.0).abs() < 1e-14);
        assert!(dist3(cross3(u, v), n) < 1e-14);
    }

    #[test]
    fn subnormal_and_non_finite_rejected() {
        assert!(matches!(
            check_finite_f64(f64::NAN, "x"),
            Err(CadError::NonFinite { .. })
        ));
        assert!(matches!(
            check_non_subnormal_f64(1e-310, "x"),
            Err(CadError::OutOfBand { .. })
        ));
    }
}
