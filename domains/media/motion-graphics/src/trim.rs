//! Arc-length evaluation and animated trim-path subdivision for arbitrary `vector2d` Bezier paths.

use vector2d::flatten::arc_to_cubics;
use vector2d::geom::Point;
use vector2d::path::{Path, PathCmd};

use crate::scene::SceneError;

/// Controls how trim-path percentages apply when a path contains multiple subpaths.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TrimMode {
    /// Trim along the combined arc length of all subpaths in order.
    #[default]
    Sequential,
    /// Trim each subpath independently using its own normalized `[0, 1]` arc length.
    Simultaneous,
}

/// Animated trim-path parameters in normalized path-length space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrimPath {
    pub start: f64,
    pub end: f64,
    pub offset: f64,
    pub mode: TrimMode,
}

impl Default for TrimPath {
    fn default() -> Self {
        Self {
            start: 0.0,
            end: 1.0,
            offset: 0.0,
            mode: TrimMode::Sequential,
        }
    }
}

impl TrimPath {
    #[must_use]
    pub const fn new(start: f64, end: f64, offset: f64, mode: TrimMode) -> Self {
        Self {
            start,
            end,
            offset,
            mode,
        }
    }

    pub fn validate(self) -> Result<(), SceneError> {
        if !self.start.is_finite() || !self.end.is_finite() || !self.offset.is_finite() {
            return Err(SceneError::InvalidParameter(
                "trim path parameters must be finite",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy)]
struct Pt64 {
    x: f64,
    y: f64,
}

impl Pt64 {
    fn from_point(p: Point) -> Self {
        Self {
            x: f64::from(p.x),
            y: f64::from(p.y),
        }
    }

    fn to_point(self) -> Point {
        Point::new(self.x as f32, self.y as f32)
    }

    fn dist(self, other: Self) -> f64 {
        (self.x - other.x).hypot(self.y - other.y)
    }

    fn lerp(self, other: Self, t: f64) -> Self {
        Self {
            x: self.x + (other.x - self.x) * t,
            y: self.y + (other.y - self.y) * t,
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum CurveSeg {
    Line(Pt64, Pt64),
    Quad(Pt64, Pt64, Pt64),
    Cubic(Pt64, Pt64, Pt64, Pt64),
}

const ARC_SAMPLES: usize = 16;

// 5-point Gauss-Legendre nodes and weights on [-1, 1].
const GL5_NODES: [f64; 5] = [
    -0.906_179_845_938_664,
    -0.538_469_310_105_683_1,
    0.0,
    0.538_469_310_105_683_1,
    0.906_179_845_938_664,
];
const GL5_WEIGHTS: [f64; 5] = [
    0.236_926_885_056_189_08,
    0.478_628_670_499_366_47,
    0.568_888_888_888_888_9,
    0.478_628_670_499_366_47,
    0.236_926_885_056_189_08,
];

impl CurveSeg {
    fn start(self) -> Pt64 {
        match self {
            Self::Line(p0, _) | Self::Quad(p0, _, _) | Self::Cubic(p0, _, _, _) => p0,
        }
    }

    fn end(self) -> Pt64 {
        match self {
            Self::Line(_, p1) | Self::Quad(_, _, p1) | Self::Cubic(_, _, _, p1) => p1,
        }
    }

    fn speed(self, u: f64) -> f64 {
        match self {
            Self::Line(p0, p1) => p0.dist(p1),
            Self::Quad(p0, p1, p2) => {
                let omt = 1.0 - u;
                let dx = 2.0 * omt * (p1.x - p0.x) + 2.0 * u * (p2.x - p1.x);
                let dy = 2.0 * omt * (p1.y - p0.y) + 2.0 * u * (p2.y - p1.y);
                dx.hypot(dy)
            }
            Self::Cubic(p0, p1, p2, p3) => {
                let omt = 1.0 - u;
                let dx = 3.0 * omt * omt * (p1.x - p0.x)
                    + 6.0 * omt * u * (p2.x - p1.x)
                    + 3.0 * u * u * (p3.x - p2.x);
                let dy = 3.0 * omt * omt * (p1.y - p0.y)
                    + 6.0 * omt * u * (p2.y - p1.y)
                    + 3.0 * u * u * (p3.y - p2.y);
                dx.hypot(dy)
            }
        }
    }

    fn arc_length_interval(self, a: f64, b: f64) -> f64 {
        if b <= a {
            return 0.0;
        }
        match self {
            Self::Line(p0, p1) => p0.dist(p1) * (b - a),
            Self::Quad(..) | Self::Cubic(..) => {
                let half = 0.5 * (b - a);
                let mid = 0.5 * (a + b);
                let mut sum = 0.0;
                for i in 0..5 {
                    sum += GL5_WEIGHTS[i] * self.speed(mid + half * GL5_NODES[i]);
                }
                half * sum
            }
        }
    }

    fn build_arc_table(self) -> [f64; ARC_SAMPLES + 1] {
        let mut cum = [0.0_f64; ARC_SAMPLES + 1];
        match self {
            Self::Line(p0, p1) => {
                let len = p0.dist(p1);
                for (i, slot) in cum.iter_mut().enumerate().skip(1) {
                    *slot = len * (i as f64 / ARC_SAMPLES as f64);
                }
            }
            Self::Quad(..) | Self::Cubic(..) => {
                let mut acc = 0.0;
                for i in 0..ARC_SAMPLES {
                    let u0 = i as f64 / ARC_SAMPLES as f64;
                    let u1 = (i + 1) as f64 / ARC_SAMPLES as f64;
                    acc += self.arc_length_interval(u0, u1);
                    cum[i + 1] = acc;
                }
            }
        }
        cum
    }

    fn invert_arc_length(self, cum: &[f64; ARC_SAMPLES + 1], s: f64) -> f64 {
        let total = cum[ARC_SAMPLES];
        if total <= 1e-12 || s <= 0.0 {
            return 0.0;
        }
        if s >= total {
            return 1.0;
        }
        if matches!(self, Self::Line(..)) {
            return (s / total).clamp(0.0, 1.0);
        }
        let mut idx = 0;
        while idx + 1 < ARC_SAMPLES && cum[idx + 1] < s {
            idx += 1;
        }
        let u_base = idx as f64 / ARC_SAMPLES as f64;
        let s_base = cum[idx];
        let mut lo = u_base;
        let mut hi = (idx + 1) as f64 / ARC_SAMPLES as f64;
        let span_s = (cum[idx + 1] - s_base).max(1e-12);
        let mut u = lo + (hi - lo) * ((s - s_base) / span_s).clamp(0.0, 1.0);

        for _ in 0..14 {
            let err = (s_base + self.arc_length_interval(u_base, u)) - s;
            if err.abs() <= 1e-9 * total.max(1.0) {
                break;
            }
            if err < 0.0 {
                lo = u;
            } else {
                hi = u;
            }
            let spd = self.speed(u);
            let next = if spd > 1e-9 {
                u - err / spd
            } else {
                0.5 * (lo + hi)
            };
            u = if next > lo && next < hi {
                next
            } else {
                0.5 * (lo + hi)
            };
        }
        u.clamp(0.0, 1.0)
    }

    fn subsegment(self, u0: f64, u1: f64) -> Self {
        let u0 = u0.clamp(0.0, 1.0);
        let u1 = u1.clamp(u0, 1.0);
        match self {
            Self::Line(p0, p1) => Self::Line(p0.lerp(p1, u0), p0.lerp(p1, u1)),
            Self::Quad(p0, p1, p2) => {
                // First split at u1 taking left half [0, u1].
                let a01 = p0.lerp(p1, u1);
                let a12 = p1.lerp(p2, u1);
                let a012 = a01.lerp(a12, u1);
                // Then split left half at r = u0 / u1 taking right half.
                let r = if u1 > 1e-12 {
                    (u0 / u1).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let b01 = p0.lerp(a01, r);
                let b12 = a01.lerp(a012, r);
                let b012 = b01.lerp(b12, r);
                Self::Quad(b012, b12, a012)
            }
            Self::Cubic(p0, p1, p2, p3) => {
                // Split at u1 taking left half [0, u1].
                let a01 = p0.lerp(p1, u1);
                let a12 = p1.lerp(p2, u1);
                let a23 = p2.lerp(p3, u1);
                let a012 = a01.lerp(a12, u1);
                let a123 = a12.lerp(a23, u1);
                let a0123 = a012.lerp(a123, u1);
                // Split left half at r = u0 / u1 taking right half.
                let r = if u1 > 1e-12 {
                    (u0 / u1).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let b01 = p0.lerp(a01, r);
                let b12 = a01.lerp(a012, r);
                let b23 = a012.lerp(a0123, r);
                let b012 = b01.lerp(b12, r);
                let b123 = b12.lerp(b23, r);
                let b0123 = b012.lerp(b123, r);
                Self::Cubic(b0123, b123, b23, a0123)
            }
        }
    }

    fn push_to_path(self, out: &mut Path, cursor: &mut Option<Pt64>) {
        let s = self.start();
        let need_move = cursor.is_none_or(|c| c.dist(s) > 1e-4);
        if need_move {
            let sp = s.to_point();
            out.move_to(sp.x, sp.y);
        }
        match self {
            Self::Line(_, p1) => {
                let e = p1.to_point();
                out.line_to(e.x, e.y);
            }
            Self::Quad(_, p1, p2) => {
                let c = p1.to_point();
                let e = p2.to_point();
                out.quad_to(c.x, c.y, e.x, e.y);
            }
            Self::Cubic(_, p1, p2, p3) => {
                let c1 = p1.to_point();
                let c2 = p2.to_point();
                let e = p3.to_point();
                out.cubic_to(c1.x, c1.y, c2.x, c2.y, e.x, e.y);
            }
        }
        *cursor = Some(self.end());
    }
}

struct MeasuredSeg {
    seg: CurveSeg,
    cum: [f64; ARC_SAMPLES + 1],
    length: f64,
}

struct Subpath {
    segs: Vec<MeasuredSeg>,
    total_len: f64,
    closed: bool,
}

fn decompose_path(path: &Path) -> Result<Vec<Subpath>, SceneError> {
    path.validate()
        .map_err(|e| SceneError::Vector(e.to_string()))?;

    let mut subpaths = Vec::new();
    let mut current_segs: Vec<MeasuredSeg> = Vec::new();
    let mut current_len = 0.0_f64;
    let mut cur = Pt64 { x: 0.0, y: 0.0 };
    let mut start = cur;
    let mut has_subpath = false;

    let push_seg = |seg: CurveSeg, segs: &mut Vec<MeasuredSeg>, acc: &mut f64| {
        let cum = seg.build_arc_table();
        let len = cum[ARC_SAMPLES];
        if len > 1e-9 {
            *acc += len;
            segs.push(MeasuredSeg {
                seg,
                cum,
                length: len,
            });
        }
    };

    for &cmd in &path.cmds {
        match cmd {
            PathCmd::MoveTo { x, y } => {
                if !current_segs.is_empty() {
                    subpaths.push(Subpath {
                        segs: std::mem::take(&mut current_segs),
                        total_len: current_len,
                        closed: false,
                    });
                    current_len = 0.0;
                }
                cur = Pt64 {
                    x: f64::from(x),
                    y: f64::from(y),
                };
                start = cur;
                has_subpath = true;
            }
            PathCmd::LineTo { x, y } => {
                if !has_subpath {
                    start = cur;
                    has_subpath = true;
                }
                let dst = Pt64 {
                    x: f64::from(x),
                    y: f64::from(y),
                };
                push_seg(
                    CurveSeg::Line(cur, dst),
                    &mut current_segs,
                    &mut current_len,
                );
                cur = dst;
            }
            PathCmd::QuadTo { cx, cy, x, y } => {
                if !has_subpath {
                    start = cur;
                    has_subpath = true;
                }
                let ctrl = Pt64 {
                    x: f64::from(cx),
                    y: f64::from(cy),
                };
                let dst = Pt64 {
                    x: f64::from(x),
                    y: f64::from(y),
                };
                push_seg(
                    CurveSeg::Quad(cur, ctrl, dst),
                    &mut current_segs,
                    &mut current_len,
                );
                cur = dst;
            }
            PathCmd::CubicTo {
                c1x,
                c1y,
                c2x,
                c2y,
                x,
                y,
            } => {
                if !has_subpath {
                    start = cur;
                    has_subpath = true;
                }
                let c1 = Pt64 {
                    x: f64::from(c1x),
                    y: f64::from(c1y),
                };
                let c2 = Pt64 {
                    x: f64::from(c2x),
                    y: f64::from(c2y),
                };
                let dst = Pt64 {
                    x: f64::from(x),
                    y: f64::from(y),
                };
                push_seg(
                    CurveSeg::Cubic(cur, c1, c2, dst),
                    &mut current_segs,
                    &mut current_len,
                );
                cur = dst;
            }
            PathCmd::ArcTo {
                rx,
                ry,
                x_axis_rotation_deg,
                large_arc,
                sweep,
                x,
                y,
            } => {
                if !has_subpath {
                    start = cur;
                    has_subpath = true;
                }
                let end_pt = Point::new(x, y);
                let cubics = arc_to_cubics(
                    cur.to_point(),
                    rx,
                    ry,
                    x_axis_rotation_deg,
                    large_arc,
                    sweep,
                    end_pt,
                );
                if cubics.is_empty() {
                    let dst = Pt64::from_point(end_pt);
                    push_seg(
                        CurveSeg::Line(cur, dst),
                        &mut current_segs,
                        &mut current_len,
                    );
                    cur = dst;
                } else {
                    for [c1, c2, e] in cubics {
                        let c1 = Pt64::from_point(c1);
                        let c2 = Pt64::from_point(c2);
                        let e = Pt64::from_point(e);
                        push_seg(
                            CurveSeg::Cubic(cur, c1, c2, e),
                            &mut current_segs,
                            &mut current_len,
                        );
                        cur = e;
                    }
                }
            }
            PathCmd::Close => {
                if has_subpath {
                    if cur.dist(start) > 1e-6 {
                        push_seg(
                            CurveSeg::Line(cur, start),
                            &mut current_segs,
                            &mut current_len,
                        );
                    }
                    if !current_segs.is_empty() {
                        subpaths.push(Subpath {
                            segs: std::mem::take(&mut current_segs),
                            total_len: current_len,
                            closed: true,
                        });
                        current_len = 0.0;
                    }
                    cur = start;
                    has_subpath = false;
                }
            }
        }
    }

    if !current_segs.is_empty() {
        subpaths.push(Subpath {
            segs: current_segs,
            total_len: current_len,
            closed: false,
        });
    }

    Ok(subpaths)
}

fn emit_subpath_range(
    subpath: &Subpath,
    s_start: f64,
    s_end: f64,
    out: &mut Path,
    cursor: &mut Option<Pt64>,
) {
    if s_end <= s_start + 1e-9 || subpath.total_len <= 1e-9 {
        return;
    }
    let mut acc = 0.0_f64;
    for mseg in &subpath.segs {
        let seg_s0 = acc;
        let seg_s1 = acc + mseg.length;
        acc = seg_s1;
        if seg_s1 <= s_start + 1e-9 || seg_s0 >= s_end - 1e-9 {
            continue;
        }
        let local_s0 = (s_start - seg_s0).clamp(0.0, mseg.length);
        let local_s1 = (s_end - seg_s0).clamp(local_s0, mseg.length);
        if local_s1 <= local_s0 + 1e-9 {
            continue;
        }
        let u0 = mseg.seg.invert_arc_length(&mseg.cum, local_s0);
        let u1 = mseg.seg.invert_arc_length(&mseg.cum, local_s1);
        if u1 > u0 + 1e-9 {
            let piece = mseg.seg.subsegment(u0, u1);
            piece.push_to_path(out, cursor);
        }
    }
}

fn normalized_intervals(trim: TrimPath) -> Vec<(f64, f64)> {
    let a = trim.start.clamp(0.0, 1.0);
    let b = trim.end.clamp(0.0, 1.0);
    let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
    let span = hi - lo;
    if span <= 1e-9 {
        return Vec::new();
    }
    if span >= 1.0 - 1e-9 {
        return vec![(0.0, 1.0)];
    }
    let s0 = (lo + trim.offset).rem_euclid(1.0);
    if s0 + span <= 1.0 + 1e-12 {
        vec![(s0, (s0 + span).min(1.0))]
    } else {
        vec![(s0, 1.0), (0.0, (s0 + span - 1.0).clamp(0.0, 1.0))]
    }
}

/// Computes the total arc length of an arbitrary `vector2d::path::Path` in user space.
pub fn path_arc_length(path: &Path) -> Result<f64, SceneError> {
    let subpaths = decompose_path(path)?;
    Ok(subpaths.iter().map(|s| s.total_len).sum())
}

/// Evaluates an arbitrary `vector2d::path::Path` trimmed to `[start, end]` shifted by `offset`.
///
/// Preserves exact quadratic and cubic Bezier segments via de Casteljau subdivision.
pub fn trim_path(path: &Path, trim: TrimPath) -> Result<Path, SceneError> {
    trim.validate()?;
    path.validate()
        .map_err(|e| SceneError::Vector(e.to_string()))?;

    let intervals = normalized_intervals(trim);
    if intervals.is_empty() {
        return Ok(Path::new());
    }
    if intervals.len() == 1 && intervals[0].0 <= 1e-9 && intervals[0].1 >= 1.0 - 1e-9 {
        return Ok(path.clone());
    }

    let subpaths = decompose_path(path)?;
    if subpaths.is_empty() {
        return Ok(Path::new());
    }

    let mut out = Path::new();
    match trim.mode {
        TrimMode::Sequential => {
            let total: f64 = subpaths.iter().map(|s| s.total_len).sum();
            if total <= 1e-9 {
                return Ok(Path::new());
            }
            let mut cursor = None;
            for (n0, n1) in intervals {
                let target0 = n0 * total;
                let target1 = n1 * total;
                let mut acc = 0.0_f64;
                for sp in &subpaths {
                    let sp0 = acc;
                    let sp1 = acc + sp.total_len;
                    acc = sp1;
                    if sp1 <= target0 + 1e-9 || sp0 >= target1 - 1e-9 {
                        continue;
                    }
                    let local0 = (target0 - sp0).clamp(0.0, sp.total_len);
                    let local1 = (target1 - sp0).clamp(local0, sp.total_len);
                    emit_subpath_range(sp, local0, local1, &mut out, &mut cursor);
                    if sp.closed && local0 <= 1e-9 && local1 >= sp.total_len - 1e-9 {
                        out.close();
                        cursor = None;
                    }
                }
            }
        }
        TrimMode::Simultaneous => {
            for sp in &subpaths {
                let mut cursor = None;
                for &(n0, n1) in &intervals {
                    let local0 = n0 * sp.total_len;
                    let local1 = n1 * sp.total_len;
                    emit_subpath_range(sp, local0, local1, &mut out, &mut cursor);
                }
                if sp.closed
                    && intervals.len() == 1
                    && intervals[0].0 <= 1e-9
                    && intervals[0].1 >= 1.0 - 1e-9
                {
                    out.close();
                }
            }
        }
    }

    Ok(out)
}
