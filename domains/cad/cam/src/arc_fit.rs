//! Tolerance-bounded G2/G3 arc fitting of polyline toolpaths.
//!
//! [`fit_arcs`] replaces runs of densely sampled polyline points with circular
//! arcs (or straight lines) so that a controller receives far fewer blocks
//! while the cut stays within a caller-chosen tolerance of the input path.
//!
//! The fit is greedy: from the current point it finds the longest run of
//! points that a single [`Seg::Line`] can represent and the longest run a
//! single [`Seg::Arc`] can represent, emits whichever covers more points
//! (lines win ties), and continues from the end of that run.
//!
//! An arc run `p[i..=j]` is accepted only when
//!
//! * it has at least [`ArcFitParams::min_points`] points;
//! * its circle passes exactly through `p[i]` and `p[j]` (the centre lies on
//!   their perpendicular bisector, chosen by least squares over the
//!   intermediate points);
//! * every intermediate point and every chord midpoint lies within
//!   [`ArcFitParams::tolerance`] of the circle;
//! * the points advance monotonically around the centre in one direction (no
//!   reversal) and the total sweep is at most [`MAX_ARC_SWEEP`] (half a turn),
//!   so arcs never sweep a full revolution;
//! * its radius lies in `[min_radius, max_radius]`; otherwise the run falls
//!   back to lines.
//!
//! A line run is accepted when every intermediate point lies within tolerance
//! of the segment and the points never step backwards along it, so each
//! polyline step adds at most `2 * tolerance` of lateral travel.
//!
//! Guarantees of the output:
//!
//! * it is continuous: each segment's `from` equals the previous segment's
//!   `to` bit for bit, and the path starts and ends at the input endpoints;
//! * every input point is within `tolerance` of the output path;
//! * its total length differs from the polyline length by at most
//!   `2 * tolerance * (n - 1)` for `n` deduplicated input points;
//! * it is a pure function of its inputs (deterministic on every platform).

use std::f64::consts::{PI, TAU};
use std::fmt;

/// Largest sweep, in radians, of an emitted arc (half a turn).
///
/// Capping arcs at a half turn keeps every arc unambiguous for controllers
/// and guarantees that a closed circle is emitted as at least two arcs.
pub const MAX_ARC_SWEEP: f64 = PI;

/// Slack added to [`MAX_ARC_SWEEP`] so exactly half-circle samples still fit.
const SWEEP_SLACK: f64 = 1e-9;

/// Relative collinearity threshold used by [`circle_through`].
const COLLINEAR_REL: f64 = 1e-12;

/// A point in the XY plane.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pt {
    pub x: f64,
    pub y: f64,
}

impl Pt {
    /// Creates a point.
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }

    /// Euclidean distance to `other`.
    pub fn dist(self, other: Pt) -> f64 {
        (self.x - other.x).hypot(self.y - other.y)
    }

    fn sub(self, other: Pt) -> Pt {
        Pt::new(self.x - other.x, self.y - other.y)
    }

    fn add(self, other: Pt) -> Pt {
        Pt::new(self.x + other.x, self.y + other.y)
    }

    fn scale(self, s: f64) -> Pt {
        Pt::new(self.x * s, self.y * s)
    }

    fn dot(self, other: Pt) -> f64 {
        self.x * other.x + self.y * other.y
    }

    fn cross(self, other: Pt) -> f64 {
        self.x * other.y - self.y * other.x
    }

    fn norm(self) -> f64 {
        self.x.hypot(self.y)
    }

    fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite()
    }
}

/// One output segment of the fitted path.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Seg {
    /// Straight move (`G1`).
    Line { from: Pt, to: Pt },
    /// Circular move around `center`: counter-clockwise (`G3`) when `ccw`,
    /// clockwise (`G2`) otherwise. The radius is `|from - center|`.
    Arc {
        from: Pt,
        to: Pt,
        center: Pt,
        ccw: bool,
    },
}

impl Seg {
    /// Start point of the segment.
    pub fn from(&self) -> Pt {
        match *self {
            Seg::Line { from, .. } | Seg::Arc { from, .. } => from,
        }
    }

    /// End point of the segment.
    pub fn to(&self) -> Pt {
        match *self {
            Seg::Line { to, .. } | Seg::Arc { to, .. } => to,
        }
    }

    /// Radius of an arc (`|from - center|`), `None` for a line.
    pub fn radius(&self) -> Option<f64> {
        match *self {
            Seg::Line { .. } => None,
            Seg::Arc { from, center, .. } => Some(from.dist(center)),
        }
    }

    /// Unsigned angle, in radians in `[0, 2π)`, an arc sweeps from `from` to
    /// `to` in its direction; `0` for a line.
    pub fn sweep(&self) -> f64 {
        match *self {
            Seg::Line { .. } => 0.0,
            Seg::Arc {
                from,
                to,
                center,
                ccw,
            } => {
                let a0 = (from.y - center.y).atan2(from.x - center.x);
                let a1 = (to.y - center.y).atan2(to.x - center.x);
                let raw = if ccw { a1 - a0 } else { a0 - a1 };
                let wrapped = raw.rem_euclid(TAU);
                if wrapped >= TAU { 0.0 } else { wrapped }
            }
        }
    }

    /// Path length of the segment.
    pub fn length(&self) -> f64 {
        match *self {
            Seg::Line { from, to } => from.dist(to),
            Seg::Arc { .. } => self.radius().unwrap_or(0.0) * self.sweep(),
        }
    }

    /// Point at fraction `t` (clamped to `[0, 1]`) of the way along the
    /// segment; `t = 0` is `from` and `t = 1` is `to` exactly.
    pub fn point_at(&self, t: f64) -> Pt {
        let t = if t.is_nan() { 0.0 } else { t.clamp(0.0, 1.0) };
        if t == 0.0 {
            return self.from();
        }
        if t == 1.0 {
            return self.to();
        }
        match *self {
            Seg::Line { from, to } => from.add(to.sub(from).scale(t)),
            Seg::Arc {
                from, center, ccw, ..
            } => {
                let r = from.dist(center);
                let a0 = (from.y - center.y).atan2(from.x - center.x);
                let signed = if ccw { self.sweep() } else { -self.sweep() };
                let a = a0 + signed * t;
                Pt::new(center.x + r * a.cos(), center.y + r * a.sin())
            }
        }
    }

    /// RS-274 block for this segment: `G1 X.. Y..` for a line, or
    /// `G2`/`G3 X.. Y.. I.. J..` for an arc with `I`/`J` the centre offset
    /// relative to `from`. Numbers use `precision` decimal places; negative
    /// zero is printed as zero.
    pub fn to_gcode(&self, precision: usize) -> String {
        match *self {
            Seg::Line { to, .. } => format!(
                "G1 X{} Y{}",
                fmt_num(to.x, precision),
                fmt_num(to.y, precision)
            ),
            Seg::Arc {
                from,
                to,
                center,
                ccw,
            } => format!(
                "{} X{} Y{} I{} J{}",
                if ccw { "G3" } else { "G2" },
                fmt_num(to.x, precision),
                fmt_num(to.y, precision),
                fmt_num(center.x - from.x, precision),
                fmt_num(center.y - from.y, precision)
            ),
        }
    }
}

fn fmt_num(v: f64, precision: usize) -> String {
    let s = format!("{v:.precision$}");
    match s.strip_prefix('-') {
        Some(rest) if rest.bytes().all(|b| b == b'0' || b == b'.') => rest.to_string(),
        _ => s,
    }
}

/// Parameters of [`fit_arcs`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ArcFitParams {
    /// Maximum allowed deviation between the input points (and chord
    /// midpoints) and the output path. Must be finite and `> 0`.
    pub tolerance: f64,
    /// Smallest radius emitted as an arc. Must be finite and `>= 0`.
    pub min_radius: f64,
    /// Largest radius emitted as an arc. Must be finite and `>= min_radius`.
    pub max_radius: f64,
    /// Minimum number of input points an arc must cover. Must be `>= 3`.
    pub min_points: usize,
}

impl Default for ArcFitParams {
    fn default() -> Self {
        Self {
            tolerance: 0.001,
            min_radius: 0.0,
            max_radius: 10_000.0,
            min_points: 3,
        }
    }
}

impl ArcFitParams {
    fn validate(&self) -> Result<(), ArcFitError> {
        let ok = self.tolerance.is_finite()
            && self.tolerance > 0.0
            && self.min_radius.is_finite()
            && self.min_radius >= 0.0
            && self.max_radius.is_finite()
            && self.min_radius <= self.max_radius
            && self.min_points >= 3;
        if ok {
            Ok(())
        } else {
            Err(ArcFitError::InvalidParams)
        }
    }
}

/// Errors returned by [`fit_arcs`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArcFitError {
    /// An input coordinate is NaN or infinite.
    NonFinite,
    /// The parameters are out of range (see [`ArcFitParams`]).
    InvalidParams,
    /// Fewer than two distinct points after dropping consecutive duplicates.
    TooFewPoints,
}

impl fmt::Display for ArcFitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            ArcFitError::NonFinite => "input point coordinate is NaN or infinite",
            ArcFitError::InvalidParams => "arc fit parameters are out of range",
            ArcFitError::TooFewPoints => "need at least two distinct points",
        };
        f.write_str(msg)
    }
}

impl std::error::Error for ArcFitError {}

/// Circle through three points as `(center, radius)`.
///
/// Returns `None` when the points are collinear (or coincident) within a
/// relative tolerance of `1e-12`, or any coordinate is non-finite.
pub fn circle_through(a: Pt, b: Pt, c: Pt) -> Option<(Pt, f64)> {
    if !(a.is_finite() && b.is_finite() && c.is_finite()) {
        return None;
    }
    let ab = b.sub(a);
    let ac = c.sub(a);
    let d = 2.0 * ab.cross(ac);
    let scale = ab.norm() * ac.norm();
    if scale == 0.0 || d.abs() <= COLLINEAR_REL * 2.0 * scale {
        return None;
    }
    let ab2 = ab.dot(ab);
    let ac2 = ac.dot(ac);
    let ux = (ac.y * ab2 - ab.y * ac2) / d;
    let uy = (ab.x * ac2 - ac.x * ab2) / d;
    let rel = Pt::new(ux, uy);
    let center = a.add(rel);
    let r = rel.norm();
    if center.is_finite() && r.is_finite() {
        Some((center, r))
    } else {
        None
    }
}

/// Fits lines and arcs to `points` within `params.tolerance`.
///
/// Consecutive duplicate points are dropped first. See the module
/// documentation for the acceptance rules and output guarantees.
///
/// # Errors
///
/// * [`ArcFitError::InvalidParams`] when `params` are out of range;
/// * [`ArcFitError::NonFinite`] when any coordinate is NaN or infinite;
/// * [`ArcFitError::TooFewPoints`] when fewer than two distinct points remain.
pub fn fit_arcs(points: &[Pt], params: &ArcFitParams) -> Result<Vec<Seg>, ArcFitError> {
    params.validate()?;
    if points.iter().any(|p| !p.is_finite()) {
        return Err(ArcFitError::NonFinite);
    }
    let mut pts: Vec<Pt> = Vec::with_capacity(points.len());
    for &p in points {
        if pts.last() != Some(&p) {
            pts.push(p);
        }
    }
    if pts.len() < 2 {
        return Err(ArcFitError::TooFewPoints);
    }

    let n = pts.len();
    let mut segs = Vec::new();
    let mut i = 0;
    while i + 1 < n {
        let line_end = longest_line(&pts, i, params.tolerance);
        match longest_arc(&pts, i, params) {
            Some((arc_end, center, ccw)) if arc_end > line_end => {
                segs.push(Seg::Arc {
                    from: pts[i],
                    to: pts[arc_end],
                    center,
                    ccw,
                });
                i = arc_end;
            }
            _ => {
                segs.push(Seg::Line {
                    from: pts[i],
                    to: pts[line_end],
                });
                i = line_end;
            }
        }
    }
    Ok(segs)
}

/// Largest `j > i` such that `pts[i..=j]` is representable by one line.
fn longest_line(pts: &[Pt], i: usize, tol: f64) -> usize {
    let mut best = i + 1;
    for j in i + 2..pts.len() {
        if line_fits(&pts[i..=j], tol) {
            best = j;
        } else {
            break;
        }
    }
    best
}

fn line_fits(run: &[Pt], tol: f64) -> bool {
    let a = run[0];
    let b = run[run.len() - 1];
    let ab = b.sub(a);
    let len = ab.norm();
    // Fail closed when the chord overflows or vanishes: every later test
    // relies on a finite, positive length and unit direction.
    if !len.is_finite() || len == 0.0 {
        return false;
    }
    let u = ab.scale(1.0 / len);
    if !u.is_finite() {
        return false;
    }
    let inner = &run[1..run.len() - 1];
    // Every distance must be a number within tolerance: a NaN fails closed.
    let within = |p: Pt| dist_to_segment(p, a, u, len) <= tol;
    if !inner.iter().all(|&p| within(p)) {
        return false;
    }
    // No backtracking: each step advances along `u`, so its length exceeds
    // its forward advance by at most the corridor width `2 * tol`.
    run.windows(2).all(|w| w[1].sub(w[0]).dot(u) >= 0.0)
}

/// Distance from `p` to the segment from `a` along unit direction `u` for
/// length `len`. Projects onto `u` directly so no squared length is formed.
fn dist_to_segment(p: Pt, a: Pt, u: Pt, len: f64) -> f64 {
    let ap = p.sub(a);
    let s = ap.dot(u).clamp(0.0, len);
    ap.sub(u.scale(s)).norm()
}

/// Longest accepted arc run starting at `i`, as `(end, center, ccw)`.
fn longest_arc(pts: &[Pt], i: usize, params: &ArcFitParams) -> Option<(usize, Pt, bool)> {
    let mut best = None;
    for j in i + 2..pts.len() {
        match arc_fits(&pts[i..=j], params) {
            Some((center, ccw)) => best = Some((j, center, ccw)),
            None => break,
        }
    }
    match best {
        Some((j, _, _)) if j - i + 1 >= params.min_points => best,
        _ => None,
    }
}

/// Centre and direction of the arc through `run[0]` and `run[last]` that
/// fits every point of `run`, or `None` when the run is not an acceptable arc.
fn arc_fits(run: &[Pt], params: &ArcFitParams) -> Option<(Pt, bool)> {
    let origin = run[0];
    let last = run.len() - 1;
    let e = run[last].sub(origin);
    let chord = e.norm();
    if chord == 0.0 {
        return None;
    }
    // Centre c = m + t * nrm lies on the perpendicular bisector of the chord.
    // Each intermediate point q (relative to origin) on the circle satisfies
    // |c - q|^2 = |c|^2, i.e. a * t + b = 0 with a = -2 nrm.q and
    // b = |q|^2 - 2 m.q; solve for t by least squares.
    //
    // The sums are formed in chord-normalised coordinates (q / chord) so `saa`
    // is dimensionless, the collinearity threshold is scale invariant, and
    // squaring cannot overflow or underflow for large or tiny runs.
    let inv = 1.0 / chord;
    let mn = e.scale(0.5 * inv);
    let nrm = Pt::new(-e.y * inv, e.x * inv);
    let (mut saa, mut sab) = (0.0_f64, 0.0_f64);
    for &p in &run[1..last] {
        let q = p.sub(origin).scale(inv);
        let a = -2.0 * nrm.dot(q);
        let b = q.dot(q) - 2.0 * mn.dot(q);
        saa += a * a;
        sab += a * b;
    }
    if !saa.is_finite() || !sab.is_finite() || saa <= 1e-24 * (last - 1) as f64 {
        return None;
    }
    let t = -sab / saa;
    let c_rel = mn.add(nrm.scale(t)).scale(chord);
    let r = c_rel.norm();
    if !r.is_finite() || r < params.min_radius || r > params.max_radius || r == 0.0 {
        return None;
    }
    let center = origin.add(c_rel);
    if !center.is_finite() {
        return None;
    }

    let tol = params.tolerance;
    let off_circle = |p: Pt| (p.sub(origin).sub(c_rel).norm() - r).abs() > tol;
    if run[1..last].iter().any(|&p| off_circle(p)) {
        return None;
    }
    if run
        .windows(2)
        .any(|w| off_circle(w[0].add(w[1]).scale(0.5)))
    {
        return None;
    }

    // Points must advance around the centre in one direction.
    let mut total = 0.0_f64;
    let mut sign = 0.0_f64;
    for w in run.windows(2) {
        let v0 = w[0].sub(origin).sub(c_rel);
        let v1 = w[1].sub(origin).sub(c_rel);
        let delta = v0.cross(v1).atan2(v0.dot(v1));
        if delta == 0.0 || !delta.is_finite() {
            return None;
        }
        let s = delta.signum();
        if sign == 0.0 {
            sign = s;
        } else if s != sign {
            return None;
        }
        total += delta.abs();
    }
    if total > MAX_ARC_SWEEP + SWEEP_SLACK {
        return None;
    }
    let ccw = sign > 0.0;
    // The emitted arc must sweep the same way the samples do.
    let seg = Seg::Arc {
        from: run[0],
        to: run[last],
        center,
        ccw,
    };
    if (seg.sweep() - total).abs() > 1e-6 {
        return None;
    }
    Some((center, ccw))
}
