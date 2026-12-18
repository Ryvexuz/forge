//! Polyline stroking with Butt/Square/Round caps and Miter/Bevel/Round joins.
//!
//! Emits non-overlapping closed [`Polyline`] ribbon outlines intended to be
//! filled with [`crate::path::FillRule::NonZero`].

use std::fmt;

use crate::geom::{Point, Polyline};

/// Stroke end-cap style.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LineCap {
    #[default]
    Butt,
    Square,
    Round,
}

/// Stroke corner join style.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LineJoin {
    #[default]
    Miter,
    Bevel,
    Round,
}

/// Stroke style parameters.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StrokeStyle {
    pub width: f32,
    pub cap: LineCap,
    pub join: LineJoin,
    pub miter_limit: f32,
}

impl Default for StrokeStyle {
    fn default() -> Self {
        Self {
            width: 1.0,
            cap: LineCap::Butt,
            join: LineJoin::Miter,
            miter_limit: 4.0,
        }
    }
}

/// Errors produced when validating or stroking polylines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StrokeError {
    InvalidWidth,
    InvalidMiterLimit,
    NonFiniteCoordinate,
    InvalidDashPattern,
}

impl fmt::Display for StrokeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidWidth => write!(f, "stroke width must be finite and > 0"),
            Self::InvalidMiterLimit => write!(f, "stroke miter_limit must be finite and >= 0"),
            Self::NonFiniteCoordinate => write!(f, "stroke polyline contains NaN or infinity"),
            Self::InvalidDashPattern => write!(
                f,
                "dash pattern must have finite non-negative entries with positive sum and finite offset"
            ),
        }
    }
}

impl std::error::Error for StrokeError {}

/// Dash pattern parameters following SVG `stroke-dasharray` / `stroke-dashoffset` semantics.
///
/// Odd-length `array` values are doubled so each cycle alternates evenly between
/// "on" (dash) and "off" (gap) lengths. [`dash_polyline`] rejects empty arrays,
/// negative or non-finite entries, zero-sum arrays, and non-finite offsets with
/// [`StrokeError::InvalidDashPattern`].
#[derive(Debug, Clone, PartialEq)]
pub struct DashPattern {
    pub array: Vec<f32>,
    pub offset: f32,
}

const MAX_DASH_CYCLES: usize = 4_096;
const MAX_DASH_RUNS: usize = 16_384;

fn disk_polygon(center: Point, radius: f32) -> Polyline {
    let steps = ((std::f32::consts::PI / (1.0 - (0.005_f32 / radius.max(0.5)).min(0.5)).acos())
        .ceil() as usize)
        .clamp(32, 256);
    let mut pts = Vec::with_capacity(steps);
    for i in 0..steps {
        let theta = (i as f32) * std::f32::consts::TAU / (steps as f32);
        let (s, c) = theta.sin_cos();
        pts.push(Point::new(center.x + radius * c, center.y + radius * s));
    }
    Polyline::new(pts, true)
}

fn square_poly(center: Point, half_w: f32) -> Polyline {
    Polyline::new(
        vec![
            Point::new(center.x - half_w, center.y - half_w),
            Point::new(center.x + half_w, center.y - half_w),
            Point::new(center.x + half_w, center.y + half_w),
            Point::new(center.x - half_w, center.y + half_w),
        ],
        true,
    )
}

fn push_arc(center: Point, radius: f32, start_angle: f32, sweep_angle: f32, out: &mut Vec<Point>) {
    let steps = ((sweep_angle.abs() * radius.max(1.0) / 0.25).ceil() as usize).clamp(4, 96);
    for i in 0..=steps {
        let a = start_angle + sweep_angle * ((i as f32) / (steps as f32));
        let (s, c) = a.sin_cos();
        out.push(Point::new(center.x + radius * c, center.y + radius * s));
    }
}

fn push_outer_join(
    p: Point,
    n_prev: Point,
    n_next: Point,
    dot: f32,
    half_w: f32,
    style: StrokeStyle,
    side_out: &mut Vec<Point>,
) {
    let a = Point::new(p.x + n_prev.x * half_w, p.y + n_prev.y * half_w);
    let b = Point::new(p.x + n_next.x * half_w, p.y + n_next.y * half_w);

    match style.join {
        LineJoin::Bevel => {
            side_out.push(a);
            side_out.push(b);
        }
        LineJoin::Miter => {
            let sin_half_sq = 0.5 * (1.0 + dot);
            if sin_half_sq > 1e-9 {
                let ratio = 1.0 / sin_half_sq.sqrt();
                if ratio <= style.miter_limit {
                    let mx = n_prev.x + n_next.x;
                    let my = n_prev.y + n_next.y;
                    let m_len_sq = mx * mx + my * my;
                    if m_len_sq > 1e-12 {
                        let scale = (half_w * 2.0) / m_len_sq;
                        side_out.push(Point::new(p.x + mx * scale, p.y + my * scale));
                        return;
                    }
                }
            }
            side_out.push(a);
            side_out.push(b);
        }
        LineJoin::Round => {
            let a0 = n_prev.y.atan2(n_prev.x);
            let a1 = n_next.y.atan2(n_next.x);
            let mut sweep = a1 - a0;
            while sweep > std::f32::consts::PI {
                sweep -= std::f32::consts::TAU;
            }
            while sweep < -std::f32::consts::PI {
                sweep += std::f32::consts::TAU;
            }
            push_arc(p, half_w, a0, sweep, side_out);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn push_inner_join(
    p: Point,
    n_prev: Point,
    n_next: Point,
    dot: f32,
    len_prev: f32,
    len_next: f32,
    half_w: f32,
    side_out: &mut Vec<Point>,
) {
    if dot > -0.2 {
        let denom = 1.0 + dot;
        if denom > 1e-4 {
            let scale = half_w / denom;
            let ix = p.x + (n_prev.x + n_next.x) * scale;
            let iy = p.y + (n_prev.y + n_next.y) * scale;
            let miter_pt = Point::new(ix, iy);
            // Only use clean inner miter if it stays well within adjacent segment lengths.
            let dist_sq = (ix - p.x) * (ix - p.x) + (iy - p.y) * (iy - p.y);
            let max_r = half_w * 1.05 + len_prev.min(len_next);
            if dist_sq <= max_r * max_r {
                side_out.push(miter_pt);
                return;
            }
        }
    }
    side_out.push(Point::new(p.x + n_prev.x * half_w, p.y + n_prev.y * half_w));
    side_out.push(p);
    side_out.push(Point::new(p.x + n_next.x * half_w, p.y + n_next.y * half_w));
}

#[allow(clippy::too_many_arguments)]
fn emit_vertex_joins(
    p: Point,
    t0: Point,
    t1: Point,
    len0: f32,
    len1: f32,
    half_w: f32,
    style: StrokeStyle,
    left_out: &mut Vec<Point>,
    right_out: &mut Vec<Point>,
) {
    let n0 = Point::new(-t0.y, t0.x);
    let n1 = Point::new(-t1.y, t1.x);
    let cross = t0.x * t1.y - t0.y * t1.x;
    let dot = (t0.x * t1.x + t0.y * t1.y).clamp(-1.0, 1.0);

    if cross.abs() <= 1e-6 && dot > 0.0 {
        left_out.push(Point::new(p.x + n0.x * half_w, p.y + n0.y * half_w));
        right_out.push(Point::new(p.x - n0.x * half_w, p.y - n0.y * half_w));
        return;
    }

    if cross.abs() <= 1e-6 {
        // 180-degree reversal
        if style.join == LineJoin::Round {
            let a_left = n0.y.atan2(n0.x);
            push_arc(p, half_w, a_left, -std::f32::consts::PI, left_out);
            right_out.push(Point::new(p.x - n0.x * half_w, p.y - n0.y * half_w));
        } else {
            left_out.push(Point::new(p.x + n0.x * half_w, p.y + n0.y * half_w));
            left_out.push(Point::new(p.x + n1.x * half_w, p.y + n1.y * half_w));
            right_out.push(Point::new(p.x - n0.x * half_w, p.y - n0.y * half_w));
            right_out.push(Point::new(p.x - n1.x * half_w, p.y - n1.y * half_w));
        }
        return;
    }

    if cross > 0.0 {
        // Left (+n) is inner, Right (-n) is outer
        push_inner_join(p, n0, n1, dot, len0, len1, half_w, left_out);
        let rn0 = Point::new(-n0.x, -n0.y);
        let rn1 = Point::new(-n1.x, -n1.y);
        push_outer_join(p, rn0, rn1, dot, half_w, style, right_out);
    } else {
        // Left (+n) is outer, Right (-n) is inner
        push_outer_join(p, n0, n1, dot, half_w, style, left_out);
        let rn0 = Point::new(-n0.x, -n0.y);
        let rn1 = Point::new(-n1.x, -n1.y);
        push_inner_join(p, rn0, rn1, dot, len0, len1, half_w, right_out);
    }
}

/// Converts `polylines` into closed fill outlines for the given [`StrokeStyle`].
pub fn stroke(polylines: &[Polyline], style: StrokeStyle) -> Result<Vec<Polyline>, StrokeError> {
    if !style.width.is_finite() || style.width <= 0.0 {
        return Err(StrokeError::InvalidWidth);
    }
    if !style.miter_limit.is_finite() || style.miter_limit < 0.0 {
        return Err(StrokeError::InvalidMiterLimit);
    }

    let half_w = style.width * 0.5;
    let mut out = Vec::new();

    for poly in polylines {
        for p in &poly.points {
            if !p.is_finite() {
                return Err(StrokeError::NonFiniteCoordinate);
            }
        }
        if poly.points.is_empty() {
            continue;
        }

        let mut pts: Vec<Point> = Vec::with_capacity(poly.points.len());
        for &p in &poly.points {
            if pts.last().is_none_or(|prev| prev.distance(p) > 1e-6) {
                pts.push(p);
            }
        }
        if poly.closed && pts.len() > 1 && pts.first().unwrap().distance(*pts.last().unwrap()) <= 1e-6
        {
            pts.pop();
        }

        if pts.len() == 1 {
            let p = pts[0];
            match style.cap {
                LineCap::Butt => {}
                LineCap::Square => out.push(square_poly(p, half_w)),
                LineCap::Round => out.push(disk_polygon(p, half_w)),
            }
            continue;
        }

        let seg_count = if poly.closed {
            pts.len()
        } else {
            pts.len() - 1
        };
        let mut tangents = Vec::with_capacity(seg_count);
        let mut lengths = Vec::with_capacity(seg_count);
        for i in 0..seg_count {
            let a = pts[i];
            let b = pts[(i + 1) % pts.len()];
            let dx = b.x - a.x;
            let dy = b.y - a.y;
            let len = (dx * dx + dy * dy).sqrt();
            lengths.push(len);
            tangents.push(Point::new(dx / len, dy / len));
        }

        let mut left_side = Vec::with_capacity(seg_count * 2);
        let mut right_side = Vec::with_capacity(seg_count * 2);

        if poly.closed {
            for i in 0..seg_count {
                let prev_i = (i + seg_count - 1) % seg_count;
                emit_vertex_joins(
                    pts[i],
                    tangents[prev_i],
                    tangents[i],
                    lengths[prev_i],
                    lengths[i],
                    half_w,
                    style,
                    &mut left_side,
                    &mut right_side,
                );
            }
            right_side.reverse();
            out.push(Polyline::new(left_side, true));
            out.push(Polyline::new(right_side, true));
        } else {
            let t_start = tangents[0];
            let n_start = Point::new(-t_start.y, t_start.x);
            let p_start = pts[0];
            left_side.push(Point::new(
                p_start.x + n_start.x * half_w,
                p_start.y + n_start.y * half_w,
            ));
            right_side.push(Point::new(
                p_start.x - n_start.x * half_w,
                p_start.y - n_start.y * half_w,
            ));

            for i in 1..seg_count {
                emit_vertex_joins(
                    pts[i],
                    tangents[i - 1],
                    tangents[i],
                    lengths[i - 1],
                    lengths[i],
                    half_w,
                    style,
                    &mut left_side,
                    &mut right_side,
                );
            }

            let t_end = *tangents.last().expect("non-empty");
            let n_end = Point::new(-t_end.y, t_end.x);
            let p_end = *pts.last().expect("non-empty");
            left_side.push(Point::new(
                p_end.x + n_end.x * half_w,
                p_end.y + n_end.y * half_w,
            ));
            right_side.push(Point::new(
                p_end.x - n_end.x * half_w,
                p_end.y - n_end.y * half_w,
            ));

            let mut ribbon = left_side;

            // End cap from +n_end to -n_end
            match style.cap {
                LineCap::Butt => {}
                LineCap::Square => {
                    ribbon.push(Point::new(
                        p_end.x + (n_end.x + t_end.x) * half_w,
                        p_end.y + (n_end.y + t_end.y) * half_w,
                    ));
                    ribbon.push(Point::new(
                        p_end.x + (-n_end.x + t_end.x) * half_w,
                        p_end.y + (-n_end.y + t_end.y) * half_w,
                    ));
                }
                LineCap::Round => {
                    let a_start = n_end.y.atan2(n_end.x);
                    // Sweep from +n_end through +t_end to -n_end:
                    // n_end = (-t_y, t_x) is +90 deg from t_end, so -pi/2 reaches t_end -> -pi reaches -n_end.
                    push_arc(p_end, half_w, a_start, -std::f32::consts::PI, &mut ribbon);
                }
            }

            right_side.reverse();
            ribbon.extend(right_side);

            // Start cap from -n_start to +n_start
            match style.cap {
                LineCap::Butt => {}
                LineCap::Square => {
                    ribbon.push(Point::new(
                        p_start.x + (-n_start.x - t_start.x) * half_w,
                        p_start.y + (-n_start.y - t_start.y) * half_w,
                    ));
                    ribbon.push(Point::new(
                        p_start.x + (n_start.x - t_start.x) * half_w,
                        p_start.y + (n_start.y - t_start.y) * half_w,
                    ));
                }
                LineCap::Round => {
                    let a_start = (-n_start.y).atan2(-n_start.x);
                    // Sweep from -n_start through -t_start to +n_start: -pi.
                    push_arc(p_start, half_w, a_start, -std::f32::consts::PI, &mut ribbon);
                }
            }

            out.push(Polyline::new(ribbon, true));
        }
    }

    Ok(out)
}

/// Splits `polyline` into open "on" dash sub-polylines according to `pattern`.
///
/// Follows SVG dash semantics:
/// - Odd-length `pattern.array` is doubled before cycling.
/// - `pattern.offset` (positive or negative) is wrapped into `[0, cycle_len)`.
/// - Closed polylines include the closing segment back to `points[0]`.
/// - Intermediate vertices crossed by a dash are preserved verbatim.
/// - Extremely tiny dash cycles relative to total polyline length are clamped
///   by scaling the cycle length up to keep runtime and output bounded.
///
/// Returns [`StrokeError::NonFiniteCoordinate`] if any polyline point is non-finite,
/// and [`StrokeError::InvalidDashPattern`] if `pattern.offset` is non-finite or
/// `pattern.array` is empty, contains negative/non-finite values, or sums to `<= 0`.
pub fn dash_polyline(
    polyline: &Polyline,
    pattern: &DashPattern,
) -> Result<Vec<Polyline>, StrokeError> {
    for p in &polyline.points {
        if !p.is_finite() {
            return Err(StrokeError::NonFiniteCoordinate);
        }
    }

    if !pattern.offset.is_finite() || pattern.array.is_empty() {
        return Err(StrokeError::InvalidDashPattern);
    }

    let mut dashes: Vec<f64> = Vec::with_capacity(
        if pattern.array.len() % 2 == 1 {
            pattern.array.len() * 2
        } else {
            pattern.array.len()
        },
    );
    let mut raw_sum = 0.0_f64;
    for &v in &pattern.array {
        if !v.is_finite() || v < 0.0 {
            return Err(StrokeError::InvalidDashPattern);
        }
        let vf = v as f64;
        raw_sum += vf;
        dashes.push(vf);
    }
    if !raw_sum.is_finite() || raw_sum <= 0.0 {
        return Err(StrokeError::InvalidDashPattern);
    }

    if dashes.len() % 2 == 1 {
        let copy = dashes.clone();
        dashes.extend(copy);
    }
    let mut cycle_len: f64 = dashes.iter().sum();
    if !cycle_len.is_finite() || cycle_len <= 0.0 {
        return Err(StrokeError::InvalidDashPattern);
    }

    if polyline.points.len() < 2 {
        return Ok(Vec::new());
    }

    let seg_count = if polyline.closed {
        polyline.points.len()
    } else {
        polyline.points.len() - 1
    };
    let mut segments = Vec::with_capacity(seg_count);
    let mut total_len = 0.0_f64;
    for i in 0..seg_count {
        let a = polyline.points[i];
        let b = polyline.points[(i + 1) % polyline.points.len()];
        let dx = b.x as f64 - a.x as f64;
        let dy = b.y as f64 - a.y as f64;
        let len = dx.hypot(dy);
        if !len.is_finite() {
            return Err(StrokeError::NonFiniteCoordinate);
        }
        if len > 0.0 {
            total_len += len;
            segments.push((a, b, len));
        }
    }
    if segments.is_empty() || total_len <= 0.0 {
        return Ok(Vec::new());
    }

    let mut phase = (pattern.offset as f64).rem_euclid(cycle_len);
    if phase >= cycle_len {
        phase = 0.0;
    }

    // Clamp runaway cycle counts by scaling the cycle proportionally while preserving phase.
    let min_cycle_len = total_len / (MAX_DASH_CYCLES as f64);
    if cycle_len < min_cycle_len {
        let scale = min_cycle_len / cycle_len;
        for d in &mut dashes {
            *d *= scale;
        }
        phase *= scale;
        cycle_len = min_cycle_len;
        if phase >= cycle_len {
            phase = 0.0;
        }
    }

    // Locate starting pattern entry (skipping zero-length entries safely).
    let mut dash_idx = 0usize;
    let mut dash_rem = 0.0_f64;
    for _ in 0..dashes.len() {
        let d = dashes[dash_idx];
        if d > 0.0 && phase < d {
            dash_rem = d - phase;
            break;
        }
        phase -= d;
        dash_idx = (dash_idx + 1) % dashes.len();
    }
    if dash_rem <= 0.0 {
        for (i, &d) in dashes.iter().enumerate() {
            if d > 0.0 {
                dash_idx = i;
                dash_rem = d;
                break;
            }
        }
    }

    let lerp = |a: Point, b: Point, t: f64| -> Point {
        Point::new(
            (a.x as f64 + (b.x as f64 - a.x as f64) * t) as f32,
            (a.y as f64 + (b.y as f64 - a.y as f64) * t) as f32,
        )
    };

    let mut out: Vec<Polyline> = Vec::new();
    let mut current_run: Vec<Point> = Vec::new();
    let mut on = dash_idx.is_multiple_of(2);

    'segments: for (a, b, seg_len) in segments {
        let mut seg_pos = 0.0_f64;

        if on && current_run.is_empty() {
            current_run.push(a);
        }

        while seg_pos < seg_len {
            let seg_rem = seg_len - seg_pos;
            let step = seg_rem.min(dash_rem);
            let next_pos = seg_pos + step;
            if next_pos <= seg_pos {
                break;
            }

            let consumes_dash = dash_rem <= seg_rem;
            if consumes_dash {
                let mut next_rem = 0.0_f64;
                for _ in 0..dashes.len() {
                    dash_idx = (dash_idx + 1) % dashes.len();
                    if dashes[dash_idx] > 0.0 {
                        next_rem = dashes[dash_idx];
                        break;
                    }
                }
                let next_on = dash_idx.is_multiple_of(2);
                dash_rem = next_rem;

                if on {
                    if !next_on || next_pos >= seg_len {
                        let p_end = if next_pos >= seg_len {
                            b
                        } else {
                            lerp(a, b, next_pos / seg_len)
                        };
                        if current_run
                            .last()
                            .is_none_or(|prev| prev.distance(p_end) > 0.0)
                        {
                            current_run.push(p_end);
                        }
                    }
                    if !next_on {
                        if current_run.len() >= 2 {
                            out.push(Polyline::new(std::mem::take(&mut current_run), false));
                            if out.len() >= MAX_DASH_RUNS {
                                break 'segments;
                            }
                        } else {
                            current_run.clear();
                        }
                    }
                } else if next_on && next_pos < seg_len {
                    let p = lerp(a, b, next_pos / seg_len);
                    current_run.clear();
                    current_run.push(p);
                }

                on = next_on;
                seg_pos = next_pos;
                if dash_rem <= 0.0 {
                    break 'segments;
                }
            } else {
                if on && current_run.last().is_none_or(|prev| prev.distance(b) > 0.0) {
                    current_run.push(b);
                }
                dash_rem -= step;
                seg_pos = seg_len;
            }
        }
    }

    if on && current_run.len() >= 2 && out.len() < MAX_DASH_RUNS {
        out.push(Polyline::new(current_run, false));
    }

    Ok(out)
}

/// Splits `polyline` with [`dash_polyline`] and strokes the resulting open dash
/// runs with [`stroke`].
pub fn stroke_dashed_polyline(
    polyline: &Polyline,
    style: StrokeStyle,
    pattern: &DashPattern,
) -> Result<Vec<Polyline>, StrokeError> {
    let dashed = dash_polyline(polyline, pattern)?;
    stroke(&dashed, style)
}
