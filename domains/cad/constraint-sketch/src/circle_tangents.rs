//! Closed-form tangent lines and tangent circles for sketch construction.
//!
//! This module is self-contained: it defines its own small geometry types
//! ([`Circle2`], [`Line2`]) and works on plain `[f64; 2]` points.
//!
//! Provided constructions:
//!
//! - [`point_circle_tangents`]: tangent points on a circle seen from a point
//!   (0, 1 or 2 solutions for a point inside, on or outside the circle).
//! - [`circle_circle_tangents`]: common tangent lines of two circles (up to 2
//!   external and 2 internal lines), including every tangency degeneracy.
//! - [`tangent_circles_line_line`]: fillet-style circles of a given radius
//!   tangent to two lines, one per sign quadrant.
//! - [`tangent_circles_line_circle`]: circles of a given radius tangent to a
//!   line and a circle.
//!
//! Conventions:
//!
//! - `perp(v) = [-v.y, v.x]` (counter-clockwise rotation by 90 degrees).
//! - For circle tangents the "+" side is the counter-clockwise rotation of
//!   the reference direction and is always emitted before the "-" side.
//! - A line `a -> b` has unit direction `t` and left normal `n = perp(t)`;
//!   [`Side::Positive`] is the half-plane `n` points into.
//! - Results are emitted in a fixed, documented order, so outputs are
//!   deterministic across platforms.
//! - Every function validates its inputs and returns a [`TangentError`]
//!   instead of panicking on NaN, infinite, non-positive or degenerate data.
//!   Outputs that overflow to non-finite values are rejected as
//!   [`TangentError::NonFinite`].
//!
//! The `check_*` functions verify a result independently: each tangent point
//! lies on its curve and the radius at the tangent point is perpendicular to
//! the tangent, within [`VERIFY_TOL`] times the configuration scale.

use std::fmt;

/// Relative tolerance used to classify tangency degeneracies (touching,
/// point-on-circle, concentric). It is scaled by the radii involved.
pub const CLASSIFY_TOL: f64 = 1e-9;

/// Relative tolerance used by the `check_*` verification functions. It is
/// scaled by the largest radius or absolute coordinate of the configuration.
pub const VERIFY_TOL: f64 = 1e-9;

/// Sine of the smallest angle between two lines that are still treated as
/// intersecting by [`tangent_circles_line_line`].
const PARALLEL_TOL: f64 = 1e-12;

/// A circle with center `(cx, cy)` and radius `r`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Circle2 {
    pub cx: f64,
    pub cy: f64,
    pub r: f64,
}

impl Circle2 {
    /// Creates a circle. Validation happens in the construction functions.
    pub const fn new(cx: f64, cy: f64, r: f64) -> Self {
        Self { cx, cy, r }
    }

    /// The center as a point.
    pub const fn center(&self) -> [f64; 2] {
        [self.cx, self.cy]
    }

    fn validate(&self) -> Result<(), TangentError> {
        if !(self.cx.is_finite() && self.cy.is_finite() && self.r.is_finite()) {
            return Err(TangentError::NonFinite);
        }
        if self.r <= 0.0 {
            return Err(TangentError::NonPositiveRadius);
        }
        Ok(())
    }
}

/// An infinite line through the two distinct points `a` and `b`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Line2 {
    pub a: [f64; 2],
    pub b: [f64; 2],
}

impl Line2 {
    /// Creates a line. Validation happens in the construction functions.
    pub const fn new(a: [f64; 2], b: [f64; 2]) -> Self {
        Self { a, b }
    }

    /// Returns the unit direction `t` and left normal `n = perp(t)`.
    fn frame(&self) -> Result<([f64; 2], [f64; 2]), TangentError> {
        if !(finite2(self.a) && finite2(self.b)) {
            return Err(TangentError::NonFinite);
        }
        let d = sub(self.b, self.a);
        let len = norm(d);
        if !len.is_finite() {
            return Err(TangentError::NonFinite);
        }
        if len == 0.0 {
            return Err(TangentError::Coincident);
        }
        let t = div(d, len);
        Ok((t, perp(t)))
    }
}

/// Which family a common tangent line of two circles belongs to.
///
/// External tangents keep both circles on the same side of the line;
/// internal tangents separate them. `External` sorts before `Internal`.
/// For tangent circles, `External` means the circles touch from outside and
/// `Internal` means one circle lies inside the other.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TangentKind {
    External,
    Internal,
}

/// Sign of an offset or rotation. `Positive` sorts before `Negative`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Side {
    Positive,
    Negative,
}

impl Side {
    const BOTH: [Side; 2] = [Side::Positive, Side::Negative];

    /// `+1.0` for [`Side::Positive`], `-1.0` for [`Side::Negative`].
    pub const fn sign(self) -> f64 {
        match self {
            Side::Positive => 1.0,
            Side::Negative => -1.0,
        }
    }
}

/// A common tangent line of two circles `a` and `b`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TangentLine {
    /// Tangent point on circle `a`.
    pub p_on_a: [f64; 2],
    /// Tangent point on circle `b`. Equal to `p_on_a` (up to rounding) when
    /// the circles touch at the tangent point.
    pub p_on_b: [f64; 2],
    /// External or internal tangent.
    pub kind: TangentKind,
    /// Unit normal of the line, pointing from the center of `a` to `p_on_a`.
    /// It fixes the line direction even when `p_on_a == p_on_b`.
    pub normal: [f64; 2],
}

/// How a constructed tangent circle touches its second entity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Contact {
    /// Tangent to a line, with the center on the given side.
    Line(Side),
    /// Tangent to a circle, from outside or inside.
    Circle(TangentKind),
}

/// A circle of a requested radius tangent to two entities `a` and `b`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TangentCircle {
    pub center: [f64; 2],
    pub radius: f64,
    /// Tangent point on entity `a` (always a line).
    pub p_on_a: [f64; 2],
    /// Tangent point on entity `b`.
    pub p_on_b: [f64; 2],
    /// Side of line `a` the center lies on.
    pub side_a: Side,
    /// How the circle touches entity `b`.
    pub contact_b: Contact,
}

/// Why a tangent construction failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TangentError {
    /// An input or computed output is NaN or infinite.
    NonFinite,
    /// A radius is zero or negative.
    NonPositiveRadius,
    /// The configuration is degenerate: concentric circles or a line given
    /// by two equal points.
    Coincident,
    /// The configuration has no isolated solution (for example parallel
    /// lines for a fillet circle).
    NoSolution,
}

impl fmt::Display for TangentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            TangentError::NonFinite => "non-finite input or result",
            TangentError::NonPositiveRadius => "radius must be positive",
            TangentError::Coincident => "coincident or concentric input",
            TangentError::NoSolution => "no isolated tangent solution",
        };
        f.write_str(msg)
    }
}

impl std::error::Error for TangentError {}

/// Tangent points on circle `c` of the tangent lines through point `p`.
///
/// Returns no points for `p` strictly inside the circle, one point (the
/// projection of `p` onto the circle) for `p` on the circle within a band of
/// `CLASSIFY_TOL * r`, and two points for `p` outside. With `u` the unit
/// vector from the center towards `p` and `alpha = acos(r / d)`, the points
/// are `c + r * rot(u, +alpha)` followed by `c + r * rot(u, -alpha)`.
pub fn point_circle_tangents(p: [f64; 2], c: &Circle2) -> Result<Vec<[f64; 2]>, TangentError> {
    if !finite2(p) {
        return Err(TangentError::NonFinite);
    }
    c.validate()?;
    let center = c.center();
    let v = sub(p, center);
    let d = norm(v);
    if !d.is_finite() {
        return Err(TangentError::NonFinite);
    }
    let tol = CLASSIFY_TOL * c.r;
    if d < c.r - tol {
        return Ok(Vec::new());
    }
    let u = div(v, d);
    let out = if d <= c.r + tol {
        vec![add(center, scale(u, c.r))]
    } else {
        let cos_a = c.r / d;
        let sin_a = (1.0 - cos_a * cos_a).max(0.0).sqrt();
        Side::BOTH
            .iter()
            .map(|s| add(center, scale(rotate(u, cos_a, s.sign() * sin_a), c.r)))
            .collect()
    };
    ensure_finite_points(&out)?;
    Ok(out)
}

/// Common tangent lines of circles `a` and `b`.
///
/// With `d` the center distance, `u` the unit vector from `a` to `b` and
/// `n = rot(u, theta)` the line normal:
///
/// - external lines use `theta = ±acos((ra - rb) / d)`, tangent points
///   `ca + ra n` and `cb + rb n`;
/// - internal lines use `theta = ±acos((ra + rb) / d)`, tangent points
///   `ca + ra n` and `cb - rb n`.
///
/// Degeneracies (band `CLASSIFY_TOL * max(ra, rb)`): concentric circles give
/// [`TangentError::Coincident`]; one circle strictly inside the other gives
/// no lines; internal touching gives one external line; external touching
/// gives two external lines and one internal line; separated circles give
/// four lines. Output order is by kind (external first), then side (`+`
/// before `-`).
pub fn circle_circle_tangents(a: &Circle2, b: &Circle2) -> Result<Vec<TangentLine>, TangentError> {
    a.validate()?;
    b.validate()?;
    let ca = a.center();
    let cb = b.center();
    let v = sub(cb, ca);
    let d = norm(v);
    if !d.is_finite() {
        return Err(TangentError::NonFinite);
    }
    let tol = CLASSIFY_TOL * a.r.max(b.r);
    if d <= tol {
        return Err(TangentError::Coincident);
    }
    let u = div(v, d);
    let diff = a.r - b.r;
    let sum = a.r + b.r;
    let mut out = Vec::with_capacity(4);

    let push = |out: &mut Vec<TangentLine>, kind: TangentKind, n: [f64; 2]| {
        let p_on_a = add(ca, scale(n, a.r));
        let rb = match kind {
            TangentKind::External => b.r,
            TangentKind::Internal => -b.r,
        };
        let p_on_b = add(cb, scale(n, rb));
        out.push(TangentLine {
            p_on_a,
            p_on_b,
            kind,
            normal: n,
        });
    };

    // External tangents.
    if d < diff.abs() - tol {
        return Ok(out);
    }
    if d <= diff.abs() + tol {
        // Internal touching: the single common tangent at the contact point.
        let n = if diff > 0.0 { u } else { scale(u, -1.0) };
        push(&mut out, TangentKind::External, n);
        ensure_finite_lines(&out)?;
        return Ok(out);
    }
    let cos_e = diff / d;
    let sin_e = (1.0 - cos_e * cos_e).max(0.0).sqrt();
    for s in Side::BOTH {
        push(
            &mut out,
            TangentKind::External,
            rotate(u, cos_e, s.sign() * sin_e),
        );
    }

    // Internal tangents.
    if d >= sum - tol {
        if d <= sum + tol {
            // External touching: the internal tangent through the contact.
            push(&mut out, TangentKind::Internal, u);
        } else {
            let cos_i = sum / d;
            let sin_i = (1.0 - cos_i * cos_i).max(0.0).sqrt();
            for s in Side::BOTH {
                push(
                    &mut out,
                    TangentKind::Internal,
                    rotate(u, cos_i, s.sign() * sin_i),
                );
            }
        }
    }
    ensure_finite_lines(&out)?;
    Ok(out)
}

/// Fillet-style circles of radius `r` tangent to lines `a` and `b`.
///
/// The center is the intersection of the offset lines `n_a . (X - a.a) =
/// s_a r` and `n_b . (X - b.a) = s_b r`. One circle is returned per sign
/// quadrant, ordered `(+,+)`, `(+,-)`, `(-,+)`, `(-,-)` for `(s_a, s_b)`.
/// Parallel lines (no isolated solution) give [`TangentError::NoSolution`].
pub fn tangent_circles_line_line(
    a: &Line2,
    b: &Line2,
    r: f64,
) -> Result<Vec<TangentCircle>, TangentError> {
    let (_, na) = a.frame()?;
    let (_, nb) = b.frame()?;
    validate_radius(r)?;
    let det = cross(na, nb);
    if det.abs() <= PARALLEL_TOL {
        return Err(TangentError::NoSolution);
    }
    // Solve relative to `a.a` to limit cancellation: n_a . Y = s_a r and
    // n_b . Y = n_b . (b.a - a.a) + s_b r with X = a.a + Y.
    let base_b = dot(nb, sub(b.a, a.a));
    let mut out = Vec::with_capacity(4);
    for sa in Side::BOTH {
        for sb in Side::BOTH {
            let h1 = sa.sign() * r;
            let h2 = base_b + sb.sign() * r;
            let y = [
                (h1 * nb[1] - h2 * na[1]) / det,
                (na[0] * h2 - nb[0] * h1) / det,
            ];
            let center = add(a.a, y);
            let p_on_a = sub(center, scale(na, sa.sign() * r));
            let p_on_b = sub(center, scale(nb, sb.sign() * r));
            out.push(TangentCircle {
                center,
                radius: r,
                p_on_a,
                p_on_b,
                side_a: sa,
                contact_b: Contact::Line(sb),
            });
        }
    }
    ensure_finite_circles(&out)?;
    Ok(out)
}

/// Circles of radius `r` tangent to line `a` and circle `b`.
///
/// The center lies on an offset line `n . (X - a.a) = s r` and on an offset
/// circle of radius `R + r` (external contact) or `|R - r|` (internal
/// contact; skipped when `r == R`, where the tangent circle would coincide
/// with `b`). Each offset line meets each offset circle in 0, 1 (tangency
/// band `CLASSIFY_TOL * max(R, r)`) or 2 points. Output order is by contact
/// kind (external first), then line side (`+` before `-`), then position
/// along the line direction (`+t` before `-t`).
pub fn tangent_circles_line_circle(
    a: &Line2,
    b: &Circle2,
    r: f64,
) -> Result<Vec<TangentCircle>, TangentError> {
    let (t, n) = a.frame()?;
    b.validate()?;
    validate_radius(r)?;
    let cb = b.center();
    let tol = CLASSIFY_TOL * b.r.max(r);
    // Signed distance of the circle center from line `a`.
    let dist_c = dot(n, sub(cb, a.a));
    if !dist_c.is_finite() {
        return Err(TangentError::NonFinite);
    }
    let mut out = Vec::new();
    for kind in [TangentKind::External, TangentKind::Internal] {
        let rho = match kind {
            TangentKind::External => b.r + r,
            TangentKind::Internal => (b.r - r).abs(),
        };
        if !rho.is_finite() {
            return Err(TangentError::NonFinite);
        }
        if kind == TangentKind::Internal && rho <= tol {
            continue;
        }
        for side in Side::BOTH {
            // Signed distance of the circle center from the offset line.
            let delta = dist_c - side.sign() * r;
            if delta.abs() > rho + tol {
                continue;
            }
            let foot = sub(cb, scale(n, delta));
            let centers: Vec<[f64; 2]> = if delta.abs() >= rho - tol {
                vec![foot]
            } else {
                // Normalize by `rho` before squaring so large or tiny
                // configurations neither overflow nor underflow.
                let q = delta / rho;
                let w = rho * ((1.0 - q) * (1.0 + q)).max(0.0).sqrt();
                vec![add(foot, scale(t, w)), sub(foot, scale(t, w))]
            };
            for center in centers {
                let p_on_a = sub(center, scale(n, side.sign() * r));
                let to_center = sub(center, cb);
                let len = norm(to_center);
                if !(len.is_finite() && len > 0.0) {
                    return Err(TangentError::NonFinite);
                }
                let dir = div(to_center, len);
                let reach = if kind == TangentKind::Internal && r > b.r {
                    -b.r
                } else {
                    b.r
                };
                let p_on_b = add(cb, scale(dir, reach));
                out.push(TangentCircle {
                    center,
                    radius: r,
                    p_on_a,
                    p_on_b,
                    side_a: side,
                    contact_b: Contact::Circle(kind),
                });
            }
        }
    }
    ensure_finite_circles(&out)?;
    Ok(out)
}

/// Verifies a point-to-circle tangent: `t` lies on `c` and the radius at `t`
/// is perpendicular to the line from `t` to `p`, within
/// `VERIFY_TOL * scale` where `scale` is the largest of the radius and the
/// absolute coordinates involved.
///
/// Non-finite inputs and non-positive radii fail the check.
pub fn check_point_tangent(p: [f64; 2], c: &Circle2, t: [f64; 2]) -> bool {
    if !(finite2(p) && finite2(t) && c.validate().is_ok()) {
        return false;
    }
    let s = scale_of(&[p, c.center(), t], &[c.r]);
    if !s.is_finite() {
        return false;
    }
    let tol = VERIFY_TOL * s;
    let radial = sub(t, c.center());
    let on_circle = (norm(radial) - c.r).abs() <= tol;
    // `|radial . (p - t)| / r <= VERIFY_TOL * s`, evaluated on vectors
    // divided by `s` so the product cannot overflow or underflow.
    let perpendicular = dot(div(radial, s), div(sub(p, t), s)).abs() * (s / c.r) <= VERIFY_TOL;
    on_circle && perpendicular
}

/// Verifies a common tangent line of `a` and `b`: both tangent points lie on
/// their circles, each radius is parallel to the line normal (so it is
/// perpendicular to the line), both points lie on one line, and the circle
/// sides match the tangent kind. Non-finite inputs and non-positive radii
/// fail the check.
pub fn check_tangent_line(a: &Circle2, b: &Circle2, line: &TangentLine) -> bool {
    if !(a.validate().is_ok()
        && b.validate().is_ok()
        && finite2(line.p_on_a)
        && finite2(line.p_on_b)
        && finite2(line.normal))
    {
        return false;
    }
    let s = scale_of(
        &[a.center(), b.center(), line.p_on_a, line.p_on_b],
        &[a.r, b.r],
    );
    if !s.is_finite() {
        return false;
    }
    let tol = VERIFY_TOL * s;
    let n = line.normal;
    if (norm(n) - 1.0).abs() > 1e-12 {
        return false;
    }
    let ra = sub(line.p_on_a, a.center());
    let rb = sub(line.p_on_b, b.center());
    let rb_signed = match line.kind {
        TangentKind::External => b.r,
        TangentKind::Internal => -b.r,
    };
    (norm(ra) - a.r).abs() <= tol
        && (norm(rb) - b.r).abs() <= tol
        && cross(ra, n).abs() <= tol
        && cross(rb, n).abs() <= tol
        && (dot(ra, n) - a.r).abs() <= tol
        && (dot(rb, n) - rb_signed).abs() <= tol
        && dot(sub(line.p_on_b, line.p_on_a), n).abs() <= tol
}

/// Verifies a tangent circle against line `a` and line `b`. Non-finite
/// inputs and non-positive radii fail the check.
pub fn check_tangent_circle_lines(a: &Line2, b: &Line2, c: &TangentCircle) -> bool {
    let Contact::Line(side_b) = c.contact_b else {
        return false;
    };
    if !(valid_line(a) && valid_line(b) && valid_tangent_circle(c)) {
        return false;
    }
    let s = scale_of(
        &[a.a, a.b, b.a, b.b, c.center, c.p_on_a, c.p_on_b],
        &[c.radius],
    );
    if !s.is_finite() {
        return false;
    }
    let tol = VERIFY_TOL * s;
    check_line_contact(a, c, c.p_on_a, c.side_a, tol)
        && check_line_contact(b, c, c.p_on_b, side_b, tol)
}

/// Verifies a tangent circle against line `a` and circle `b`. Non-finite
/// inputs and non-positive radii fail the check.
pub fn check_tangent_circle_line_circle(a: &Line2, b: &Circle2, c: &TangentCircle) -> bool {
    let Contact::Circle(kind) = c.contact_b else {
        return false;
    };
    if !(valid_line(a) && b.validate().is_ok() && valid_tangent_circle(c)) {
        return false;
    }
    let s = scale_of(
        &[a.a, a.b, b.center(), c.center, c.p_on_a, c.p_on_b],
        &[b.r, c.radius],
    );
    if !s.is_finite() {
        return false;
    }
    let tol = VERIFY_TOL * s;
    if !check_line_contact(a, c, c.p_on_a, c.side_a, tol) {
        return false;
    }
    let expected = match kind {
        TangentKind::External => b.r + c.radius,
        TangentKind::Internal => (b.r - c.radius).abs(),
    };
    let rb = sub(c.p_on_b, b.center());
    let rc = sub(c.p_on_b, c.center);
    let centers = sub(c.center, b.center());
    // Both radii at the contact lie on the line of centers, so they share
    // the normal of the common tangent there. The cross products are taken
    // on vectors divided by `s` (`|cross| / s <= VERIFY_TOL * s`) so they
    // cannot overflow or underflow.
    let centers_s = div(centers, s);
    (norm(centers) - expected).abs() <= tol
        && (norm(rb) - b.r).abs() <= tol
        && (norm(rc) - c.radius).abs() <= tol
        && cross(div(rb, s), centers_s).abs() <= VERIFY_TOL
        && cross(div(rc, s), centers_s).abs() <= VERIFY_TOL
}

fn check_line_contact(l: &Line2, c: &TangentCircle, p: [f64; 2], side: Side, tol: f64) -> bool {
    let Ok((_, n)) = l.frame() else {
        return false;
    };
    let radial = sub(c.center, p);
    dot(sub(p, l.a), n).abs() <= tol
        && cross(radial, n).abs() <= tol
        && (dot(radial, n) - side.sign() * c.radius).abs() <= tol
}

fn valid_line(l: &Line2) -> bool {
    finite2(l.a) && finite2(l.b)
}

fn valid_tangent_circle(c: &TangentCircle) -> bool {
    c.radius.is_finite()
        && c.radius > 0.0
        && finite2(c.center)
        && finite2(c.p_on_a)
        && finite2(c.p_on_b)
}

fn validate_radius(r: f64) -> Result<(), TangentError> {
    if !r.is_finite() {
        return Err(TangentError::NonFinite);
    }
    if r <= 0.0 {
        return Err(TangentError::NonPositiveRadius);
    }
    Ok(())
}

fn scale_of(points: &[[f64; 2]], radii: &[f64]) -> f64 {
    let p = points
        .iter()
        .flat_map(|p| p.iter())
        .fold(0.0_f64, |m, v| m.max(v.abs()));
    radii.iter().fold(p, |m, r| m.max(r.abs()))
}

fn ensure_finite_points(points: &[[f64; 2]]) -> Result<(), TangentError> {
    if points.iter().all(|p| finite2(*p)) {
        Ok(())
    } else {
        Err(TangentError::NonFinite)
    }
}

fn ensure_finite_lines(lines: &[TangentLine]) -> Result<(), TangentError> {
    if lines
        .iter()
        .all(|l| finite2(l.p_on_a) && finite2(l.p_on_b) && finite2(l.normal))
    {
        Ok(())
    } else {
        Err(TangentError::NonFinite)
    }
}

fn ensure_finite_circles(circles: &[TangentCircle]) -> Result<(), TangentError> {
    if circles
        .iter()
        .all(|c| finite2(c.center) && finite2(c.p_on_a) && finite2(c.p_on_b))
    {
        Ok(())
    } else {
        Err(TangentError::NonFinite)
    }
}

fn finite2(p: [f64; 2]) -> bool {
    p[0].is_finite() && p[1].is_finite()
}

fn add(a: [f64; 2], b: [f64; 2]) -> [f64; 2] {
    [a[0] + b[0], a[1] + b[1]]
}

fn sub(a: [f64; 2], b: [f64; 2]) -> [f64; 2] {
    [a[0] - b[0], a[1] - b[1]]
}

fn scale(a: [f64; 2], k: f64) -> [f64; 2] {
    [a[0] * k, a[1] * k]
}

/// Divides componentwise; unlike `scale(a, 1.0 / k)` this does not overflow
/// for tiny `k`.
fn div(a: [f64; 2], k: f64) -> [f64; 2] {
    [a[0] / k, a[1] / k]
}

fn dot(a: [f64; 2], b: [f64; 2]) -> f64 {
    a[0] * b[0] + a[1] * b[1]
}

fn cross(a: [f64; 2], b: [f64; 2]) -> f64 {
    a[0] * b[1] - a[1] * b[0]
}

fn norm(a: [f64; 2]) -> f64 {
    a[0].hypot(a[1])
}

fn perp(a: [f64; 2]) -> [f64; 2] {
    [-a[1], a[0]]
}

/// Rotates `u` by the angle with cosine `c` and sine `s`.
fn rotate(u: [f64; 2], c: f64, s: f64) -> [f64; 2] {
    [c * u[0] - s * u[1], s * u[0] + c * u[1]]
}
