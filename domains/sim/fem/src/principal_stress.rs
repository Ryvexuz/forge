//! Closed-form principal stresses, stress invariants and yield measures.
//!
//! The 2D path uses the Mohr's circle closed form. The 3D path takes the
//! eigenvalues from the deviatoric trigonometric (Lode angle) form of the
//! characteristic cubic. The most isolated root fixes one eigenvector, found
//! as the largest-norm cross product of the rows of `(S - s I)`. The remaining
//! pair is resolved exactly on the orthogonal complement with the 2D Mohr
//! form. That deflation keeps nearly repeated roots accurate, where the cubic
//! alone loses half the digits. A Gram-Schmidt pass then makes the frame
//! orthonormal and right-handed.
//!
//! Every entry point rejects NaN and infinite components. The tensor is first
//! normalized by an exact power of two, so results scale linearly with the
//! input and do not overflow or underflow at extreme magnitudes. Results that
//! cannot be represented after scaling back return
//! [`PrincipalError::DegenerateScale`].

use std::f64::consts::{FRAC_PI_2, FRAC_PI_6, PI};
use std::fmt;

/// Relative tolerance under which the deviatoric part counts as zero.
///
/// The test is `sqrt(J2) <= HYDROSTATIC_TOL * |S|_F` on the normalized tensor.
const HYDROSTATIC_TOL: f64 = 64.0 * f64::EPSILON;

/// Symmetric 3D Cauchy stress tensor in component form.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StressTensor3 {
    pub xx: f64,
    pub yy: f64,
    pub zz: f64,
    pub xy: f64,
    pub yz: f64,
    pub zx: f64,
}

/// Symmetric plane stress tensor in component form.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StressTensor2 {
    pub xx: f64,
    pub yy: f64,
    pub xy: f64,
}

/// Principal stresses sorted `s1 >= s2 >= s3`.
///
/// `dirs[i]` is the unit direction of the principal stress at index `i`
/// (`dirs[0]` for `s1`). The frame is orthonormal and right-handed:
/// `dirs[2] = dirs[0] x dirs[1]`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Principal3 {
    pub s1: f64,
    pub s2: f64,
    pub s3: f64,
    pub dirs: [[f64; 3]; 3],
}

/// Stress invariants.
///
/// `i1`, `i2` and `i3` are the invariants of the Cauchy tensor. `j2` and `j3`
/// are the second and third invariants of the deviator.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Invariants {
    pub i1: f64,
    pub i2: f64,
    pub i3: f64,
    pub j2: f64,
    pub j3: f64,
}

/// Mohr's circle solution of a plane stress state.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Mohr2 {
    /// Circle center `(xx + yy) / 2`.
    pub center: f64,
    /// Circle radius, equal to the maximum in-plane shear.
    pub radius: f64,
    /// Larger principal stress.
    pub s1: f64,
    /// Smaller principal stress.
    pub s2: f64,
    /// Angle from the x axis to the `s1` direction, in `(-pi/2, pi/2]`.
    pub angle: f64,
    /// Maximum in-plane shear stress `(s1 - s2) / 2`.
    pub max_shear: f64,
}

/// Errors from the principal stress routines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrincipalError {
    /// A component is NaN or infinite.
    NonFinite,
    /// The input scale or the requested measure cannot be represented: a
    /// subnormal input magnitude, a result that overflows or underflows, or a
    /// measure that is undefined because the deviator vanishes.
    DegenerateScale,
}

impl fmt::Display for PrincipalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonFinite => write!(f, "stress component is NaN or infinite"),
            Self::DegenerateScale => {
                write!(f, "stress scale is degenerate or result is unrepresentable")
            }
        }
    }
}

impl std::error::Error for PrincipalError {}

impl StressTensor3 {
    pub const fn new(xx: f64, yy: f64, zz: f64, xy: f64, yz: f64, zx: f64) -> Self {
        Self {
            xx,
            yy,
            zz,
            xy,
            yz,
            zx,
        }
    }

    /// Components in `[xx, yy, zz, xy, yz, zx]` order.
    pub const fn components(&self) -> [f64; 6] {
        [self.xx, self.yy, self.zz, self.xy, self.yz, self.zx]
    }

    /// Full symmetric 3x3 matrix.
    pub const fn matrix(&self) -> [[f64; 3]; 3] {
        [
            [self.xx, self.xy, self.zx],
            [self.xy, self.yy, self.yz],
            [self.zx, self.yz, self.zz],
        ]
    }

    /// Frobenius norm of the full matrix, computed without overflow.
    pub fn norm(&self) -> Result<f64, PrincipalError> {
        let n = normalize(self.components())?;
        let [xx, yy, zz, xy, yz, zx] = n.c;
        let f = (xx * xx + yy * yy + zz * zz + 2.0 * (xy * xy + yz * yz + zx * zx)).sqrt();
        unscale_or_zero(f, n.exp)
    }
}

impl StressTensor2 {
    pub const fn new(xx: f64, yy: f64, xy: f64) -> Self {
        Self { xx, yy, xy }
    }

    /// Embeds the plane state into 3D with `zz = yz = zx = 0`.
    pub const fn to_3d(&self) -> StressTensor3 {
        StressTensor3::new(self.xx, self.yy, 0.0, self.xy, 0.0, 0.0)
    }
}

/// Tensor scaled by `2^-exp` so the largest component magnitude is in `[1, 2)`.
struct Normalized<const N: usize> {
    c: [f64; N],
    exp: i32,
}

fn normalize<const N: usize>(c: [f64; N]) -> Result<Normalized<N>, PrincipalError> {
    if c.iter().any(|v| !v.is_finite()) {
        return Err(PrincipalError::NonFinite);
    }
    let m = c.iter().fold(0.0_f64, |acc, v| acc.max(v.abs()));
    if m == 0.0 {
        return Ok(Normalized { c, exp: 0 });
    }
    if m < f64::MIN_POSITIVE {
        return Err(PrincipalError::DegenerateScale);
    }
    let exp = ((m.to_bits() >> 52) & 0x7ff) as i32 - 1023;
    let mut out = c;
    for v in &mut out {
        *v = mul_pow2(*v, -exp);
    }
    Ok(Normalized { c: out, exp })
}

/// `2^k` for `k` in the normal exponent range `[-1022, 1023]`.
fn pow2(k: i32) -> f64 {
    debug_assert!((-1022..=1023).contains(&k));
    f64::from_bits(((k + 1023) as u64) << 52)
}

/// Exact `x * 2^k` in monotone steps that each stay in the normal range.
fn mul_pow2(x: f64, k: i32) -> f64 {
    let mut out = x;
    let mut rest = k;
    while rest != 0 {
        let step = rest.clamp(-1000, 1000);
        out *= pow2(step);
        rest -= step;
    }
    out
}

/// Scales a normalized-space value of homogeneous degree `degree` back to the
/// input scale. Fails closed on overflow and on underflow below the normal
/// range of a nonzero value.
fn unscale_deg(v: f64, exp: i32, degree: i32) -> Result<f64, PrincipalError> {
    let out = mul_pow2(v, exp * degree);
    if !out.is_finite() || (v != 0.0 && out.abs() < f64::MIN_POSITIVE) {
        return Err(PrincipalError::DegenerateScale);
    }
    Ok(out)
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn scale3(a: [f64; 3], s: f64) -> [f64; 3] {
    [a[0] * s, a[1] * s, a[2] * s]
}

fn sub3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn norm3(a: [f64; 3]) -> f64 {
    dot(a, a).sqrt()
}

fn mat_vec(m: &[[f64; 3]; 3], v: [f64; 3]) -> [f64; 3] {
    [dot(m[0], v), dot(m[1], v), dot(m[2], v)]
}

/// Flips `v` so its largest-magnitude component (first on ties) is positive.
fn canonical_sign(v: [f64; 3]) -> [f64; 3] {
    let mut k = 0;
    for i in 1..3 {
        if v[i].abs() > v[k].abs() {
            k = i;
        }
    }
    if v[k] < 0.0 { scale3(v, -1.0) } else { v }
}

/// Mohr's circle on raw (already validated, normalized) components.
fn mohr_raw(xx: f64, yy: f64, xy: f64) -> (f64, f64, f64) {
    let center = 0.5 * xx + 0.5 * yy;
    let half_diff = 0.5 * xx - 0.5 * yy;
    let radius = half_diff.hypot(xy);
    let angle = if radius == 0.0 {
        0.0
    } else {
        // `+ 0.0` turns a negative zero into positive zero, so the halved
        // atan2 lands in (-pi/2, pi/2] rather than at -pi/2.
        let a = 0.5 * (xy + 0.0).atan2(half_diff + 0.0);
        if a <= -FRAC_PI_2 { a + PI } else { a }
    };
    (center, radius, angle)
}

/// Principal stresses of a plane stress state by Mohr's circle.
pub fn principal_2d(t: &StressTensor2) -> Result<Mohr2, PrincipalError> {
    let n = normalize([t.xx, t.yy, t.xy])?;
    let [xx, yy, xy] = n.c;
    let (center, radius, angle) = mohr_raw(xx, yy, xy);
    let s1 = unscale_or_zero(center + radius, n.exp)?;
    let s2 = unscale_or_zero(center - radius, n.exp)?;
    let radius = unscale_or_zero(radius, n.exp)?;
    Ok(Mohr2 {
        center: unscale_or_zero(center, n.exp)?,
        radius,
        s1,
        s2,
        angle,
        max_shear: radius,
    })
}

/// Deviatoric decomposition of a normalized tensor.
struct Deviator {
    mean: f64,
    /// Deviator as a full matrix.
    d: [[f64; 3]; 3],
    j2: f64,
    j3: f64,
    /// Frobenius norm of the normalized (full) tensor.
    norm: f64,
}

fn deviator(c: [f64; 6]) -> Deviator {
    let [xx, yy, zz, xy, yz, zx] = c;
    let mean = (xx + yy + zz) / 3.0;
    let (dx, dy, dz) = (xx - mean, yy - mean, zz - mean);
    let d = [[dx, xy, zx], [xy, dy, yz], [zx, yz, dz]];
    let j2 = 0.5 * (dx * dx + dy * dy + dz * dz) + xy * xy + yz * yz + zx * zx;
    let j3 = det3(&d);
    let norm = (xx * xx + yy * yy + zz * zz + 2.0 * (xy * xy + yz * yz + zx * zx)).sqrt();
    Deviator {
        mean,
        d,
        j2,
        j3,
        norm,
    }
}

fn det3(m: &[[f64; 3]; 3]) -> f64 {
    m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1])
        - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
        + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0])
}

impl Deviator {
    fn is_hydrostatic(&self) -> bool {
        self.j2.sqrt() <= HYDROSTATIC_TOL * self.norm
    }

    /// Lode angle `theta` in `[0, pi/3]` with
    /// `cos(3 theta) = (3 sqrt(3) / 2) J3 / J2^(3/2)`; requires `J2 > 0`.
    fn lode(&self) -> f64 {
        let r = self.j2.sqrt();
        let x = 1.5 * 3.0_f64.sqrt() * self.j3 / (self.j2 * r);
        x.clamp(-1.0, 1.0).acos() / 3.0
    }
}

/// Unit null vector of the rank-2 matrix `m` from the largest-norm cross
/// product of its rows.
fn null_vector(m: &[[f64; 3]; 3]) -> Option<[f64; 3]> {
    let candidates = [cross(m[0], m[1]), cross(m[1], m[2]), cross(m[2], m[0])];
    let mut best = candidates[0];
    let mut best_norm = norm3(best);
    for c in &candidates[1..] {
        let n = norm3(*c);
        if n > best_norm {
            best = *c;
            best_norm = n;
        }
    }
    if best_norm > 0.0 && best_norm.is_finite() {
        Some(scale3(best, 1.0 / best_norm))
    } else {
        None
    }
}

/// Unit vector orthogonal to unit `v`, built from the axis least aligned with it.
fn orthogonal_unit(v: [f64; 3]) -> [f64; 3] {
    let mut k = 0;
    for i in 1..3 {
        if v[i].abs() < v[k].abs() {
            k = i;
        }
    }
    let mut e = [0.0; 3];
    e[k] = 1.0;
    let u = sub3(e, scale3(v, dot(v, e)));
    scale3(u, 1.0 / norm3(u))
}

/// Eigen decomposition of the normalized deviator. Returns deviatoric values
/// and directions sorted descending, frame orthonormal and right-handed.
fn eigen_deviator(dev: &Deviator) -> ([f64; 3], [[f64; 3]; 3]) {
    let r = (dev.j2 / 3.0).sqrt();
    let theta = dev.lode();
    // For theta <= pi/6 the largest root is the most isolated, else the
    // smallest. Its gap to the other two is at least sqrt(3) * r.
    let iso_is_max = theta <= FRAC_PI_6;
    let d_iso = if iso_is_max {
        2.0 * r * theta.cos()
    } else {
        2.0 * r * (theta + 2.0 * PI / 3.0).cos()
    };
    let shifted = [
        [dev.d[0][0] - d_iso, dev.d[0][1], dev.d[0][2]],
        [dev.d[1][0], dev.d[1][1] - d_iso, dev.d[1][2]],
        [dev.d[2][0], dev.d[2][1], dev.d[2][2] - d_iso],
    ];
    let v = null_vector(&shifted).unwrap_or([1.0, 0.0, 0.0]);
    // Deflate: resolve the remaining pair on the orthogonal complement.
    let u = orthogonal_unit(v);
    let w = cross(v, u);
    let du = mat_vec(&dev.d, u);
    let dw = mat_vec(&dev.d, w);
    let (a, b, c) = (dot(u, du), dot(u, dw), dot(w, dw));
    let (center, radius, phi) = mohr_raw(a, c, b);
    let (cp, sp) = (phi.cos(), phi.sin());
    let e_hi = [
        cp * u[0] + sp * w[0],
        cp * u[1] + sp * w[1],
        cp * u[2] + sp * w[2],
    ];
    let e_lo = [
        -sp * u[0] + cp * w[0],
        -sp * u[1] + cp * w[1],
        -sp * u[2] + cp * w[2],
    ];
    // Rayleigh quotient for the isolated root: accurate to rounding.
    let lam_v = dot(v, mat_vec(&dev.d, v));
    let mut pairs = [(lam_v, v), (center + radius, e_hi), (center - radius, e_lo)];
    // Deterministic descending sort; ties keep construction order.
    pairs.sort_by(|x, y| y.0.total_cmp(&x.0));
    let vals = [pairs[0].0, pairs[1].0, pairs[2].0];
    let dirs = orthonormal_frame(pairs[0].1, pairs[1].1);
    (vals, dirs)
}

/// Gram-Schmidt pass producing a right-handed orthonormal frame with
/// canonical signs on the first two axes.
fn orthonormal_frame(a: [f64; 3], b: [f64; 3]) -> [[f64; 3]; 3] {
    let e0 = canonical_sign(scale3(a, 1.0 / norm3(a)));
    let b = sub3(b, scale3(e0, dot(e0, b)));
    let e1 = canonical_sign(scale3(b, 1.0 / norm3(b)));
    let e2 = cross(e0, e1);
    let e2 = scale3(e2, 1.0 / norm3(e2));
    [e0, e1, e2]
}

/// Principal stresses and directions of a 3D stress state.
///
/// A (numerically) hydrostatic state returns the mean stress three times with
/// identity directions.
pub fn principal_3d(t: &StressTensor3) -> Result<Principal3, PrincipalError> {
    let n = normalize(t.components())?;
    let dev = deviator(n.c);
    if dev.is_hydrostatic() {
        let p = unscale_or_zero(dev.mean, n.exp)?;
        return Ok(Principal3 {
            s1: p,
            s2: p,
            s3: p,
            dirs: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        });
    }
    let (d, dirs) = eigen_deviator(&dev);
    Ok(Principal3 {
        s1: unscale_or_zero(dev.mean + d[0], n.exp)?,
        s2: unscale_or_zero(dev.mean + d[1], n.exp)?,
        s3: unscale_or_zero(dev.mean + d[2], n.exp)?,
        dirs,
    })
}

/// Linear-degree unscale for principal values. A value that cancels to a
/// tiny magnitude relative to the tensor is a legitimate near-zero stress,
/// so only overflow fails here; a subnormal result is kept as is.
fn unscale_or_zero(v: f64, exp: i32) -> Result<f64, PrincipalError> {
    let out = mul_pow2(v, exp);
    if out.is_finite() {
        Ok(out)
    } else {
        Err(PrincipalError::DegenerateScale)
    }
}

/// Stress invariants `I1, I2, I3, J2, J3`.
///
/// Fails with [`PrincipalError::DegenerateScale`] when an invariant overflows
/// or underflows at the input scale (for example `I3` of a `1e150` tensor).
pub fn invariants(t: &StressTensor3) -> Result<Invariants, PrincipalError> {
    let n = normalize(t.components())?;
    let [xx, yy, zz, xy, yz, zx] = n.c;
    let i1 = xx + yy + zz;
    let i2 = xx * yy + yy * zz + zz * xx - xy * xy - yz * yz - zx * zx;
    let i3 = det3(&[[xx, xy, zx], [xy, yy, yz], [zx, yz, zz]]);
    let dev = deviator(n.c);
    // A numerically hydrostatic deviator is rounding noise (for example a
    // 1 ulp artifact of the mean); report exact zeros, as `principal_3d`,
    // `tresca` and `max_shear` do, instead of rejecting its tiny cube.
    let (j2, j3) = if dev.is_hydrostatic() {
        (0.0, 0.0)
    } else {
        (
            unscale_deg(dev.j2, n.exp, 2)?,
            unscale_deg(dev.j3, n.exp, 3)?,
        )
    };
    Ok(Invariants {
        i1: unscale_deg(i1, n.exp, 1)?,
        i2: unscale_deg(i2, n.exp, 2)?,
        i3: unscale_deg(i3, n.exp, 3)?,
        j2,
        j3,
    })
}

/// Von Mises equivalent stress `sqrt(3 J2)`.
pub fn von_mises(t: &StressTensor3) -> Result<f64, PrincipalError> {
    let n = normalize(t.components())?;
    let dev = deviator(n.c);
    unscale_or_zero((3.0 * dev.j2).sqrt(), n.exp)
}

/// Tresca equivalent stress `s1 - s3`.
pub fn tresca(t: &StressTensor3) -> Result<f64, PrincipalError> {
    let n = normalize(t.components())?;
    let dev = deviator(n.c);
    if dev.is_hydrostatic() {
        return Ok(0.0);
    }
    let (d, _) = eigen_deviator(&dev);
    unscale_or_zero(d[0] - d[2], n.exp)
}

/// Maximum shear stress `(s1 - s3) / 2`.
pub fn max_shear(t: &StressTensor3) -> Result<f64, PrincipalError> {
    let n = normalize(t.components())?;
    let dev = deviator(n.c);
    if dev.is_hydrostatic() {
        return Ok(0.0);
    }
    let (d, _) = eigen_deviator(&dev);
    unscale_or_zero(0.5 * (d[0] - d[2]), n.exp)
}

/// Lode angle `theta` in `[0, pi/3]` defined by
/// `cos(3 theta) = (3 sqrt(3) / 2) J3 / J2^(3/2)`.
///
/// `0` is uniaxial tension, `pi/6` pure shear and `pi/3` uniaxial
/// compression. Undefined (and an error) for a hydrostatic state.
pub fn lode_angle(t: &StressTensor3) -> Result<f64, PrincipalError> {
    let n = normalize(t.components())?;
    let dev = deviator(n.c);
    if dev.is_hydrostatic() {
        return Err(PrincipalError::DegenerateScale);
    }
    Ok(dev.lode())
}

/// Stress triaxiality `mean / von_mises`.
///
/// Returns [`PrincipalError::DegenerateScale`] instead of NaN or infinity
/// when von Mises vanishes (a hydrostatic or zero state).
pub fn triaxiality(t: &StressTensor3) -> Result<f64, PrincipalError> {
    let n = normalize(t.components())?;
    let dev = deviator(n.c);
    if dev.is_hydrostatic() {
        return Err(PrincipalError::DegenerateScale);
    }
    Ok(dev.mean / (3.0 * dev.j2).sqrt())
}
