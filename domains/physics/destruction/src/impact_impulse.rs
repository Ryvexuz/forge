//! Closed-form rigid-body collision impulse with restitution and a Coulomb friction cap.
//!
//! Conventions:
//! - `Contact::normal` is a unit vector pointing from body A towards body B.
//! - `point_offset_a` / `point_offset_b` are the world-space vectors from each body's centre of
//!   mass to the shared contact point.
//! - The relative velocity is the contact-point velocity of B minus that of A, so a negative
//!   normal component (`vn < 0`) means the bodies are approaching.
//! - The impulse `P` reported in [`ImpulseResult`] (normal part `normal_impulse * n` plus
//!   `tangent_impulse`) acts on B; A receives `-P`. Linear momentum is therefore conserved.
//!
//! The solve is sequential. The normal impulse is `j = -(1 + e) * vn / (n·K·n)`, where `K` is the
//! contact mass matrix. The post-normal tangential slip is then reduced along its own direction
//! `t` by the smaller of the sticking impulse `|vt| / (t·K·t)` and the Coulomb cap `mu * j`. Each
//! stage is an impulse along a fixed direction that removes at most the approach or slip it was
//! applied against, so kinetic energy never increases. An off-centre contact with friction can
//! couple the friction impulse back into the normal velocity through `K`. In that case the
//! post-impact normal velocity is `-e * vn` plus the coupling term, rather than exactly `-e * vn`.
//! The Newton restitution law and the energy bound cannot both hold exactly for a coupled
//! frictional contact (Kane's paradox), and this module keeps the energy bound.

use std::fmt;

/// Tolerance for the unit-length check on the contact normal and on `effective_mass_along`'s
/// direction.
const UNIT_TOLERANCE: f64 = 1e-9;

/// A rigid body's mass properties and velocity state at the moment of impact.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Body {
    /// Inverse mass. Zero means the body is static (infinite mass).
    pub inv_mass: f64,
    /// World-space inverse inertia tensor.
    pub inv_inertia: [[f64; 3]; 3],
    /// Linear velocity of the centre of mass.
    pub velocity: [f64; 3],
    /// Angular velocity.
    pub angular_velocity: [f64; 3],
}

/// A single contact point between body A and body B.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Contact {
    /// Vector from A's centre of mass to the contact point (world space).
    pub point_offset_a: [f64; 3],
    /// Vector from B's centre of mass to the contact point (world space).
    pub point_offset_b: [f64; 3],
    /// Unit contact normal pointing from A towards B.
    pub normal: [f64; 3],
    /// Coefficient of restitution in `[0, 1]`.
    pub restitution: f64,
    /// Coulomb friction coefficient (non-negative).
    pub friction: f64,
}

/// The impulse that resolves a contact and the resulting velocity changes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ImpulseResult {
    /// Magnitude of the normal impulse applied to B along `+normal` (A receives the opposite).
    pub normal_impulse: f64,
    /// Friction impulse applied to B, perpendicular to the normal (A receives the opposite).
    /// Its length never exceeds `friction * normal_impulse`.
    pub tangent_impulse: [f64; 3],
    /// Change in A's linear velocity.
    pub delta_v_a: [f64; 3],
    /// Change in A's angular velocity.
    pub delta_w_a: [f64; 3],
    /// Change in B's linear velocity.
    pub delta_v_b: [f64; 3],
    /// Change in B's angular velocity.
    pub delta_w_b: [f64; 3],
    /// `true` when the bodies were already separating (`vn >= 0`) and no impulse was applied.
    pub separating: bool,
}

/// Reasons an impulse cannot be computed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ImpactError {
    /// An input is NaN or infinite, or the solve produced a non-finite or degenerate value
    /// (for example a non-positive effective mass from an indefinite inertia tensor).
    NonFinite,
    /// The contact normal (or requested direction) is not unit length within `1e-9`.
    NonUnitNormal,
    /// Restitution is outside `[0, 1]`.
    RestitutionOutOfRange,
    /// The friction coefficient is negative.
    NegativeFriction,
    /// A body has a negative inverse mass.
    NegativeInverseMass,
    /// Both bodies have zero inverse mass.
    BothStatic,
}

impl fmt::Display for ImpactError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            Self::NonFinite => "non-finite input or degenerate impulse solve",
            Self::NonUnitNormal => "contact normal is not unit length within 1e-9",
            Self::RestitutionOutOfRange => "restitution must be within [0, 1]",
            Self::NegativeFriction => "friction coefficient must be non-negative",
            Self::NegativeInverseMass => "inverse mass must be non-negative",
            Self::BothStatic => "both bodies are static",
        };
        f.write_str(msg)
    }
}

impl std::error::Error for ImpactError {}

/// Relative velocity of the contact point: B's point velocity minus A's
/// (`v + w × r` for each body).
///
/// Non-finite inputs propagate into the result; this function never panics.
pub fn relative_velocity(a: &Body, b: &Body, c: &Contact) -> [f64; 3] {
    point_relative_velocity(
        a.velocity,
        a.angular_velocity,
        b.velocity,
        b.angular_velocity,
        c.point_offset_a,
        c.point_offset_b,
    )
}

/// The quadratic form `d·K·d` of the contact mass matrix `K` along the unit direction `dir`.
///
/// This is the inverse of the effective mass along `dir`: an impulse `λ·dir` changes the
/// relative contact velocity along `dir` by `λ·(d·K·d)`. For a point mass `m` against a static
/// body it equals `1/m`.
///
/// Returns [`ImpactError::NonFinite`] when the value is non-finite or not strictly positive
/// (for example from an indefinite inertia tensor).
pub fn effective_mass_along(
    a: &Body,
    b: &Body,
    c: &Contact,
    dir: [f64; 3],
) -> Result<f64, ImpactError> {
    validate_body(a)?;
    validate_body(b)?;
    if !all_finite(&c.point_offset_a) || !all_finite(&c.point_offset_b) || !all_finite(&dir) {
        return Err(ImpactError::NonFinite);
    }
    if a.inv_mass == 0.0 && b.inv_mass == 0.0 {
        return Err(ImpactError::BothStatic);
    }
    check_unit(dir)?;
    let k = quad_k(a, b, c, dir);
    if !k.is_finite() || k <= 0.0 {
        return Err(ImpactError::NonFinite);
    }
    Ok(k)
}

/// Resolve a single contact between A and B with restitution and Coulomb friction.
///
/// Returns a zero impulse with `separating = true` when `vn >= 0`.
pub fn resolve(a: &Body, b: &Body, c: &Contact) -> Result<ImpulseResult, ImpactError> {
    validate_body(a)?;
    validate_body(b)?;
    validate_contact(c)?;
    if a.inv_mass == 0.0 && b.inv_mass == 0.0 {
        return Err(ImpactError::BothStatic);
    }
    check_unit(c.normal)?;
    if !(0.0..=1.0).contains(&c.restitution) {
        return Err(ImpactError::RestitutionOutOfRange);
    }
    if c.friction < 0.0 {
        return Err(ImpactError::NegativeFriction);
    }

    let n = c.normal;
    let v_rel = relative_velocity(a, b, c);
    let vn = dot(v_rel, n);
    if !vn.is_finite() {
        return Err(ImpactError::NonFinite);
    }
    if vn >= 0.0 {
        return Ok(ImpulseResult {
            normal_impulse: 0.0,
            tangent_impulse: [0.0; 3],
            delta_v_a: [0.0; 3],
            delta_w_a: [0.0; 3],
            delta_v_b: [0.0; 3],
            delta_w_b: [0.0; 3],
            separating: true,
        });
    }

    let knn = quad_k(a, b, c, n);
    if !knn.is_finite() || knn <= 0.0 {
        return Err(ImpactError::NonFinite);
    }
    let j = -(1.0 + c.restitution) * vn / knn;

    // Velocity state after the normal impulse alone.
    let normal_p = scale(n, j);
    let (dva_n, dwa_n, dvb_n, dwb_n) = deltas(a, b, c, normal_p);
    let v_rel_after_normal = point_relative_velocity(
        add(a.velocity, dva_n),
        add(a.angular_velocity, dwa_n),
        add(b.velocity, dvb_n),
        add(b.angular_velocity, dwb_n),
        c.point_offset_a,
        c.point_offset_b,
    );
    let slip = sub(v_rel_after_normal, scale(n, dot(v_rel_after_normal, n)));
    if !all_finite(&slip) {
        return Err(ImpactError::NonFinite);
    }

    let mut tangent_impulse = [0.0; 3];
    if c.friction > 0.0
        && j > 0.0
        && let Some((t, slip_speed)) = unit_and_length(slip)?
    {
        let ktt = quad_k(a, b, c, t);
        if !ktt.is_finite() || ktt <= 0.0 {
            return Err(ImpactError::NonFinite);
        }
        let stick = slip_speed / ktt;
        let cap = c.friction * j;
        let magnitude = stick.min(cap);
        tangent_impulse = scale(t, -magnitude);
    }

    let total = add(normal_p, tangent_impulse);
    let (delta_v_a, delta_w_a, delta_v_b, delta_w_b) = deltas(a, b, c, total);

    let result = ImpulseResult {
        normal_impulse: j,
        tangent_impulse,
        delta_v_a,
        delta_w_a,
        delta_v_b,
        delta_w_b,
        separating: false,
    };
    let finite = j.is_finite()
        && all_finite(&result.tangent_impulse)
        && all_finite(&result.delta_v_a)
        && all_finite(&result.delta_w_a)
        && all_finite(&result.delta_v_b)
        && all_finite(&result.delta_w_b);
    if !finite {
        return Err(ImpactError::NonFinite);
    }
    Ok(result)
}

fn validate_body(body: &Body) -> Result<(), ImpactError> {
    let inertia_finite = body.inv_inertia.iter().all(all_finite);
    if !body.inv_mass.is_finite()
        || !inertia_finite
        || !all_finite(&body.velocity)
        || !all_finite(&body.angular_velocity)
    {
        return Err(ImpactError::NonFinite);
    }
    if body.inv_mass < 0.0 {
        return Err(ImpactError::NegativeInverseMass);
    }
    Ok(())
}

fn validate_contact(c: &Contact) -> Result<(), ImpactError> {
    if !all_finite(&c.point_offset_a)
        || !all_finite(&c.point_offset_b)
        || !all_finite(&c.normal)
        || !c.restitution.is_finite()
        || !c.friction.is_finite()
    {
        return Err(ImpactError::NonFinite);
    }
    Ok(())
}

fn check_unit(v: [f64; 3]) -> Result<(), ImpactError> {
    // A `NaN` norm (e.g. from a `NaN` component) compares false both ways, so reject it explicitly.
    let err = (norm(v) - 1.0).abs();
    if err.is_nan() || err > UNIT_TOLERANCE {
        return Err(ImpactError::NonUnitNormal);
    }
    Ok(())
}

/// `d·K·d = ma⁻¹ + mb⁻¹ + (ra×d)·Ia⁻¹(ra×d) + (rb×d)·Ib⁻¹(rb×d)`.
fn quad_k(a: &Body, b: &Body, c: &Contact, d: [f64; 3]) -> f64 {
    let ra_d = cross(c.point_offset_a, d);
    let rb_d = cross(c.point_offset_b, d);
    a.inv_mass
        + b.inv_mass
        + dot(ra_d, mat_vec(&a.inv_inertia, ra_d))
        + dot(rb_d, mat_vec(&b.inv_inertia, rb_d))
}

/// Velocity changes for impulse `p` applied to B at the contact point (and `-p` to A).
fn deltas(
    a: &Body,
    b: &Body,
    c: &Contact,
    p: [f64; 3],
) -> ([f64; 3], [f64; 3], [f64; 3], [f64; 3]) {
    let dva = scale(p, -a.inv_mass);
    let dwa = scale(mat_vec(&a.inv_inertia, cross(c.point_offset_a, p)), -1.0);
    let dvb = scale(p, b.inv_mass);
    let dwb = mat_vec(&b.inv_inertia, cross(c.point_offset_b, p));
    (dva, dwa, dvb, dwb)
}

fn point_relative_velocity(
    va: [f64; 3],
    wa: [f64; 3],
    vb: [f64; 3],
    wb: [f64; 3],
    ra: [f64; 3],
    rb: [f64; 3],
) -> [f64; 3] {
    let pa = add(va, cross(wa, ra));
    let pb = add(vb, cross(wb, rb));
    sub(pb, pa)
}

fn all_finite(v: &[f64; 3]) -> bool {
    v.iter().all(|x| x.is_finite())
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

fn add(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn scale(a: [f64; 3], s: f64) -> [f64; 3] {
    [a[0] * s, a[1] * s, a[2] * s]
}

/// Euclidean length with max-component scaling, so finite vectors whose squared length would
/// overflow (components above roughly `1.34e154`) still get a finite length.
fn norm(a: [f64; 3]) -> f64 {
    let m = max_abs(a);
    if m == 0.0 || !m.is_finite() {
        return m;
    }
    let s = div_scalar(a, m);
    m * dot(s, s).sqrt()
}

/// Unit direction and length of a finite vector, `None` for the zero vector.
///
/// The direction is formed from the max-scaled vector so it stays finite even when the length
/// overflows; an overflowing length is reported as [`ImpactError::NonFinite`].
fn unit_and_length(a: [f64; 3]) -> Result<Option<([f64; 3], f64)>, ImpactError> {
    let m = max_abs(a);
    if m == 0.0 {
        return Ok(None);
    }
    let s = div_scalar(a, m);
    let scaled_len = dot(s, s).sqrt();
    let len = m * scaled_len;
    if !len.is_finite() {
        return Err(ImpactError::NonFinite);
    }
    Ok(Some((scale(s, 1.0 / scaled_len), len)))
}

/// Component-wise division. Unlike `scale(a, 1.0 / m)`, this stays in `[-1, 1]` when `m` is the
/// max component and subnormal (where `1.0 / m` would overflow to infinity and `0 * inf = NaN`).
fn div_scalar(a: [f64; 3], m: f64) -> [f64; 3] {
    [a[0] / m, a[1] / m, a[2] / m]
}

fn max_abs(a: [f64; 3]) -> f64 {
    a[0].abs().max(a[1].abs()).max(a[2].abs())
}

fn mat_vec(m: &[[f64; 3]; 3], v: [f64; 3]) -> [f64; 3] {
    [dot(m[0], v), dot(m[1], v), dot(m[2], v)]
}

#[cfg(test)]
mod tests {
    use super::*;

    // HR-G2604-R2: subnormal vectors must not overflow `1.0 / max` into `NaN`.
    #[test]
    fn norm_of_subnormal_vectors_is_finite() {
        assert_eq!(norm([1e-320, 0.0, 0.0]), 1e-320);
        assert_eq!(norm([5e-309, 0.0, 0.0]), 5e-309);
        let n = norm([1e-320, 1e-320, 1e-320]);
        assert!(n.is_finite() && n > 1e-320 && n < 2e-320, "{n:e}");
    }

    #[test]
    fn unit_and_length_handles_subnormals() {
        assert_eq!(
            unit_and_length([1e-320, 0.0, 0.0]),
            Ok(Some(([1.0, 0.0, 0.0], 1e-320)))
        );
        let (u, len) = unit_and_length([1e-320, 1e-320, 1e-320]).unwrap().unwrap();
        assert!(len.is_finite() && len > 0.0);
        assert!((norm(u) - 1.0).abs() < 1e-12, "{u:?}");
    }

    // HR-G2604-R2: a `NaN` norm fails the unit check closed instead of passing it.
    #[test]
    fn check_unit_rejects_nan_and_subnormal() {
        assert_eq!(
            check_unit([f64::NAN, 1.0, 0.0]),
            Err(ImpactError::NonUnitNormal)
        );
        assert_eq!(check_unit([f64::NAN; 3]), Err(ImpactError::NonUnitNormal));
        assert_eq!(
            check_unit([1e-320, 0.0, 0.0]),
            Err(ImpactError::NonUnitNormal)
        );
        assert_eq!(check_unit([0.0, 1.0, 0.0]), Ok(()));
    }
}
