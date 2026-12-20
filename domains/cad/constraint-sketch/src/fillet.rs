//! Sketch fillet and chamfer construction.
//!
//! This module is self-contained: it defines its own small geometry types
//! ([`P2`], [`Seg`], [`Arc`]) and does not depend on [`crate::geom`].
//!
//! Conventions:
//!
//! - Angles are in radians. An [`Arc`] starts at `start_angle` and sweeps by
//!   the signed `sweep` (counter-clockwise positive).
//! - A fillet arc always runs from `tangent_a` (on the first entity) to
//!   `tangent_b` (on the second entity). Following the first trimmed entity,
//!   then the fillet arc, then the second trimmed entity gives a G1
//!   continuous path.
//! - Trimming keeps the orientation of the input: a trimmed segment keeps its
//!   `a -> b` order and a trimmed arc keeps the sign of its sweep.
//! - Every function validates its inputs and returns a [`FilletError`]
//!   instead of panicking on NaN, infinite, zero-length or out-of-range data.

use std::f64::consts::{PI, TAU};
use std::fmt;

/// Tolerance used to decide whether two segment endpoints coincide.
pub const SHARED_TOL: f64 = 1e-9;

/// Relative tolerance for parallel / collinear detection (sine of the angle).
const ANGLE_TOL: f64 = 1e-12;
/// Upper bound on the angular tolerance used to test whether a point lies on
/// a bounded arc, so small arcs never accept points far outside their span.
const MAX_ARC_ANGLE_TOL: f64 = 1e-6;

/// A point or vector in the sketch plane.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct P2 {
    pub x: f64,
    pub y: f64,
}

impl P2 {
    /// Creates a point.
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }

    fn add(self, o: Self) -> Self {
        Self::new(self.x + o.x, self.y + o.y)
    }

    fn sub(self, o: Self) -> Self {
        Self::new(self.x - o.x, self.y - o.y)
    }

    fn scale(self, s: f64) -> Self {
        Self::new(self.x * s, self.y * s)
    }

    fn dot(self, o: Self) -> f64 {
        self.x * o.x + self.y * o.y
    }

    fn cross(self, o: Self) -> f64 {
        self.x * o.y - self.y * o.x
    }

    fn len(self) -> f64 {
        self.x.hypot(self.y)
    }

    /// Counter-clockwise perpendicular.
    fn perp(self) -> Self {
        Self::new(-self.y, self.x)
    }

    fn dist(self, o: Self) -> f64 {
        self.sub(o).len()
    }

    fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite()
    }

    fn polar(angle: f64) -> Self {
        Self::new(angle.cos(), angle.sin())
    }
}

/// A line segment from `a` to `b`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Seg {
    pub a: P2,
    pub b: P2,
}

impl Seg {
    /// Creates a segment.
    pub const fn new(a: P2, b: P2) -> Self {
        Self { a, b }
    }

    /// Segment length.
    pub fn length(&self) -> f64 {
        self.a.dist(self.b)
    }
}

/// A circular arc. It starts at `start_angle` and sweeps by the signed
/// `sweep` (counter-clockwise positive).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Arc {
    pub center: P2,
    pub radius: f64,
    pub start_angle: f64,
    pub sweep: f64,
}

impl Arc {
    /// Angle of the end point.
    pub fn end_angle(&self) -> f64 {
        self.start_angle + self.sweep
    }

    /// Point at the given angle on the arc's circle.
    pub fn point_at(&self, angle: f64) -> P2 {
        self.center.add(P2::polar(angle).scale(self.radius))
    }

    /// Start point.
    pub fn start_point(&self) -> P2 {
        self.point_at(self.start_angle)
    }

    /// End point.
    pub fn end_point(&self) -> P2 {
        self.point_at(self.end_angle())
    }

    /// Unit tangent in the arc's direction of travel at `angle`.
    fn travel_dir(&self, angle: f64) -> P2 {
        let t = P2::polar(angle).perp();
        if self.sweep < 0.0 { t.scale(-1.0) } else { t }
    }

    /// Angular parameter of `angle` measured from the start in the sweep
    /// direction, in `[0, 2π)`.
    fn param(&self, angle: f64) -> f64 {
        let raw = if self.sweep < 0.0 {
            self.start_angle - angle
        } else {
            angle - self.start_angle
        };
        raw.rem_euclid(TAU)
    }

    /// Whether `angle` lies within the arc's span (with tolerance `tol`).
    fn contains_angle(&self, angle: f64, tol: f64) -> bool {
        let span = self.sweep.abs();
        if span >= TAU - tol {
            return true;
        }
        let p = self.param(angle);
        p <= span + tol || p >= TAU - tol
    }

    fn is_valid(&self) -> bool {
        self.center.is_finite()
            && self.radius.is_finite()
            && self.radius > 0.0
            && self.start_angle.is_finite()
            && self.sweep.is_finite()
            && self.sweep != 0.0
    }
}

/// A trimmed entity adjacent to a fillet.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Corner {
    Seg(Seg),
    Arc(Arc),
}

/// Result of a fillet construction.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FilletResult {
    /// The fillet arc, from `tangent_a` to `tangent_b`.
    pub arc: Arc,
    /// The first entity trimmed to end at `tangent_a`.
    pub trim_a: Corner,
    /// The second entity trimmed to end at `tangent_b`.
    pub trim_b: Corner,
    /// Tangent point on the first entity.
    pub tangent_a: P2,
    /// Tangent point on the second entity.
    pub tangent_b: P2,
}

/// Result of a chamfer construction.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ChamferResult {
    /// The chamfer segment, from the point on `a` to the point on `b`.
    pub seg: Seg,
    /// The first segment trimmed to the chamfer.
    pub trim_a: Seg,
    /// The second segment trimmed to the chamfer.
    pub trim_b: Seg,
}

/// Why a fillet or chamfer could not be built.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FilletError {
    /// The segments meet at a zero angle (they fold back onto each other).
    Parallel,
    /// The segments continue in a straight line (180° corner).
    Collinear,
    /// The radius (or chamfer distance) does not fit; `max` is the largest
    /// value that does.
    RadiusTooLarge { max: f64 },
    /// The radius or a chamfer distance is zero or negative.
    NonPositiveRadius,
    /// An input is NaN, infinite, zero-length or otherwise malformed.
    Degenerate,
    /// No fillet or chamfer satisfies the constraints.
    NoSolution,
    /// The two segments do not share an endpoint.
    NotShared,
}

impl fmt::Display for FilletError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Parallel => write!(f, "segments are parallel"),
            Self::Collinear => write!(f, "segments are collinear"),
            Self::RadiusTooLarge { max } => write!(f, "radius too large (max {max})"),
            Self::NonPositiveRadius => write!(f, "radius must be positive"),
            Self::Degenerate => write!(f, "degenerate input"),
            Self::NoSolution => write!(f, "no solution"),
            Self::NotShared => write!(f, "segments do not share an endpoint"),
        }
    }
}

impl std::error::Error for FilletError {}

/// A corner formed by two segments meeting at a shared vertex.
struct LineCorner {
    vertex: P2,
    /// Unit direction from the vertex along `a`.
    ua: P2,
    /// Unit direction from the vertex along `b`.
    ub: P2,
    la: f64,
    lb: f64,
    /// Whether `a.b` (rather than `a.a`) is the shared endpoint.
    a_shared_end: bool,
    /// Whether `b.b` (rather than `b.a`) is the shared endpoint.
    b_shared_end: bool,
    /// Interior angle at the vertex, in `(0, π)`.
    theta: f64,
    /// Cross product of `ua` and `ub`.
    cross: f64,
}

fn check_positive(v: f64) -> Result<(), FilletError> {
    if v.is_nan() || v.is_infinite() {
        Err(FilletError::Degenerate)
    } else if v <= 0.0 {
        Err(FilletError::NonPositiveRadius)
    } else {
        Ok(())
    }
}

fn line_corner(a: Seg, b: Seg) -> Result<LineCorner, FilletError> {
    if !(a.a.is_finite() && a.b.is_finite() && b.a.is_finite() && b.b.is_finite()) {
        return Err(FilletError::Degenerate);
    }
    let la = a.length();
    let lb = b.length();
    if !(la > SHARED_TOL && lb > SHARED_TOL) || !la.is_finite() || !lb.is_finite() {
        return Err(FilletError::Degenerate);
    }
    // Deterministic search order: end-to-start first (the usual polyline
    // orientation), then the remaining combinations.
    let pairs = [(true, false), (true, true), (false, false), (false, true)];
    let mut found = None;
    for (a_end, b_end) in pairs {
        let pa = if a_end { a.b } else { a.a };
        let pb = if b_end { b.b } else { b.a };
        if pa.dist(pb) <= SHARED_TOL {
            found = Some((a_end, b_end));
            break;
        }
    }
    let (a_shared_end, b_shared_end) = found.ok_or(FilletError::NotShared)?;
    let vertex = if a_shared_end { a.b } else { a.a };
    let far_a = if a_shared_end { a.a } else { a.b };
    let far_b = if b_shared_end { b.a } else { b.b };
    let ua = far_a.sub(vertex).scale(1.0 / la);
    // Measure `b`'s direction from its own shared endpoint so `ub` is a unit
    // vector even when `b` is short and the endpoints differ by up to
    // `SHARED_TOL`.
    let pb = if b_shared_end { b.b } else { b.a };
    let ub = far_b.sub(pb).scale(1.0 / lb);
    let cross = ua.cross(ub);
    let dot = ua.dot(ub);
    if cross.abs() <= ANGLE_TOL {
        return Err(if dot > 0.0 {
            FilletError::Parallel
        } else {
            FilletError::Collinear
        });
    }
    let theta = cross.abs().atan2(dot);
    Ok(LineCorner {
        vertex,
        ua,
        ub,
        la,
        lb,
        a_shared_end,
        b_shared_end,
        theta,
        cross,
    })
}

/// Replaces the shared endpoint of `s` with `p`, keeping its orientation.
fn trim_seg(s: Seg, shared_end: bool, p: P2) -> Seg {
    if shared_end {
        Seg::new(s.a, p)
    } else {
        Seg::new(p, s.b)
    }
}

/// Fillets the corner where segments `a` and `b` share an endpoint.
///
/// The tangent distance from the vertex is `r / tan(θ/2)`, where `θ` is the
/// interior angle. If it exceeds either segment length, the error carries
/// the largest radius that fits.
pub fn fillet_lines(a: Seg, b: Seg, r: f64) -> Result<FilletResult, FilletError> {
    check_positive(r)?;
    let c = line_corner(a, b)?;
    let half_tan = (c.theta * 0.5).tan();
    let max = c.la.min(c.lb) * half_tan;
    if r > max {
        return Err(FilletError::RadiusTooLarge { max });
    }
    // Clamp so the boundary radius trims exactly to the far endpoint.
    let t = (r / half_tan).min(c.la).min(c.lb);
    let tangent_a = c.vertex.add(c.ua.scale(t));
    let tangent_b = c.vertex.add(c.ub.scale(t));
    // Normal of `a` pointing to the side of `b`.
    let na = if c.cross > 0.0 {
        c.ua.perp()
    } else {
        c.ua.perp().scale(-1.0)
    };
    let center = tangent_a.add(na.scale(r));
    // Path a -> vertex -> b turns left when cross(-ua, ub) > 0.
    let turn = if c.cross < 0.0 { 1.0 } else { -1.0 };
    let start_angle = {
        let v = tangent_a.sub(center);
        v.y.atan2(v.x)
    };
    let sweep = turn * (PI - c.theta);
    if !(tangent_a.is_finite()
        && tangent_b.is_finite()
        && center.is_finite()
        && start_angle.is_finite()
        && sweep.is_finite())
    {
        return Err(FilletError::Degenerate);
    }
    let arc = Arc {
        center,
        radius: r,
        start_angle,
        sweep,
    };
    Ok(FilletResult {
        arc,
        trim_a: Corner::Seg(trim_seg(a, c.a_shared_end, tangent_a)),
        trim_b: Corner::Seg(trim_seg(b, c.b_shared_end, tangent_b)),
        tangent_a,
        tangent_b,
    })
}

/// Distance-distance chamfer: cuts `d1` along `a` and `d2` along `b` from the
/// shared vertex.
pub fn chamfer_lines(a: Seg, b: Seg, d1: f64, d2: f64) -> Result<ChamferResult, FilletError> {
    check_positive(d1)?;
    check_positive(d2)?;
    let c = line_corner(a, b)?;
    if d1 > c.la {
        return Err(FilletError::RadiusTooLarge { max: c.la });
    }
    if d2 > c.lb {
        return Err(FilletError::RadiusTooLarge { max: c.lb });
    }
    Ok(build_chamfer(a, b, &c, d1, d2))
}

/// Distance-angle chamfer: cuts `d` along `a`; the chamfer makes `angle`
/// (radians, inside the corner) with segment `a`.
pub fn chamfer_angle(a: Seg, b: Seg, d: f64, angle: f64) -> Result<ChamferResult, FilletError> {
    check_positive(d)?;
    if !angle.is_finite() || angle <= 0.0 || angle >= PI {
        return Err(FilletError::Degenerate);
    }
    let c = line_corner(a, b)?;
    // Triangle vertex / P1 / P2: angles θ at the vertex, `angle` at P1.
    let third = PI - c.theta - angle;
    if third <= ANGLE_TOL {
        return Err(FilletError::NoSolution);
    }
    // Law of sines: |V P2| / sin(angle) = d / sin(third).
    let ratio = angle.sin() / third.sin();
    let max = c.la.min(c.lb / ratio);
    if d > max {
        return Err(FilletError::RadiusTooLarge { max });
    }
    let d2 = (d * ratio).min(c.lb);
    Ok(build_chamfer(a, b, &c, d, d2))
}

fn build_chamfer(a: Seg, b: Seg, c: &LineCorner, d1: f64, d2: f64) -> ChamferResult {
    let p1 = c.vertex.add(c.ua.scale(d1));
    let p2 = c.vertex.add(c.ub.scale(d2));
    ChamferResult {
        seg: Seg::new(p1, p2),
        trim_a: trim_seg(a, c.a_shared_end, p1),
        trim_b: trim_seg(b, c.b_shared_end, p2),
    }
}

/// A curve participating in a general fillet.
#[derive(Clone, Copy)]
enum Curve {
    Line {
        seg: Seg,
        origin: P2,
        dir: P2,
        len: f64,
    },
    Circle(Arc),
}

impl Curve {
    fn from_seg(seg: Seg) -> Result<Self, FilletError> {
        if !(seg.a.is_finite() && seg.b.is_finite()) {
            return Err(FilletError::Degenerate);
        }
        let len = seg.length();
        if !len.is_finite() || len <= SHARED_TOL {
            return Err(FilletError::Degenerate);
        }
        Ok(Self::Line {
            seg,
            origin: seg.a,
            dir: seg.b.sub(seg.a).scale(1.0 / len),
            len,
        })
    }

    fn from_arc(arc: Arc) -> Result<Self, FilletError> {
        // Arcs no larger than the shared tolerance have no meaningful
        // angular resolution.
        if arc.is_valid() && arc.radius > SHARED_TOL {
            Ok(Self::Circle(arc))
        } else {
            Err(FilletError::Degenerate)
        }
    }

    fn scale(&self) -> f64 {
        match self {
            Self::Line { origin, len, .. } => origin.x.abs().max(origin.y.abs()).max(*len),
            Self::Circle(arc) => arc.center.x.abs().max(arc.center.y.abs()).max(arc.radius),
        }
    }

    /// Offset curves at distance `r`, as lines `(origin, dir)` or circles
    /// `(center, radius)`.
    fn offsets(&self, r: f64) -> Vec<Offset> {
        match *self {
            Self::Line { origin, dir, .. } => {
                let n = dir.perp();
                vec![
                    Offset::Line(origin.add(n.scale(r)), dir),
                    Offset::Line(origin.sub(n.scale(r)), dir),
                ]
            }
            Self::Circle(arc) => {
                let mut v = vec![Offset::Circle(arc.center, arc.radius + r)];
                let inner = (arc.radius - r).abs();
                if inner > SHARED_TOL * arc.radius.max(r) {
                    v.push(Offset::Circle(arc.center, inner));
                }
                v
            }
        }
    }

    /// Point on the (unbounded) curve at distance `r` from `center`.
    fn tangent_point(&self, center: P2, r: f64) -> Option<P2> {
        match *self {
            Self::Line { origin, dir, .. } => {
                let tau = center.sub(origin).dot(dir);
                Some(origin.add(dir.scale(tau)))
            }
            Self::Circle(arc) => {
                let v = center.sub(arc.center);
                let d = v.len();
                if d <= SHARED_TOL * arc.radius {
                    return None;
                }
                let u = v.scale(1.0 / d);
                let near = arc.center.add(u.scale(arc.radius));
                let far = arc.center.sub(u.scale(arc.radius));
                let en = (near.dist(center) - r).abs();
                let ef = (far.dist(center) - r).abs();
                Some(if en <= ef { near } else { far })
            }
        }
    }

    /// Whether a point already on the curve lies on the bounded entity.
    fn contains(&self, p: P2) -> bool {
        match *self {
            Self::Line {
                origin, dir, len, ..
            } => {
                let tau = p.sub(origin).dot(dir);
                let tol = SHARED_TOL * len.max(1.0);
                tau >= -tol && tau <= len + tol
            }
            Self::Circle(arc) => {
                let v = p.sub(arc.center);
                arc.contains_angle(v.y.atan2(v.x), arc_angle_tol(&arc))
            }
        }
    }

    /// Trims the entity at `p` so that it meets the fillet path, which runs
    /// along `path_dir` at `p`. When `incoming`, the entity is travelled
    /// before the fillet; otherwise after it.
    fn trim(&self, p: P2, path_dir: P2, incoming: bool) -> Corner {
        match *self {
            Self::Line { seg, .. } => {
                // Keep the endpoint behind `p` (incoming) or ahead of it.
                let sa = seg.a.sub(p).dot(path_dir);
                let sb = seg.b.sub(p).dot(path_dir);
                let keep_a = if incoming { sa <= sb } else { sa > sb };
                if keep_a {
                    Corner::Seg(Seg::new(seg.a, p))
                } else {
                    Corner::Seg(Seg::new(p, seg.b))
                }
            }
            Self::Circle(arc) => {
                let v = p.sub(arc.center);
                let angle = v.y.atan2(v.x);
                let along = arc.travel_dir(angle).dot(path_dir) > 0.0;
                let sign = arc.sweep.signum();
                let param = arc.param(angle);
                let span = arc.sweep.abs();
                // `contains` accepts points slightly outside the span; snap
                // those to the nearer endpoint (start for a wrap-around just
                // before it, end for an overshoot just past it).
                let param = if param > span {
                    if TAU - param <= param - span {
                        0.0
                    } else {
                        span
                    }
                } else {
                    param
                };
                // Keep start..p when the arc already flows into the path
                // (incoming) or flows against it (outgoing).
                if along == incoming {
                    Corner::Arc(Arc {
                        sweep: sign * param,
                        ..arc
                    })
                } else {
                    Corner::Arc(Arc {
                        start_angle: arc.start_angle + sign * param,
                        sweep: sign * (span - param),
                        ..arc
                    })
                }
            }
        }
    }
}

#[derive(Clone, Copy)]
enum Offset {
    Line(P2, P2),
    Circle(P2, f64),
}

/// Clamps a slightly negative discriminant to zero; `None` when clearly
/// negative.
fn sqrt_disc(h2: f64, scale2: f64) -> Option<f64> {
    if h2 >= 0.0 {
        Some(h2.sqrt())
    } else if h2 >= -1e-12 * scale2 {
        Some(0.0)
    } else {
        None
    }
}

fn intersect(p: Offset, q: Offset, out: &mut Vec<P2>) {
    match (p, q) {
        (Offset::Line(o1, d1), Offset::Line(o2, d2)) => {
            let den = d1.cross(d2);
            if den.abs() <= ANGLE_TOL {
                return;
            }
            let t = o2.sub(o1).cross(d2) / den;
            out.push(o1.add(d1.scale(t)));
        }
        (Offset::Line(o, d), Offset::Circle(c, rho))
        | (Offset::Circle(c, rho), Offset::Line(o, d)) => {
            let w = c.sub(o);
            let along = w.dot(d);
            let perp = d.cross(w);
            let Some(h) = sqrt_disc(rho * rho - perp * perp, rho * rho) else {
                return;
            };
            let foot = o.add(d.scale(along));
            out.push(foot.sub(d.scale(h)));
            if h > 0.0 {
                out.push(foot.add(d.scale(h)));
            }
        }
        (Offset::Circle(c1, r1), Offset::Circle(c2, r2)) => {
            let v = c2.sub(c1);
            let dist = v.len();
            let s = r1.max(r2).max(dist);
            if dist <= SHARED_TOL * s {
                return;
            }
            let e = v.scale(1.0 / dist);
            let a = (r1 * r1 - r2 * r2 + dist * dist) / (2.0 * dist);
            let Some(h) = sqrt_disc(r1 * r1 - a * a, s * s) else {
                return;
            };
            let foot = c1.add(e.scale(a));
            out.push(foot.sub(e.perp().scale(h)));
            if h > 0.0 {
                out.push(foot.add(e.perp().scale(h)));
            }
        }
    }
}

/// Angular tolerance matching `SHARED_TOL` along the arc, bounded so that
/// small arcs keep a tight span test.
fn arc_angle_tol(arc: &Arc) -> f64 {
    (SHARED_TOL * arc.radius.max(1.0) / arc.radius).min(MAX_ARC_ANGLE_TOL)
}

fn fillet_general(a: Curve, b: Curve, r: f64, hint: P2) -> Result<FilletResult, FilletError> {
    check_positive(r)?;
    if !hint.is_finite() {
        return Err(FilletError::Degenerate);
    }
    let mut centers = Vec::new();
    for oa in a.offsets(r) {
        for ob in b.offsets(r) {
            intersect(oa, ob, &mut centers);
        }
    }
    let scale = a.scale().max(b.scale()).max(r).max(1.0);
    let mut best: Option<(f64, FilletResult)> = None;
    for center in centers {
        if !center.is_finite() {
            continue;
        }
        let (Some(ta), Some(tb)) = (a.tangent_point(center, r), b.tangent_point(center, r)) else {
            continue;
        };
        if !(a.contains(ta) && b.contains(tb)) {
            continue;
        }
        if ta.dist(tb) <= SHARED_TOL * scale {
            continue;
        }
        let va = ta.sub(center);
        let vb = tb.sub(center);
        let start_angle = va.y.atan2(va.x);
        let sweep = va.cross(vb).atan2(va.dot(vb));
        if sweep == 0.0 || !sweep.is_finite() {
            continue;
        }
        let arc = Arc {
            center,
            radius: r,
            start_angle,
            sweep,
        };
        let dir_a = arc.travel_dir(start_angle);
        let dir_b = arc.travel_dir(arc.end_angle());
        let result = FilletResult {
            arc,
            trim_a: a.trim(ta, dir_a, true),
            trim_b: b.trim(tb, dir_b, false),
            tangent_a: ta,
            tangent_b: tb,
        };
        let d = center.dist(hint);
        // Strict comparison keeps the first candidate on ties.
        if best.as_ref().is_none_or(|(bd, _)| d < *bd) {
            best = Some((d, result));
        }
    }
    best.map(|(_, r)| r).ok_or(FilletError::NoSolution)
}

/// Fillets a segment and an arc with radius `r`.
///
/// Candidate centers are the intersections of the segment's offset lines
/// (±r) with the arc's offset circles (R+r and |R−r|). Candidates whose
/// tangent points fall outside the bounded segment or arc are discarded; of
/// the rest, the one closest to `hint` is chosen.
pub fn fillet_line_arc(seg: Seg, arc: Arc, r: f64, hint: P2) -> Result<FilletResult, FilletError> {
    check_positive(r)?;
    fillet_general(Curve::from_seg(seg)?, Curve::from_arc(arc)?, r, hint)
}

/// Fillets two arcs with radius `r`, choosing the candidate center closest to
/// `hint` among those whose tangent points lie on both arcs.
pub fn fillet_arcs(a: Arc, b: Arc, r: f64, hint: P2) -> Result<FilletResult, FilletError> {
    check_positive(r)?;
    fillet_general(Curve::from_arc(a)?, Curve::from_arc(b)?, r, hint)
}
