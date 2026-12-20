//! Trochoidal slot milling toolpath generator.
//!
//! A trochoidal toolpath clears a slot wider than the tool with a sequence of
//! overlapping circular loops whose centre advances along the slot centreline.
//! During revolution `k` the tool centre follows
//!
//! ```text
//! p(t) = c(s_k + f * (e_k - s_k)) + r * (cos(t) * T0 + sigma * sin(t) * N0)
//! ```
//!
//! with `f = t / (2 pi) - k` in `[0, 1]`, where `c(s)` is the arc-length
//! parametrised centreline polyline, `[s_k, e_k]` is the stretch of centreline
//! the loop centre covers in that revolution, `r = (slot_width -
//! tool_diameter) / 2` is the trochoid radius, `T0`/`N0` are the unit
//! tangent/left normal of the first centreline segment and `sigma = +1`
//! (counter-clockwise loops, G3) for climb milling with an M3 spindle or `-1`
//! (clockwise loops, G2) for conventional milling.
//!
//! Each centreline segment of length `L_i` is split into `ceil(L_i /
//! stepover)` revolutions of equal advance `a_i <= stepover`, so a loop centre
//! lands exactly on every vertex.
//!
//! **Corners and ends** are handled with a round join: at every polyline vertex
//! (including both slot ends) the path makes one dwell revolution whose centre
//! stays on the vertex, sweeping the full round join of radius `slot_width / 2`
//! about it. Every tool-centre point is within `r` of the centreline by
//! construction, and the distance between consecutive loop centres never
//! exceeds the largest advance, which keeps engagement at a corner bounded by
//! the straight-slot value.
//!
//! **Engagement model**: the previous loop (centre `c_prev`) leaves a cleared
//! disc of radius `r + R` (`R` = tool radius). The current loop centre sits a
//! distance `d` further on. With the tool at loop angle `beta` its centre is
//! `P = c_cur + r u(beta)` at distance `e` from `c_prev`; the arc of its
//! periphery outside the cleared disc is centred on `P - c_prev` with half
//! angle
//!
//! ```text
//! h = acos(((r + R)^2 - e^2 - R^2) / (2 R e))
//! ```
//!
//! (circle-circle intersection of the tool with the previous loop envelope).
//! The engagement angle is the part of that arc lying in the front half of the
//! tool (the half facing its tangential loop motion). The closed form is
//! maximised over `beta` per revolution. In the limit `r -> 0` it tends to
//! full slotting (pi).

use std::collections::BTreeSet;
use std::f64::consts::{PI, TAU};
use std::fmt;

/// Minimum number of linear segments per trochoid revolution.
pub const MIN_ARC_SEGMENTS_PER_REV: u32 = 8;

/// Upper bound on generated tool-centre points; larger requests fail closed.
pub const MAX_TROCHOID_POINTS: usize = 4_000_000;

/// Longest run of points one fitted arc may span.
pub const MAX_ARC_SPAN_POINTS: usize = 512;

/// Segments shorter than this (in model units) are rejected as zero-length.
pub const MIN_SEGMENT_LENGTH: f64 = 1e-9;

/// Cutting parameters of a trochoidal slot.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrochoidParams {
    /// Tool diameter; must be positive and smaller than `slot_width`.
    pub tool_diameter: f64,
    /// Finished slot width.
    pub slot_width: f64,
    /// Advance of the loop centre per revolution; `0 < stepover <= tool_diameter / 2`.
    pub stepover: f64,
    /// XY feed rate (model units per minute); must be positive.
    pub feed_xy: f64,
    /// Minimum linear segments per revolution (at least 8). More segments are
    /// used when needed to keep consecutive points within `stepover`.
    pub arc_segments_per_rev: u32,
    /// `true` for climb milling (CCW loops, G3), `false` for conventional (CW loops, G2).
    pub climb: bool,
}

/// Centreline of the slot as a polyline of at least two points.
#[derive(Debug, Clone, PartialEq)]
pub struct SlotPath {
    /// Polyline vertices in order of travel.
    pub points: Vec<[f64; 2]>,
}

impl SlotPath {
    /// A straight slot from `start` to `end`.
    pub fn line(start: [f64; 2], end: [f64; 2]) -> Self {
        Self {
            points: vec![start, end],
        }
    }

    /// A polyline centreline.
    pub fn polyline(points: Vec<[f64; 2]>) -> Self {
        Self { points }
    }
}

/// Generation options independent of the cutting parameters.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrochoidOptions {
    /// Z height of every generated point.
    pub z: f64,
    /// When set, fit G2/G3 arcs whose deviation from the true trochoid is at
    /// most this chord tolerance.
    pub arc_tolerance: Option<f64>,
    /// When set, generation fails with [`TrochoidError::EngagementExceeded`]
    /// if the analytic maximum radial engagement (radians) exceeds this cap.
    pub max_engagement: Option<f64>,
}

impl Default for TrochoidOptions {
    fn default() -> Self {
        Self {
            z: 0.0,
            arc_tolerance: None,
            max_engagement: None,
        }
    }
}

/// A fitted circular move covering `points[start_index..=end_index]`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ArcMove {
    pub start_index: usize,
    pub end_index: usize,
    /// Arc centre in XY.
    pub center: [f64; 2],
    pub radius: f64,
    /// Swept angle in radians, always in `(0, pi]`.
    pub sweep: f64,
    /// `true` for counter-clockwise (G3), `false` for clockwise (G2).
    pub ccw: bool,
}

impl ArcMove {
    /// The RS-274 motion word for this arc.
    pub fn gcode_word(&self) -> &'static str {
        if self.ccw { "G3" } else { "G2" }
    }
}

/// A generated trochoidal toolpath.
#[derive(Debug, Clone, PartialEq)]
pub struct TrochoidPath {
    /// Tool-centre points in travel order.
    pub points: Vec<[f64; 3]>,
    /// Optional fitted arcs (empty unless arc fitting was requested). Arcs do
    /// not overlap and are sorted by `start_index`; spans not covered by an
    /// arc are linear (G1) moves.
    pub arcs: Vec<ArcMove>,
    /// Trochoid radius `r`.
    pub trochoid_radius: f64,
    /// Largest advance of the loop centre per revolution (`<= stepover`).
    pub advance_per_rev: f64,
    /// Linear segments per revolution actually used.
    pub segments_per_rev: usize,
    /// Number of revolutions, including the dwell loops at vertices and ends.
    pub revolutions: usize,
    /// Analytic maximum radial engagement (radians).
    pub max_engagement: f64,
    pub feed_xy: f64,
    pub climb: bool,
}

impl TrochoidPath {
    /// Length of the linear polyline through `points`.
    pub fn length(&self) -> f64 {
        self.points
            .windows(2)
            .map(|w| dist2([w[0][0], w[0][1]], [w[1][0], w[1][1]]))
            .sum()
    }

    /// Cutting time in minutes at `feed_xy` along the linear polyline.
    pub fn cycle_time_min(&self) -> f64 {
        self.length() / self.feed_xy
    }
}

/// Failures of trochoidal path generation. Every invalid input fails closed.
#[derive(Debug, Clone, PartialEq)]
pub enum TrochoidError {
    NonFinite { field: &'static str },
    NonPositiveToolDiameter { tool_diameter: f64 },
    ToolNotSmallerThanSlot { tool_diameter: f64, slot_width: f64 },
    InvalidStepover { stepover: f64, max: f64 },
    NonPositiveFeed { feed_xy: f64 },
    TooFewSegments { got: u32, min: u32 },
    TooFewPoints { got: usize },
    ZeroLengthSegment { index: usize },
    SegmentBelowPrecision { index: usize },
    InvalidArcTolerance { tolerance: f64 },
    InvalidEngagementCap { cap: f64 },
    EngagementExceeded { angle: f64, cap: f64 },
    TooManyPoints { required: f64, max: usize },
}

impl fmt::Display for TrochoidError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonFinite { field } => write!(f, "trochoid input `{field}` is not finite"),
            Self::NonPositiveToolDiameter { tool_diameter } => {
                write!(f, "tool diameter {tool_diameter} must be positive")
            }
            Self::ToolNotSmallerThanSlot {
                tool_diameter,
                slot_width,
            } => write!(
                f,
                "tool diameter {tool_diameter} must be smaller than slot width {slot_width}"
            ),
            Self::InvalidStepover { stepover, max } => {
                write!(f, "stepover {stepover} must be in (0, {max}]")
            }
            Self::NonPositiveFeed { feed_xy } => write!(f, "feed {feed_xy} must be positive"),
            Self::TooFewSegments { got, min } => {
                write!(f, "{got} segments per revolution; at least {min} required")
            }
            Self::TooFewPoints { got } => {
                write!(f, "slot centreline has {got} points; at least 2 required")
            }
            Self::ZeroLengthSegment { index } => {
                write!(f, "slot centreline segment {index} has zero length")
            }
            Self::SegmentBelowPrecision { index } => write!(
                f,
                "slot centreline segment {index} is too short to advance the cumulative length"
            ),
            Self::InvalidArcTolerance { tolerance } => {
                write!(f, "arc tolerance {tolerance} must be finite and positive")
            }
            Self::InvalidEngagementCap { cap } => {
                write!(f, "engagement cap {cap} must be in (0, pi]")
            }
            Self::EngagementExceeded { angle, cap } => write!(
                f,
                "radial engagement {angle} rad exceeds the cap of {cap} rad"
            ),
            Self::TooManyPoints { required, max } => {
                write!(f, "trochoid needs {required} points; limit is {max}")
            }
        }
    }
}

impl std::error::Error for TrochoidError {}

/// Grid resolution of the loop-angle search in [`engagement_angle`].
const ENGAGEMENT_GRID: usize = 360;

/// Golden-section refinement steps after the grid search.
const ENGAGEMENT_REFINE_STEPS: usize = 80;

fn valid_engagement_inputs(tool_radius: f64, trochoid_radius: f64, advance: f64) -> bool {
    tool_radius.is_finite()
        && trochoid_radius.is_finite()
        && advance.is_finite()
        && tool_radius > 0.0
        && trochoid_radius >= 0.0
        && advance >= 0.0
}

/// Length of the overlap of the circular arc `[center - half, center + half]`
/// with the front half `[0, pi]`.
fn front_overlap(center: f64, half: f64) -> f64 {
    let mut total = 0.0;
    for shift in [-TAU, 0.0, TAU] {
        let lo = (center - half + shift).max(0.0);
        let hi = (center + half + shift).min(PI);
        if hi > lo {
            total += hi - lo;
        }
    }
    total.min(PI)
}

/// Closed-form engagement angle (radians) with the tool at loop angle `beta`
/// (measured from the advance direction in the loop's turning sense) on a
/// trochoid of radius `trochoid_radius`, whose loop centre advanced `advance`
/// since the previous loop. Returns `NaN` for non-finite or negative inputs.
pub fn engagement_angle_at(tool_radius: f64, trochoid_radius: f64, advance: f64, beta: f64) -> f64 {
    if !valid_engagement_inputs(tool_radius, trochoid_radius, advance) || !beta.is_finite() {
        return f64::NAN;
    }
    let big_r = tool_radius;
    let rho = trochoid_radius + big_r;
    let (sb, cb) = beta.sin_cos();
    // Tool centre relative to the previous loop centre (advance along +x).
    let w = [trochoid_radius * cb + advance, trochoid_radius * sb];
    let e = w[0].hypot(w[1]);
    // Overflowed intermediates would otherwise satisfy `inf <= inf` below and
    // silently report zero engagement.
    if !(rho.is_finite() && e.is_finite()) {
        return f64::NAN;
    }
    if e + big_r <= rho {
        return 0.0;
    }
    let half = if e - big_r >= rho {
        PI
    } else {
        // Normalise before squaring so huge or tiny (but finite) inputs
        // neither overflow nor underflow; the angle is scale-invariant.
        let scale = rho.max(e);
        let (p, q, r) = (rho / scale, e / scale, big_r / scale);
        let cos_half = ((p - q) * (p + q) - r * r) / (2.0 * r * q);
        if cos_half.is_nan() {
            return f64::NAN;
        }
        cos_half.clamp(-1.0, 1.0).acos()
    };
    // Direction of `w` measured from the loop radial direction u = (cb, sb).
    let delta = (cb * w[1] - sb * w[0]).atan2(cb * w[0] + sb * w[1]);
    front_overlap(delta, half)
}

/// Maximum over the loop angle of [`engagement_angle_at`]: the radial
/// engagement (radians) of a revolution whose loop centre advanced `advance`.
/// Returns `NaN` for non-finite or negative inputs.
pub fn engagement_angle(tool_radius: f64, trochoid_radius: f64, advance: f64) -> f64 {
    if !valid_engagement_inputs(tool_radius, trochoid_radius, advance) {
        return f64::NAN;
    }
    if advance == 0.0 {
        return 0.0;
    }
    let f = |beta: f64| engagement_angle_at(tool_radius, trochoid_radius, advance, beta);
    let step = TAU / ENGAGEMENT_GRID as f64;
    let mut best_j = 0usize;
    let mut best = f(0.0);
    if best.is_nan() {
        return f64::NAN;
    }
    for j in 1..ENGAGEMENT_GRID {
        let v = f(step * j as f64);
        if v.is_nan() {
            return f64::NAN;
        }
        if v > best {
            best = v;
            best_j = j;
        }
    }
    // Golden-section refinement in the bracket around the best grid point.
    let inv_phi = 0.5 * (5.0f64.sqrt() - 1.0);
    let mut lo = step * (best_j as f64 - 1.0);
    let mut hi = step * (best_j as f64 + 1.0);
    let mut x1 = hi - inv_phi * (hi - lo);
    let mut x2 = lo + inv_phi * (hi - lo);
    let mut f1 = f(x1);
    let mut f2 = f(x2);
    for _ in 0..ENGAGEMENT_REFINE_STEPS {
        // `f64::max` would silently drop a `NaN`; propagate it instead.
        if f1.is_nan() || f2.is_nan() {
            return f64::NAN;
        }
        best = best.max(f1).max(f2);
        if f1 < f2 {
            lo = x1;
            x1 = x2;
            f1 = f2;
            x2 = lo + inv_phi * (hi - lo);
            f2 = f(x2);
        } else {
            hi = x2;
            x2 = x1;
            f2 = f1;
            x1 = hi - inv_phi * (hi - lo);
            f1 = f(x1);
        }
    }
    if f1.is_nan() || f2.is_nan() {
        return f64::NAN;
    }
    best.max(f1).max(f2)
}

/// A validated trochoid ready for evaluation, analysis and generation.
#[derive(Debug, Clone)]
pub struct Trochoid {
    vertices: Vec<[f64; 2]>,
    cumulative: Vec<f64>,
    length: f64,
    tool_radius: f64,
    radius: f64,
    advance: f64,
    /// Centreline arc-length range `[start, end]` covered by each revolution.
    revs: Vec<[f64; 2]>,
    segments_per_rev: usize,
    tangent: [f64; 2],
    normal: [f64; 2],
    sigma: f64,
    feed_xy: f64,
    climb: bool,
}

impl Trochoid {
    /// Validates `params` and `path` and prepares the trochoid.
    pub fn new(params: &TrochoidParams, path: &SlotPath) -> Result<Self, TrochoidError> {
        validate_params(params)?;
        let (vertices, cumulative) = validate_path(&path.points)?;
        let length = *cumulative.last().unwrap_or(&0.0);
        if !length.is_finite() {
            return Err(TrochoidError::NonFinite {
                field: "centreline length",
            });
        }

        let tool_radius = 0.5 * params.tool_diameter;
        let radius = 0.5 * (params.slot_width - params.tool_diameter);
        if radius.is_nan() || radius <= 0.0 {
            return Err(TrochoidError::ToolNotSmallerThanSlot {
                tool_diameter: params.tool_diameter,
                slot_width: params.slot_width,
            });
        }

        // Whole revolutions per segment, plus one dwell loop per vertex.
        let seg_revs: Vec<f64> = cumulative
            .windows(2)
            .map(|w| ((w[1] - w[0]) / params.stepover).ceil().max(1.0))
            .collect();
        let revs_f = seg_revs.iter().sum::<f64>() + vertices.len() as f64;
        // Enough segments that a step (advance + chord) never exceeds stepover.
        let needed_f = (1.0 + TAU * radius / params.stepover).ceil();
        let seg_f = needed_f.max(f64::from(params.arc_segments_per_rev));
        let required = revs_f * seg_f + 1.0;
        if !required.is_finite() || required > MAX_TROCHOID_POINTS as f64 {
            return Err(TrochoidError::TooManyPoints {
                required,
                max: MAX_TROCHOID_POINTS,
            });
        }
        // Bounded by MAX_TROCHOID_POINTS above, so the conversions are exact.
        let segments_per_rev = seg_f as usize;
        let mut revs = Vec::with_capacity(revs_f as usize);
        let mut advance = 0.0f64;
        revs.push([0.0, 0.0]);
        for (i, &n_f) in seg_revs.iter().enumerate() {
            let (s0, s1) = (cumulative[i], cumulative[i + 1]);
            let a = (s1 - s0) / n_f;
            advance = advance.max(a);
            let n = n_f as usize;
            for k in 0..n {
                let start = s0 + a * k as f64;
                let end = if k + 1 == n {
                    s1
                } else {
                    s0 + a * (k + 1) as f64
                };
                revs.push([start, end]);
            }
            revs.push([s1, s1]);
        }

        let d = sub(vertices[1], vertices[0]);
        let len0 = cumulative[1];
        let tangent = [d[0] / len0, d[1] / len0];
        let normal = [-tangent[1], tangent[0]];

        Ok(Self {
            vertices,
            cumulative,
            length,
            tool_radius,
            radius,
            advance,
            revs,
            segments_per_rev,
            tangent,
            normal,
            sigma: if params.climb { 1.0 } else { -1.0 },
            feed_xy: params.feed_xy,
            climb: params.climb,
        })
    }

    /// Trochoid radius `r = (slot_width - tool_diameter) / 2`.
    pub fn radius(&self) -> f64 {
        self.radius
    }

    /// Tool radius.
    pub fn tool_radius(&self) -> f64 {
        self.tool_radius
    }

    /// Largest advance of the loop centre per revolution (`<= stepover`).
    pub fn advance_per_rev(&self) -> f64 {
        self.advance
    }

    /// Length of the centreline.
    pub fn centreline_length(&self) -> f64 {
        self.length
    }

    /// Linear segments per revolution.
    pub fn segments_per_rev(&self) -> usize {
        self.segments_per_rev
    }

    /// Revolutions, including one dwell loop at every vertex and slot end.
    pub fn revolutions(&self) -> usize {
        self.revs.len()
    }

    /// Centreline arc-length range `[start, end]` covered by each revolution.
    pub fn revolution_ranges(&self) -> &[[f64; 2]] {
        &self.revs
    }

    /// Number of generated points.
    pub fn point_count(&self) -> usize {
        self.revolutions() * self.segments_per_rev + 1
    }

    /// Curve parameter (radians) of the point at `index`.
    pub fn param_at_index(&self, index: usize) -> f64 {
        TAU * (index as f64 / self.segments_per_rev as f64)
    }

    /// Point on the centreline at arc length `s` (clamped to `[0, L]`).
    pub fn centre_at(&self, s: f64) -> [f64; 2] {
        let s = if s.is_nan() {
            0.0
        } else {
            s.clamp(0.0, self.length)
        };
        let segs = self.vertices.len() - 1;
        let idx = self
            .cumulative
            .partition_point(|&c| c <= s)
            .saturating_sub(1)
            .min(segs - 1);
        let seg_len = self.cumulative[idx + 1] - self.cumulative[idx];
        let a = self.vertices[idx];
        let b = self.vertices[idx + 1];
        // `validate_path` guarantees strictly increasing cumulative lengths;
        // never divide by a non-positive length regardless.
        if seg_len.is_nan() || seg_len <= 0.0 {
            return a;
        }
        let f = ((s - self.cumulative[idx]) / seg_len).clamp(0.0, 1.0);
        [a[0] + f * (b[0] - a[0]), a[1] + f * (b[1] - a[1])]
    }

    fn unit(&self, angle: f64) -> [f64; 2] {
        let (sn, cs) = angle.sin_cos();
        let s = self.sigma * sn;
        [
            cs * self.tangent[0] + s * self.normal[0],
            cs * self.tangent[1] + s * self.normal[1],
        ]
    }

    /// Derivative of the loop unit vector with respect to the angle.
    fn unit_tangent(&self, angle: f64) -> [f64; 2] {
        let (sn, cs) = angle.sin_cos();
        let c = self.sigma * cs;
        [
            -sn * self.tangent[0] + c * self.normal[0],
            -sn * self.tangent[1] + c * self.normal[1],
        ]
    }

    /// Tool-centre position at curve parameter `t` (radians).
    /// `t` is clamped to `[0, 2 pi * revolutions]`.
    pub fn eval(&self, t: f64) -> [f64; 2] {
        let last = self.revs.len() - 1;
        let x = if t.is_nan() {
            0.0
        } else {
            (t / TAU).clamp(0.0, self.revs.len() as f64)
        };
        let rev = (x.floor() as usize).min(last);
        self.point_in_rev(rev, x - rev as f64)
    }

    fn point_in_rev(&self, rev: usize, frac: f64) -> [f64; 2] {
        let [s0, s1] = self.revs[rev];
        let c = self.centre_at(s0 + frac * (s1 - s0));
        let u = self.unit(TAU * frac);
        [c[0] + self.radius * u[0], c[1] + self.radius * u[1]]
    }

    fn point_at_index(&self, index: usize) -> [f64; 2] {
        let n = self.segments_per_rev;
        let (rev, frac) = if index >= self.revs.len() * n {
            (self.revs.len() - 1, 1.0)
        } else {
            (index / n, (index % n) as f64 / n as f64)
        };
        self.point_in_rev(rev, frac)
    }

    fn loop_centre(&self, rev: usize) -> [f64; 2] {
        self.centre_at(self.revs[rev][0])
    }

    /// Distances between consecutive loop centres, one per revolution after the first.
    pub fn loop_advances(&self) -> Vec<f64> {
        (1..self.revolutions())
            .map(|k| dist2(self.loop_centre(k), self.loop_centre(k - 1)))
            .collect()
    }

    /// Analytic maximum radial engagement (radians) over all revolutions.
    ///
    /// Loop advances are rounded up to a grid of `advance_per_rev * 2^-40`
    /// and each distinct value is evaluated once (in sorted order, so the
    /// result is deterministic). Returns `NaN` if any advance or engagement
    /// is not finite.
    pub fn max_radial_engagement(&self) -> f64 {
        let quantum = self.advance * (-40.0f64).exp2();
        let advances = self.loop_advances();
        if advances.iter().any(|d| !d.is_finite()) {
            return f64::NAN;
        }
        let keys: BTreeSet<u64> = advances
            .into_iter()
            .map(|d| (d / quantum).ceil() as u64)
            .collect();
        let mut best = 0.0f64;
        for k in keys {
            let angle = engagement_angle(self.tool_radius, self.radius, k as f64 * quantum);
            // `f64::max` would silently drop a `NaN`; propagate it instead.
            if angle.is_nan() {
                return f64::NAN;
            }
            best = best.max(angle);
        }
        best
    }

    /// Numerical estimate of [`Self::max_radial_engagement`]: for every
    /// revolution, `loop_samples` tool positions on the idealised loop are
    /// checked against the previous loop's cleared disc by sampling the front
    /// half of the tool periphery at `periphery_samples` points.
    pub fn sampled_radial_engagement(&self, loop_samples: usize, periphery_samples: usize) -> f64 {
        if loop_samples == 0 || periphery_samples == 0 {
            return 0.0;
        }
        let rho = self.radius + self.tool_radius;
        let mut best = 0.0f64;
        for k in 1..self.revolutions() {
            let prev = self.loop_centre(k - 1);
            let cur = self.loop_centre(k);
            for j in 0..loop_samples {
                let ang = TAU * (j as f64 / loop_samples as f64);
                let u = self.unit(ang);
                let v = self.unit_tangent(ang);
                let p = [cur[0] + self.radius * u[0], cur[1] + self.radius * u[1]];
                let mut outside = 0usize;
                for m in 0..periphery_samples {
                    let psi = PI * ((m as f64 + 0.5) / periphery_samples as f64);
                    let (sn, cs) = psi.sin_cos();
                    let q = [
                        p[0] + self.tool_radius * (cs * u[0] + sn * v[0]),
                        p[1] + self.tool_radius * (cs * u[1] + sn * v[1]),
                    ];
                    if dist2(q, prev) > rho {
                        outside += 1;
                    }
                }
                best = best.max(PI * outside as f64 / periphery_samples as f64);
            }
        }
        best
    }

    /// Generates the toolpath.
    pub fn generate(&self, options: &TrochoidOptions) -> Result<TrochoidPath, TrochoidError> {
        validate_options(options)?;
        let max_engagement = self.max_radial_engagement();
        if !max_engagement.is_finite() {
            return Err(TrochoidError::NonFinite {
                field: "radial engagement",
            });
        }
        if let Some(cap) = options.max_engagement
            && max_engagement > cap
        {
            return Err(TrochoidError::EngagementExceeded {
                angle: max_engagement,
                cap,
            });
        }

        let count = self.point_count();
        let xy: Vec<[f64; 2]> = (0..count).map(|i| self.point_at_index(i)).collect();
        if xy.iter().flatten().any(|v| !v.is_finite()) {
            return Err(TrochoidError::NonFinite {
                field: "generated point",
            });
        }
        let arcs = match options.arc_tolerance {
            Some(tol) => self.fit_arcs(&xy, tol),
            None => Vec::new(),
        };
        let points = xy.iter().map(|p| [p[0], p[1], options.z]).collect();

        Ok(TrochoidPath {
            points,
            arcs,
            trochoid_radius: self.radius,
            advance_per_rev: self.advance,
            segments_per_rev: self.segments_per_rev,
            revolutions: self.revolutions(),
            max_engagement,
            feed_xy: self.feed_xy,
            climb: self.climb,
        })
    }

    /// Greedy arc fitting: grow each arc while the circle through its first,
    /// middle and last points stays within `tol` of every sample point and of
    /// the true curve midway between samples, turns in the loop direction and
    /// sweeps at most pi.
    fn fit_arcs(&self, xy: &[[f64; 2]], tol: f64) -> Vec<ArcMove> {
        let mut arcs = Vec::new();
        let n = xy.len();
        let mut i = 0usize;
        while i + 2 < n {
            let mut best: Option<ArcMove> = None;
            let last = (i + MAX_ARC_SPAN_POINTS).min(n - 1);
            for j in (i + 2)..=last {
                match self.try_arc(xy, i, j, tol) {
                    Some(arc) => best = Some(arc),
                    None => break,
                }
            }
            match best {
                Some(arc) => {
                    i = arc.end_index;
                    arcs.push(arc);
                }
                None => i += 1,
            }
        }
        arcs
    }

    fn try_arc(&self, xy: &[[f64; 2]], i: usize, j: usize, tol: f64) -> Option<ArcMove> {
        let mid = (i + j) / 2;
        let (center, radius, ccw) = circle_through(xy[i], xy[mid], xy[j])?;
        if ccw != self.climb || radius <= tol {
            return None;
        }
        let dir = if ccw { 1.0 } else { -1.0 };
        let v0 = sub(xy[i], center);
        let progress = |p: [f64; 2]| -> f64 {
            let v = sub(p, center);
            let a = dir * cross(v0, v).atan2(dot(v0, v));
            if a < 0.0 { a + TAU } else { a }
        };
        let sweep = progress(xy[j]);
        if sweep.is_nan() || sweep <= 0.0 || sweep > PI {
            return None;
        }
        let within = |p: [f64; 2]| (dist2(p, center) - radius).abs() <= tol;
        let mut prev_angle = 0.0;
        for q in i..j {
            let t_mid = TAU * ((q as f64 + 0.5) / self.segments_per_rev as f64);
            for p in [self.eval(t_mid), xy[q + 1]] {
                if !within(p) {
                    return None;
                }
                let a = progress(p);
                if a < prev_angle || a > sweep + 1e-12 {
                    return None;
                }
                prev_angle = a;
            }
        }
        Some(ArcMove {
            start_index: i,
            end_index: j,
            center,
            radius,
            sweep,
            ccw,
        })
    }
}

/// Validates inputs and generates the trochoidal toolpath in one call.
pub fn generate_trochoidal(
    params: &TrochoidParams,
    path: &SlotPath,
    options: &TrochoidOptions,
) -> Result<TrochoidPath, TrochoidError> {
    Trochoid::new(params, path)?.generate(options)
}

/// Analytic maximum radial engagement (radians) of the trochoid.
pub fn max_radial_engagement(
    params: &TrochoidParams,
    path: &SlotPath,
) -> Result<f64, TrochoidError> {
    Ok(Trochoid::new(params, path)?.max_radial_engagement())
}

/// Like [`max_radial_engagement`], failing when the engagement exceeds `cap`.
pub fn check_radial_engagement(
    params: &TrochoidParams,
    path: &SlotPath,
    cap: f64,
) -> Result<f64, TrochoidError> {
    validate_cap(cap)?;
    let angle = max_radial_engagement(params, path)?;
    if !angle.is_finite() {
        return Err(TrochoidError::NonFinite {
            field: "radial engagement",
        });
    }
    if angle > cap {
        return Err(TrochoidError::EngagementExceeded { angle, cap });
    }
    Ok(angle)
}

fn validate_params(p: &TrochoidParams) -> Result<(), TrochoidError> {
    for (field, v) in [
        ("tool_diameter", p.tool_diameter),
        ("slot_width", p.slot_width),
        ("stepover", p.stepover),
        ("feed_xy", p.feed_xy),
    ] {
        if !v.is_finite() {
            return Err(TrochoidError::NonFinite { field });
        }
    }
    if p.tool_diameter <= 0.0 {
        return Err(TrochoidError::NonPositiveToolDiameter {
            tool_diameter: p.tool_diameter,
        });
    }
    if p.tool_diameter >= p.slot_width {
        return Err(TrochoidError::ToolNotSmallerThanSlot {
            tool_diameter: p.tool_diameter,
            slot_width: p.slot_width,
        });
    }
    let max = 0.5 * p.tool_diameter;
    if p.stepover <= 0.0 || p.stepover > max {
        return Err(TrochoidError::InvalidStepover {
            stepover: p.stepover,
            max,
        });
    }
    if p.feed_xy <= 0.0 {
        return Err(TrochoidError::NonPositiveFeed { feed_xy: p.feed_xy });
    }
    if p.arc_segments_per_rev < MIN_ARC_SEGMENTS_PER_REV {
        return Err(TrochoidError::TooFewSegments {
            got: p.arc_segments_per_rev,
            min: MIN_ARC_SEGMENTS_PER_REV,
        });
    }
    Ok(())
}

type ValidatedPath = (Vec<[f64; 2]>, Vec<f64>);

fn validate_path(points: &[[f64; 2]]) -> Result<ValidatedPath, TrochoidError> {
    if points.len() < 2 {
        return Err(TrochoidError::TooFewPoints { got: points.len() });
    }
    if points.iter().flatten().any(|v| !v.is_finite()) {
        return Err(TrochoidError::NonFinite {
            field: "centreline point",
        });
    }
    let mut cumulative = Vec::with_capacity(points.len());
    cumulative.push(0.0);
    let mut total = 0.0;
    for (index, w) in points.windows(2).enumerate() {
        let len = dist2(w[0], w[1]);
        if !len.is_finite() {
            return Err(TrochoidError::NonFinite {
                field: "centreline segment length",
            });
        }
        if len <= MIN_SEGMENT_LENGTH {
            return Err(TrochoidError::ZeroLengthSegment { index });
        }
        let next = total + len;
        if !next.is_finite() {
            return Err(TrochoidError::NonFinite {
                field: "centreline length",
            });
        }
        // A segment too short to advance the running length in f64 would be
        // skipped and divide by zero when evaluated; fail closed.
        if next <= total {
            return Err(TrochoidError::SegmentBelowPrecision { index });
        }
        total = next;
        cumulative.push(total);
    }
    Ok((points.to_vec(), cumulative))
}

fn validate_cap(cap: f64) -> Result<(), TrochoidError> {
    if !(cap.is_finite() && cap > 0.0 && cap <= PI) {
        return Err(TrochoidError::InvalidEngagementCap { cap });
    }
    Ok(())
}

fn validate_options(o: &TrochoidOptions) -> Result<(), TrochoidError> {
    if !o.z.is_finite() {
        return Err(TrochoidError::NonFinite { field: "z" });
    }
    if let Some(tolerance) = o.arc_tolerance
        && !(tolerance.is_finite() && tolerance > 0.0)
    {
        return Err(TrochoidError::InvalidArcTolerance { tolerance });
    }
    if let Some(cap) = o.max_engagement {
        validate_cap(cap)?;
    }
    Ok(())
}

/// Circle through three points: `(centre, radius, ccw)`; `None` when collinear.
fn circle_through(a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> Option<([f64; 2], f64, bool)> {
    let ab = sub(b, a);
    let ac = sub(c, a);
    let det = cross(ab, ac);
    let scale = dot(ab, ab).sqrt() * dot(ac, ac).sqrt();
    if !det.is_finite() || det.abs() <= 1e-12 * scale {
        return None;
    }
    let ab2 = dot(ab, ab);
    let ac2 = dot(ac, ac);
    let ux = (ac[1] * ab2 - ab[1] * ac2) / (2.0 * det);
    let uy = (ab[0] * ac2 - ac[0] * ab2) / (2.0 * det);
    let radius = (ux * ux + uy * uy).sqrt();
    if !radius.is_finite() {
        return None;
    }
    Some(([a[0] + ux, a[1] + uy], radius, det > 0.0))
}

fn sub(a: [f64; 2], b: [f64; 2]) -> [f64; 2] {
    [a[0] - b[0], a[1] - b[1]]
}

fn dot(a: [f64; 2], b: [f64; 2]) -> f64 {
    a[0] * b[0] + a[1] * b[1]
}

fn cross(a: [f64; 2], b: [f64; 2]) -> f64 {
    a[0] * b[1] - a[1] * b[0]
}

fn dist2(a: [f64; 2], b: [f64; 2]) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}
