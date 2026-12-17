use std::collections::{BTreeMap, BTreeSet};

use crate::error::CamError;

pub type Vec2 = [f64; 2];

const EPS_LEN: f64 = 1e-9;
const EPS_AREA: f64 = 1e-9;
const EPS_OFFSET_AREA: f64 = 1e-6;
const EPS_SNAP: f64 = 1e-8;
const MITER_LIMIT_RATIO: f64 = 2.5;

#[derive(Debug, Clone, PartialEq)]
pub struct Polygon2D {
    pub vertices: Vec<Vec2>,
}

impl Polygon2D {
    pub fn new(mut vertices: Vec<Vec2>) -> Result<Self, CamError> {
        if vertices.len() < 3 {
            return Err(CamError::invalid_input(
                "Polygon2D::new",
                "polygon must have at least 3 vertices",
            ));
        }
        for (idx, v) in vertices.iter_mut().enumerate() {
            if !v[0].is_finite() || !v[1].is_finite() {
                return Err(CamError::non_finite(format!("Polygon2D vertex {idx}")));
            }
            if v[0] == 0.0 {
                v[0] = 0.0;
            }
            if v[1] == 0.0 {
                v[1] = 0.0;
            }
        }

        let n = vertices.len();
        for i in 0..n {
            let a = vertices[i];
            let b = vertices[(i + 1) % n];
            if dist2(a, b) <= EPS_LEN {
                return Err(CamError::invalid_input(
                    "Polygon2D::new",
                    format!("degenerate zero-length edge at vertex {i}"),
                ));
            }
        }

        for i in 0..n {
            let a1 = vertices[i];
            let a2 = vertices[(i + 1) % n];
            let da = normalize2([a2[0] - a1[0], a2[1] - a1[1]]).unwrap();
            for j in (i + 1)..n {
                let b1 = vertices[j];
                let b2 = vertices[(j + 1) % n];
                let adjacent = j == i + 1 || (i == 0 && j == n - 1);
                if adjacent {
                    let db = normalize2([b2[0] - b1[0], b2[1] - b1[1]]).unwrap();
                    if dot2(da, db) < -1.0 + 1e-9 {
                        return Err(CamError::invalid_input(
                            "Polygon2D::new",
                            format!("collinear edge fold-back between edges {i} and {j}"),
                        ));
                    }
                } else if segments_intersect_or_touch(a1, a2, b1, b2, 1e-9) {
                    return Err(CamError::invalid_input(
                        "Polygon2D::new",
                        format!("self-intersection between edges {i} and {j}"),
                    ));
                }
            }
        }

        let area = signed_area_pts(&vertices);
        if area.abs() <= EPS_AREA {
            return Err(CamError::invalid_input(
                "Polygon2D::new",
                format!("degenerate polygon area {area}"),
            ));
        }
        if area < 0.0 {
            vertices.reverse();
        }
        Ok(Self { vertices })
    }

    pub fn rect(min_x: f64, min_y: f64, max_x: f64, max_y: f64) -> Result<Self, CamError> {
        if !min_x.is_finite() || !min_y.is_finite() || !max_x.is_finite() || !max_y.is_finite() {
            return Err(CamError::non_finite("Polygon2D::rect"));
        }
        if max_x <= min_x + EPS_LEN || max_y <= min_y + EPS_LEN {
            return Err(CamError::invalid_input(
                "Polygon2D::rect",
                "rect requires max_x > min_x and max_y > min_y",
            ));
        }
        Self::new(vec![
            [min_x, min_y],
            [max_x, min_y],
            [max_x, max_y],
            [min_x, max_y],
        ])
    }

    /// Regular CCW `segments`-gon inscribed inside the circle `(center, radius)`.
    /// Every point on or inside the polygon lies strictly within `radius` of `center`.
    pub fn circle_inscribed(center: Vec2, radius: f64, segments: usize) -> Result<Self, CamError> {
        if !center[0].is_finite() || !center[1].is_finite() || !radius.is_finite() {
            return Err(CamError::non_finite("Polygon2D::circle_inscribed"));
        }
        if radius <= EPS_LEN || segments < 3 {
            return Err(CamError::invalid_input(
                "Polygon2D::circle_inscribed",
                "requires radius > 0 and segments >= 3",
            ));
        }
        let mut verts = Vec::with_capacity(segments);
        for k in 0..segments {
            let ang = std::f64::consts::TAU * (k as f64) / (segments as f64);
            verts.push([
                center[0] + radius * ang.cos(),
                center[1] + radius * ang.sin(),
            ]);
        }
        Self::new(verts)
    }

    /// Regular CCW `segments`-gon circumscribed outside the circle `(center, radius)`.
    /// Every edge is tangent to the circle, so every point outside the polygon is at distance `>= radius`.
    pub fn circle_circumscribed(
        center: Vec2,
        radius: f64,
        segments: usize,
    ) -> Result<Self, CamError> {
        if !center[0].is_finite() || !center[1].is_finite() || !radius.is_finite() {
            return Err(CamError::non_finite("Polygon2D::circle_circumscribed"));
        }
        if radius <= EPS_LEN || segments < 3 {
            return Err(CamError::invalid_input(
                "Polygon2D::circle_circumscribed",
                "requires radius > 0 and segments >= 3",
            ));
        }
        let half = std::f64::consts::PI / (segments as f64);
        let r_vert = radius / half.cos();
        let mut verts = Vec::with_capacity(segments);
        for k in 0..segments {
            let ang = std::f64::consts::TAU * (k as f64) / (segments as f64);
            verts.push([
                center[0] + r_vert * ang.cos(),
                center[1] + r_vert * ang.sin(),
            ]);
        }
        Self::new(verts)
    }

    pub fn signed_area(&self) -> f64 {
        signed_area_pts(&self.vertices)
    }

    pub fn bounds(&self) -> (Vec2, Vec2) {
        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        for &v in &self.vertices {
            min_x = min_x.min(v[0]);
            min_y = min_y.min(v[1]);
            max_x = max_x.max(v[0]);
            max_y = max_y.max(v[1]);
        }
        ([min_x, min_y], [max_x, max_y])
    }

    pub fn contains_point(&self, p: Vec2) -> bool {
        if !p[0].is_finite() || !p[1].is_finite() {
            return false;
        }
        if self.min_edge_distance(p) <= 1e-9 {
            return true;
        }
        point_in_polygon_ray(p, &self.vertices)
    }

    pub fn min_edge_distance(&self, p: Vec2) -> f64 {
        let n = self.vertices.len();
        let mut best = f64::INFINITY;
        for i in 0..n {
            let a = self.vertices[i];
            let b = self.vertices[(i + 1) % n];
            best = best.min(point_segment_distance(p, a, b));
        }
        best
    }

    pub fn offset(&self, delta_mm: f64) -> Result<Vec<Polygon2D>, CamError> {
        if !delta_mm.is_finite() {
            return Err(CamError::non_finite("Polygon2D::offset delta_mm"));
        }
        if delta_mm.abs() <= 1e-12 {
            return Ok(vec![self.clone()]);
        }

        let raw = build_raw_offset_polyline(&self.vertices, delta_mm);
        if raw.len() < 3 {
            return Ok(Vec::new());
        }

        extract_valid_offset_polygons(&raw, self, delta_mm)
    }
}

pub(crate) fn signed_area_pts(pts: &[Vec2]) -> f64 {
    let n = pts.len();
    if n < 3 {
        return 0.0;
    }
    let mut sum = 0.0;
    for i in 0..n {
        let a = pts[i];
        let b = pts[(i + 1) % n];
        sum += a[0] * b[1] - b[0] * a[1];
    }
    0.5 * sum
}

pub(crate) fn dist2(a: Vec2, b: Vec2) -> f64 {
    (b[0] - a[0]).hypot(b[1] - a[1])
}

pub(crate) fn dot2(a: Vec2, b: Vec2) -> f64 {
    a[0] * b[0] + a[1] * b[1]
}

pub(crate) fn cross2(a: Vec2, b: Vec2) -> f64 {
    a[0] * b[1] - a[1] * b[0]
}

pub(crate) fn normalize2(v: Vec2) -> Option<Vec2> {
    let len = v[0].hypot(v[1]);
    if len <= 1e-15 || !len.is_finite() {
        None
    } else {
        Some([v[0] / len, v[1] / len])
    }
}

pub(crate) fn point_segment_distance(p: Vec2, a: Vec2, b: Vec2) -> f64 {
    let ab = [b[0] - a[0], b[1] - a[1]];
    let len_sq = dot2(ab, ab);
    if len_sq <= 1e-24 {
        return dist2(p, a);
    }
    let ap = [p[0] - a[0], p[1] - a[1]];
    let t = (dot2(ap, ab) / len_sq).clamp(0.0, 1.0);
    let proj = [a[0] + t * ab[0], a[1] + t * ab[1]];
    dist2(p, proj)
}

pub(crate) fn point_in_polygon_ray(p: Vec2, poly: &[Vec2]) -> bool {
    let n = poly.len();
    let mut inside = false;
    for i in 0..n {
        let a = poly[i];
        let b = poly[(i + 1) % n];
        let cond = (a[1] > p[1]) != (b[1] > p[1]);
        if cond {
            let x_int = a[0] + (p[1] - a[1]) * (b[0] - a[0]) / (b[1] - a[1]);
            if p[0] < x_int {
                inside = !inside;
            }
        }
    }
    inside
}

pub(crate) fn polygon_min_edge_distance(a: &Polygon2D, b: &Polygon2D) -> f64 {
    let na = a.vertices.len();
    let nb = b.vertices.len();
    let mut best = f64::INFINITY;
    for i in 0..na {
        let a1 = a.vertices[i];
        let a2 = a.vertices[(i + 1) % na];
        for j in 0..nb {
            let b1 = b.vertices[j];
            let b2 = b.vertices[(j + 1) % nb];
            if segments_intersect_or_touch(a1, a2, b1, b2, 1e-12) {
                return 0.0;
            }
            best = best
                .min(point_segment_distance(a1, b1, b2))
                .min(point_segment_distance(b1, a1, a2));
        }
    }
    best
}

pub(crate) fn polygons_intersect_or_overlap(a: &Polygon2D, b: &Polygon2D) -> bool {
    if polygon_min_edge_distance(a, b) <= 1e-9 {
        return true;
    }
    a.contains_point(b.vertices[0]) || b.contains_point(a.vertices[0])
}

pub(crate) fn point_in_domain(p: Vec2, bounds: &[Polygon2D], islands: &[Polygon2D]) -> bool {
    let in_bounds = bounds.iter().any(|b| b.contains_point(p));
    if !in_bounds {
        return false;
    }
    let in_island = islands
        .iter()
        .any(|isl| isl.contains_point(p) && isl.min_edge_distance(p) > 1e-7);
    !in_island
}

pub(crate) fn segment_inside_domain(
    a: Vec2,
    b: Vec2,
    bounds: &[Polygon2D],
    islands: &[Polygon2D],
) -> bool {
    if !point_in_domain(a, bounds, islands) || !point_in_domain(b, bounds, islands) {
        return false;
    }
    let mid = [0.5 * (a[0] + b[0]), 0.5 * (a[1] + b[1])];
    if !point_in_domain(mid, bounds, islands) {
        return false;
    }
    let mut split_ts = vec![0.0_f64, 1.0_f64];
    for poly in bounds.iter().chain(islands.iter()) {
        let n = poly.vertices.len();
        for i in 0..n {
            let c = poly.vertices[i];
            let d = poly.vertices[(i + 1) % n];
            collect_segment_intersection_params(a, b, c, d, &mut split_ts, &mut Vec::new());
        }
    }
    split_ts.sort_by(|x, y| x.total_cmp(y));
    split_ts.dedup_by(|x, y| (*x - *y).abs() < 1e-9);
    for w in split_ts.windows(2) {
        let tm = 0.5 * (w[0] + w[1]);
        let pt = [a[0] + tm * (b[0] - a[0]), a[1] + tm * (b[1] - a[1])];
        if !point_in_domain(pt, bounds, islands) {
            return false;
        }
    }
    true
}

pub(crate) fn clip_polyline_to_domain(
    pts: &[Vec2],
    closed: bool,
    bounds: &[Polygon2D],
    islands: &[Polygon2D],
) -> Vec<(Vec<Vec2>, bool)> {
    if pts.len() < 2 {
        return Vec::new();
    }
    let seg_count = if closed { pts.len() } else { pts.len() - 1 };
    let mut kept_segs: Vec<(Vec2, Vec2)> = Vec::new();

    for i in 0..seg_count {
        let a = pts[i];
        let b = pts[(i + 1) % pts.len()];
        if dist2(a, b) <= 1e-10 {
            continue;
        }
        let mut ts = vec![0.0_f64, 1.0_f64];
        for poly in bounds.iter().chain(islands.iter()) {
            let n = poly.vertices.len();
            for j in 0..n {
                let c = poly.vertices[j];
                let d = poly.vertices[(j + 1) % n];
                collect_segment_intersection_params(a, b, c, d, &mut ts, &mut Vec::new());
            }
        }
        ts.sort_by(|x, y| x.total_cmp(y));
        ts.dedup_by(|x, y| (*x - *y).abs() < 1e-9);
        for w in ts.windows(2) {
            if w[1] - w[0] <= 1e-9 {
                continue;
            }
            let p0 = [a[0] + w[0] * (b[0] - a[0]), a[1] + w[0] * (b[1] - a[1])];
            let p1 = [a[0] + w[1] * (b[0] - a[0]), a[1] + w[1] * (b[1] - a[1])];
            let mid = [0.5 * (p0[0] + p1[0]), 0.5 * (p0[1] + p1[1])];
            if point_in_domain(mid, bounds, islands) {
                if let Some(last) = kept_segs.last_mut()
                    && dist2(last.1, p0) <= 1e-7
                {
                    let same_dir = normalize2([last.1[0] - last.0[0], last.1[1] - last.0[1]])
                        .zip(normalize2([p1[0] - p0[0], p1[1] - p0[1]]))
                        .is_some_and(|(d1, d2)| dot2(d1, d2) > 1.0 - 1e-9);
                    if same_dir {
                        last.1 = p1;
                        continue;
                    }
                }
                kept_segs.push((p0, p1));
            }
        }
    }

    if kept_segs.is_empty() {
        return Vec::new();
    }

    // Check if the entire closed loop survived unclipped.
    if closed && kept_segs.len() == seg_count {
        let mut all_connected = true;
        for i in 0..kept_segs.len() {
            let next = (i + 1) % kept_segs.len();
            if dist2(kept_segs[i].1, kept_segs[next].0) > 1e-6 {
                all_connected = false;
                break;
            }
        }
        if all_connected {
            let poly_pts: Vec<Vec2> = kept_segs.iter().map(|s| s.0).collect();
            return vec![(poly_pts, true)];
        }
    }

    let mut chains: Vec<Vec<Vec2>> = Vec::new();
    for (p0, p1) in kept_segs {
        if let Some(chain) = chains.last_mut()
            && dist2(*chain.last().unwrap(), p0) <= 1e-6
        {
            chain.push(p1);
            continue;
        }
        chains.push(vec![p0, p1]);
    }

    if closed
        && chains.len() > 1
        && dist2(*chains.last().unwrap().last().unwrap(), chains[0][0]) <= 1e-6
    {
        let tail = chains.pop().unwrap();
        let mut merged = tail;
        merged.extend_from_slice(&chains[0][1..]);
        chains[0] = merged;
    }

    chains
        .into_iter()
        .filter(|c| c.len() >= 2)
        .map(|mut c| {
            let is_closed = c.len() >= 4 && dist2(c[0], *c.last().unwrap()) <= 1e-6;
            if is_closed {
                c.pop();
                (c, true)
            } else {
                (c, false)
            }
        })
        .collect()
}

pub(crate) fn scanline_x_intervals(y: f64, polys: &[Polygon2D]) -> Vec<(f64, f64)> {
    let mut xs = Vec::new();
    for poly in polys {
        let n = poly.vertices.len();
        for i in 0..n {
            let a = poly.vertices[i];
            let b = poly.vertices[(i + 1) % n];
            let crosses = (a[1] <= y && y < b[1]) || (b[1] <= y && y < a[1]);
            if crosses {
                let x = a[0] + (y - a[1]) * (b[0] - a[0]) / (b[1] - a[1]);
                xs.push(x);
            }
        }
    }
    xs.sort_by(|a, b| a.total_cmp(b));
    let mut intervals = Vec::new();
    for pair in xs.as_chunks::<2>().0 {
        if pair[1] > pair[0] + 1e-9 {
            intervals.push((pair[0], pair[1]));
        }
    }
    merge_intervals(intervals)
}

pub(crate) fn subtract_intervals(base: &[(f64, f64)], holes: &[(f64, f64)]) -> Vec<(f64, f64)> {
    let mut current = base.to_vec();
    for &(hx0, hx1) in holes {
        let mut next = Vec::new();
        for (ax0, ax1) in current {
            if hx1 <= ax0 + 1e-9 || hx0 >= ax1 - 1e-9 {
                next.push((ax0, ax1));
            } else {
                if hx0 > ax0 + 1e-9 {
                    next.push((ax0, hx0));
                }
                if hx1 < ax1 - 1e-9 {
                    next.push((hx1, ax1));
                }
            }
        }
        current = next;
    }
    current
}

fn merge_intervals(mut intervals: Vec<(f64, f64)>) -> Vec<(f64, f64)> {
    if intervals.is_empty() {
        return intervals;
    }
    intervals.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut out = vec![intervals[0]];
    for (s, e) in intervals.into_iter().skip(1) {
        let last = out.last_mut().unwrap();
        if s <= last.1 + 1e-9 {
            last.1 = last.1.max(e);
        } else {
            out.push((s, e));
        }
    }
    out
}

fn line_intersection(p1: Vec2, d1: Vec2, p2: Vec2, d2: Vec2) -> Option<Vec2> {
    let denom = cross2(d1, d2);
    if denom.abs() <= 1e-12 {
        return None;
    }
    let diff = [p2[0] - p1[0], p2[1] - p1[1]];
    let t = cross2(diff, d2) / denom;
    Some([p1[0] + t * d1[0], p1[1] + t * d1[1]])
}

fn build_raw_offset_polyline(verts: &[Vec2], delta: f64) -> Vec<Vec2> {
    let n = verts.len();
    let mut dirs = Vec::with_capacity(n);
    let mut norms = Vec::with_capacity(n);
    for i in 0..n {
        let d = normalize2([
            verts[(i + 1) % n][0] - verts[i][0],
            verts[(i + 1) % n][1] - verts[i][1],
        ])
        .unwrap();
        // Outward unit normal for CCW polygon.
        let nrm = [d[1], -d[0]];
        dirs.push(d);
        norms.push(nrm);
    }

    let mut raw: Vec<Vec2> = Vec::with_capacity(n * 2);
    let miter_limit = MITER_LIMIT_RATIO * delta.abs();

    for i in 0..n {
        let prev = (i + n - 1) % n;
        let v = verts[i];
        let d_prev = dirs[prev];
        let d_curr = dirs[i];
        let n_prev = norms[prev];
        let n_curr = norms[i];

        let p_prev = [v[0] + delta * n_prev[0], v[1] + delta * n_prev[1]];
        let p_curr = [v[0] + delta * n_curr[0], v[1] + delta * n_curr[1]];

        let c = cross2(d_prev, d_curr);
        let dot = dot2(d_prev, d_curr);

        if c.abs() < 1e-9 && dot > 0.0 {
            raw.push(p_curr);
            continue;
        }

        let is_outer_corner = delta * c > 0.0 || (c.abs() < 1e-9 && dot < 0.0);
        if is_outer_corner {
            if let Some(m) = line_intersection(p_prev, d_prev, p_curr, d_curr)
                && dist2(m, v) <= miter_limit + 1e-9
            {
                raw.push(m);
                continue;
            }
            // Bevel-clip acute outer miter exceeding 2.5 * |delta_mm|.
            let sign = delta.signum();
            let bis_raw = [
                sign * (n_prev[0] + n_curr[0]),
                sign * (n_prev[1] + n_curr[1]),
            ];
            let u_out = normalize2(bis_raw).unwrap_or_else(|| {
                normalize2([d_prev[0] - d_curr[0], d_prev[1] - d_curr[1]]).unwrap_or(n_prev)
            });
            let bp = [v[0] + delta.abs() * u_out[0], v[1] + delta.abs() * u_out[1]];
            let bevel_dir = [-u_out[1], u_out[0]];
            let b1 = line_intersection(p_prev, d_prev, bp, bevel_dir).unwrap_or(p_prev);
            let b2 = line_intersection(p_curr, d_curr, bp, bevel_dir).unwrap_or(p_curr);
            raw.push(b1);
            if dist2(b1, b2) > 1e-9 {
                raw.push(b2);
            }
        } else if let Some(m) = line_intersection(p_prev, d_prev, p_curr, d_curr) {
            raw.push(m);
        } else {
            raw.push(p_prev);
            if dist2(p_prev, p_curr) > 1e-9 {
                raw.push(p_curr);
            }
        }
    }

    // Deduplicate consecutive near-identical vertices.
    let mut cleaned: Vec<Vec2> = Vec::with_capacity(raw.len());
    for pt in raw {
        if cleaned.last().is_none_or(|last| dist2(*last, pt) > 1e-9) {
            cleaned.push(pt);
        }
    }
    if cleaned.len() >= 2 && dist2(*cleaned.first().unwrap(), *cleaned.last().unwrap()) <= 1e-9 {
        cleaned.pop();
    }
    cleaned
}

fn segments_intersect_or_touch(a1: Vec2, a2: Vec2, b1: Vec2, b2: Vec2, tol: f64) -> bool {
    let min_ax = a1[0].min(a2[0]) - tol;
    let max_ax = a1[0].max(a2[0]) + tol;
    let min_ay = a1[1].min(a2[1]) - tol;
    let max_ay = a1[1].max(a2[1]) + tol;
    let min_bx = b1[0].min(b2[0]) - tol;
    let max_bx = b1[0].max(b2[0]) + tol;
    let min_by = b1[1].min(b2[1]) - tol;
    let max_by = b1[1].max(b2[1]) + tol;
    if max_ax < min_bx || max_bx < min_ax || max_ay < min_by || max_by < min_ay {
        return false;
    }

    let da = [a2[0] - a1[0], a2[1] - a1[1]];
    let db = [b2[0] - b1[0], b2[1] - b1[1]];
    let denom = cross2(da, db);
    if denom.abs() > 1e-12 {
        let diff = [b1[0] - a1[0], b1[1] - a1[1]];
        let t = cross2(diff, db) / denom;
        let u = cross2(diff, da) / denom;
        let len_a = da[0].hypot(da[1]).max(1e-12);
        let len_b = db[0].hypot(db[1]).max(1e-12);
        let eps_t = tol / len_a;
        let eps_u = tol / len_b;
        return t >= -eps_t && t <= 1.0 + eps_t && u >= -eps_u && u <= 1.0 + eps_u;
    }

    point_segment_distance(a1, b1, b2) <= tol
        || point_segment_distance(a2, b1, b2) <= tol
        || point_segment_distance(b1, a1, a2) <= tol
        || point_segment_distance(b2, a1, a2) <= tol
}

fn collect_segment_intersection_params(
    a1: Vec2,
    a2: Vec2,
    b1: Vec2,
    b2: Vec2,
    ts_a: &mut Vec<f64>,
    ts_b: &mut Vec<f64>,
) {
    let min_ax = a1[0].min(a2[0]) - 1e-9;
    let max_ax = a1[0].max(a2[0]) + 1e-9;
    let min_ay = a1[1].min(a2[1]) - 1e-9;
    let max_ay = a1[1].max(a2[1]) + 1e-9;
    let min_bx = b1[0].min(b2[0]) - 1e-9;
    let max_bx = b1[0].max(b2[0]) + 1e-9;
    let min_by = b1[1].min(b2[1]) - 1e-9;
    let max_by = b1[1].max(b2[1]) + 1e-9;
    if max_ax < min_bx || max_bx < min_ax || max_ay < min_by || max_by < min_ay {
        return;
    }

    let da = [a2[0] - a1[0], a2[1] - a1[1]];
    let db = [b2[0] - b1[0], b2[1] - b1[1]];
    let len_a_sq = dot2(da, da);
    let len_b_sq = dot2(db, db);
    if len_a_sq <= 1e-24 || len_b_sq <= 1e-24 {
        return;
    }
    let denom = cross2(da, db);
    if denom.abs() > 1e-12 * (len_a_sq * len_b_sq).sqrt() {
        let diff = [b1[0] - a1[0], b1[1] - a1[1]];
        let t = cross2(diff, db) / denom;
        let u = cross2(diff, da) / denom;
        if (-1e-9..=1.0 + 1e-9).contains(&t) && (-1e-9..=1.0 + 1e-9).contains(&u) {
            ts_a.push(t.clamp(0.0, 1.0));
            ts_b.push(u.clamp(0.0, 1.0));
        }
    } else {
        // Collinear or parallel overlap: check point-segment proximity.
        if point_segment_distance(b1, a1, a2) <= 1e-8 {
            let t = (dot2([b1[0] - a1[0], b1[1] - a1[1]], da) / len_a_sq).clamp(0.0, 1.0);
            ts_a.push(t);
        }
        if point_segment_distance(b2, a1, a2) <= 1e-8 {
            let t = (dot2([b2[0] - a1[0], b2[1] - a1[1]], da) / len_a_sq).clamp(0.0, 1.0);
            ts_a.push(t);
        }
        if point_segment_distance(a1, b1, b2) <= 1e-8 {
            let u = (dot2([a1[0] - b1[0], a1[1] - b1[1]], db) / len_b_sq).clamp(0.0, 1.0);
            ts_b.push(u);
        }
        if point_segment_distance(a2, b1, b2) <= 1e-8 {
            let u = (dot2([a2[0] - b1[0], a2[1] - b1[1]], db) / len_b_sq).clamp(0.0, 1.0);
            ts_b.push(u);
        }
    }
}

fn intern_vertex(pt: Vec2, nodes: &mut Vec<Vec2>, tol: f64) -> usize {
    for (idx, &existing) in nodes.iter().enumerate() {
        if dist2(existing, pt) <= tol {
            return idx;
        }
    }
    let idx = nodes.len();
    nodes.push(pt);
    idx
}

fn winding_number(poly: &[Vec2], p: Vec2) -> i32 {
    let n = poly.len();
    let mut wn = 0i32;
    for i in 0..n {
        let a = poly[i];
        let b = poly[(i + 1) % n];
        if a[1] <= p[1] {
            if b[1] > p[1] && cross2([b[0] - a[0], b[1] - a[1]], [p[0] - a[0], p[1] - a[1]]) > 0.0 {
                wn += 1;
            }
        } else if b[1] <= p[1]
            && cross2([b[0] - a[0], b[1] - a[1]], [p[0] - a[0], p[1] - a[1]]) < 0.0
        {
            wn -= 1;
        }
    }
    wn
}

fn strictly_interior_point(poly: &[Vec2]) -> Option<Vec2> {
    let n = poly.len();
    if n < 3 {
        return None;
    }
    for i in 0..n {
        let a = poly[(i + n - 1) % n];
        let b = poly[i];
        let c = poly[(i + 1) % n];
        let area2 = cross2([b[0] - a[0], b[1] - a[1]], [c[0] - a[0], c[1] - a[1]]);
        if area2 <= 1e-12 {
            continue;
        }
        let mut contains_other = false;
        for (j, &p) in poly.iter().enumerate() {
            if j == (i + n - 1) % n || j == i || j == (i + 1) % n {
                continue;
            }
            if point_in_triangle_inclusive(p, a, b, c) {
                contains_other = true;
                break;
            }
        }
        if !contains_other {
            return Some([(a[0] + b[0] + c[0]) / 3.0, (a[1] + b[1] + c[1]) / 3.0]);
        }
    }
    None
}

fn point_in_triangle_inclusive(p: Vec2, a: Vec2, b: Vec2, c: Vec2) -> bool {
    let c1 = cross2([b[0] - a[0], b[1] - a[1]], [p[0] - a[0], p[1] - a[1]]);
    let c2 = cross2([c[0] - b[0], c[1] - b[1]], [p[0] - b[0], p[1] - b[1]]);
    let c3 = cross2([a[0] - c[0], a[1] - c[1]], [p[0] - c[0], p[1] - c[1]]);
    c1 >= -1e-12 && c2 >= -1e-12 && c3 >= -1e-12
}

fn extract_valid_offset_polygons(
    raw: &[Vec2],
    orig: &Polygon2D,
    delta_mm: f64,
) -> Result<Vec<Polygon2D>, CamError> {
    let m = raw.len();
    let mut ts: Vec<Vec<f64>> = vec![vec![0.0, 1.0]; m];

    for i in 0..m {
        let a1 = raw[i];
        let a2 = raw[(i + 1) % m];
        for j in (i + 1)..m {
            let b1 = raw[j];
            let b2 = raw[(j + 1) % m];
            let (mut ta, mut tb) = (Vec::new(), Vec::new());
            collect_segment_intersection_params(a1, a2, b1, b2, &mut ta, &mut tb);
            ts[i].extend(ta);
            ts[j].extend(tb);
        }
    }

    let mut nodes: Vec<Vec2> = Vec::new();
    let mut undir_edges: BTreeSet<(usize, usize)> = BTreeSet::new();

    for i in 0..m {
        let a = raw[i];
        let b = raw[(i + 1) % m];
        ts[i].sort_by(|x, y| x.total_cmp(y));
        ts[i].dedup_by(|x, y| (*x - *y).abs() < 1e-9);
        for w in ts[i].windows(2) {
            let p0 = [a[0] + w[0] * (b[0] - a[0]), a[1] + w[0] * (b[1] - a[1])];
            let p1 = [a[0] + w[1] * (b[0] - a[0]), a[1] + w[1] * (b[1] - a[1])];
            let u = intern_vertex(p0, &mut nodes, EPS_SNAP);
            let v = intern_vertex(p1, &mut nodes, EPS_SNAP);
            if u != v {
                undir_edges.insert((u.min(v), u.max(v)));
            }
        }
    }

    if undir_edges.is_empty() {
        return Ok(Vec::new());
    }

    // Build adjacency and prune degree < 2 dangling vertices iteratively.
    let mut adj: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for &(u, v) in &undir_edges {
        adj.entry(u).or_default().push(v);
        adj.entry(v).or_default().push(u);
    }

    loop {
        let low: Vec<usize> = adj
            .iter()
            .filter_map(|(&u, nbrs)| if nbrs.len() < 2 { Some(u) } else { None })
            .collect();
        if low.is_empty() {
            break;
        }
        for u in low {
            if let Some(nbrs) = adj.remove(&u) {
                for v in nbrs {
                    if let Some(vn) = adj.get_mut(&v) {
                        vn.retain(|&x| x != u);
                    }
                }
            }
        }
    }

    if adj.is_empty() {
        return Ok(Vec::new());
    }

    // Sort neighbors at each vertex by CCW outgoing angle.
    for (&u, nbrs) in &mut adj {
        let pu = nodes[u];
        nbrs.sort_by(|&a, &b| {
            let ang_a = (nodes[a][1] - pu[1]).atan2(nodes[a][0] - pu[0]);
            let ang_b = (nodes[b][1] - pu[1]).atan2(nodes[b][0] - pu[0]);
            ang_a.total_cmp(&ang_b)
        });
    }

    // Build half-edge next map for minimal faces to the LEFT of each half-edge.
    let mut next_he: BTreeMap<(usize, usize), (usize, usize)> = BTreeMap::new();
    for (&v, nbrs) in &adj {
        let deg = nbrs.len();
        for (idx, &u) in nbrs.iter().enumerate() {
            // Incoming half-edge (u -> v) reverses to (v -> u) at idx;
            // next edge around face to LEFT of (u -> v) is immediately CW from (v -> u).
            let w = nbrs[(idx + deg - 1) % deg];
            next_he.insert((u, v), (v, w));
        }
    }

    let mut visited: BTreeSet<(usize, usize)> = BTreeSet::new();
    let mut faces: Vec<Vec<(usize, usize)>> = Vec::new();
    let mut edge_to_face: BTreeMap<(usize, usize), usize> = BTreeMap::new();

    for &start_he in next_he.keys() {
        if visited.contains(&start_he) {
            continue;
        }
        let mut cycle = Vec::new();
        let mut cur = start_he;
        let mut valid_cycle = true;
        let limit = next_he.len() + 2;
        loop {
            if !visited.insert(cur) {
                valid_cycle = cur == start_he;
                break;
            }
            cycle.push(cur);
            if cycle.len() > limit {
                valid_cycle = false;
                break;
            }
            let Some(&nxt) = next_he.get(&cur) else {
                valid_cycle = false;
                break;
            };
            cur = nxt;
            if cur == start_he {
                break;
            }
        }
        if !valid_cycle || cycle.len() < 3 {
            continue;
        }
        let pts: Vec<Vec2> = cycle.iter().map(|&(u, _)| nodes[u]).collect();
        let area = signed_area_pts(&pts);
        if area <= EPS_OFFSET_AREA {
            continue;
        }
        let face_idx = faces.len();
        for &he in &cycle {
            edge_to_face.insert(he, face_idx);
        }
        faces.push(cycle);
    }

    if faces.is_empty() {
        return Ok(Vec::new());
    }

    let mut kept_face_flags = vec![false; faces.len()];
    for (idx, cycle) in faces.iter().enumerate() {
        let pts: Vec<Vec2> = cycle.iter().map(|&(u, _)| nodes[u]).collect();
        let Some(pt) = strictly_interior_point(&pts) else {
            continue;
        };
        if winding_number(raw, pt) < 1 {
            continue;
        }
        if delta_mm < 0.0
            && (!orig.contains_point(pt) || orig.min_edge_distance(pt) < delta_mm.abs() - 1e-4)
        {
            continue;
        }
        kept_face_flags[idx] = true;
    }

    // Collect uncanceled boundary half-edges of the kept faces union.
    let mut kept_edges: BTreeSet<(usize, usize)> = BTreeSet::new();
    for (idx, cycle) in faces.iter().enumerate() {
        if !kept_face_flags[idx] {
            continue;
        }
        for &(u, v) in cycle {
            if kept_edges.contains(&(v, u)) {
                kept_edges.remove(&(v, u));
            } else {
                kept_edges.insert((u, v));
            }
        }
    }

    if kept_edges.is_empty() {
        return Ok(Vec::new());
    }

    let mut used_edges: BTreeSet<(usize, usize)> = BTreeSet::new();
    let mut out_polys: Vec<Polygon2D> = Vec::new();

    for &start in &kept_edges {
        if used_edges.contains(&start) {
            continue;
        }
        let mut loop_nodes: Vec<usize> = Vec::new();
        let mut cur = start;
        let mut closed_ok = false;
        let max_steps = kept_edges.len() * 2 + 4;
        for _ in 0..max_steps {
            if !used_edges.insert(cur) {
                closed_ok = cur == start;
                break;
            }
            loop_nodes.push(cur.0);
            // Advance along boundary of kept union by skipping canceled twin edges.
            let mut probe = cur;
            let mut found_next = None;
            for _ in 0..=adj.get(&cur.1).map_or(1, Vec::len) {
                let Some(&nxt) = next_he.get(&probe) else {
                    break;
                };
                if kept_edges.contains(&nxt) {
                    found_next = Some(nxt);
                    break;
                }
                // Twin edge (nxt.1, nxt.0) is internal between two kept faces.
                probe = (nxt.1, nxt.0);
            }
            let Some(nxt) = found_next else {
                break;
            };
            cur = nxt;
            if cur == start {
                closed_ok = true;
                break;
            }
        }
        if !closed_ok || loop_nodes.len() < 3 {
            continue;
        }

        let raw_loop: Vec<Vec2> = loop_nodes.into_iter().map(|id| nodes[id]).collect();
        let simplified = simplify_collinear_closed(&raw_loop);
        if simplified.len() < 3 {
            continue;
        }
        let area = signed_area_pts(&simplified);
        if area <= EPS_OFFSET_AREA {
            continue;
        }
        if let Ok(poly) = Polygon2D::new(simplified) {
            out_polys.push(poly);
        }
    }

    Ok(out_polys)
}

fn simplify_collinear_closed(pts: &[Vec2]) -> Vec<Vec2> {
    let mut cur = pts.to_vec();
    let mut changed = true;
    while changed && cur.len() >= 3 {
        changed = false;
        let n = cur.len();
        let mut next = Vec::with_capacity(n);
        for i in 0..n {
            let a = cur[(i + n - 1) % n];
            let b = cur[i];
            let c = cur[(i + 1) % n];
            if dist2(a, b) <= 1e-9 {
                changed = true;
                continue;
            }
            if let (Some(d1), Some(d2)) = (
                normalize2([b[0] - a[0], b[1] - a[1]]),
                normalize2([c[0] - b[0], c[1] - b[1]]),
            ) && cross2(d1, d2).abs() <= 1e-10
                && dot2(d1, d2) > 0.0
            {
                changed = true;
                continue;
            }
            next.push(b);
        }
        cur = next;
    }
    cur
}

/// Andrew's monotone chain 2D CCW convex hull.
pub(crate) fn convex_hull_2d(points: &[Vec2]) -> Vec<Vec2> {
    let mut pts: Vec<Vec2> = points
        .iter()
        .copied()
        .filter(|p| p[0].is_finite() && p[1].is_finite())
        .collect();
    if pts.len() < 3 {
        return pts;
    }
    pts.sort_by(|a, b| a[0].total_cmp(&b[0]).then_with(|| a[1].total_cmp(&b[1])));
    pts.dedup_by(|a, b| dist2(*a, *b) <= 1e-8);
    if pts.len() < 3 {
        return pts;
    }

    let mut lower: Vec<Vec2> = Vec::with_capacity(pts.len());
    for &p in &pts {
        while lower.len() >= 2 {
            let a = lower[lower.len() - 2];
            let b = lower[lower.len() - 1];
            if cross2([b[0] - a[0], b[1] - a[1]], [p[0] - a[0], p[1] - a[1]]) <= 1e-11 {
                lower.pop();
            } else {
                break;
            }
        }
        lower.push(p);
    }

    let mut upper: Vec<Vec2> = Vec::with_capacity(pts.len());
    for &p in pts.iter().rev() {
        while upper.len() >= 2 {
            let a = upper[upper.len() - 2];
            let b = upper[upper.len() - 1];
            if cross2([b[0] - a[0], b[1] - a[1]], [p[0] - a[0], p[1] - a[1]]) <= 1e-11 {
                upper.pop();
            } else {
                break;
            }
        }
        upper.push(p);
    }

    lower.pop();
    upper.pop();
    lower.extend(upper);
    lower
}

/// Builds a clean CCW outer bounding polygon that strictly encloses the convex hull of `points`
/// (with optional `outward_pad_mm >= 0`), preserving long straight edges exactly while sampling
/// curved corners by supporting tangent half-planes so no chord ever cuts inward.
pub(crate) fn conservative_outer_polygon_from_points(
    points: &[Vec2],
    outward_pad_mm: f64,
    min_long_edge_mm: f64,
    curve_angle_step_rad: f64,
) -> Result<Polygon2D, CamError> {
    let hull = convex_hull_2d(points);
    if hull.len() < 3 {
        return Err(CamError::invalid_input(
            "conservative_outer_polygon_from_points",
            "fewer than 3 non-collinear points for outer silhouette",
        ));
    }

    let pad = outward_pad_mm.max(0.0);
    let n = hull.len();
    let mut edges: Vec<(Vec2, Vec2, f64, f64)> = Vec::with_capacity(n);
    for i in 0..n {
        let a = hull[i];
        let b = hull[(i + 1) % n];
        let len = dist2(a, b);
        if let Some(dir) = normalize2([b[0] - a[0], b[1] - a[1]]) {
            let nrm = [dir[1], -dir[0]]; // Outward normal for CCW polygon.
            let p_shifted = [a[0] + pad * nrm[0], a[1] + pad * nrm[1]];
            let ang = dir[1].atan2(dir[0]);
            edges.push((p_shifted, dir, len, ang));
        }
    }
    if edges.len() < 3 {
        return Err(CamError::invalid_input(
            "conservative_outer_polygon_from_points",
            "degenerate convex hull edges",
        ));
    }

    // Keep every straight edge >= min_long_edge_mm, plus one supporting edge per
    // curve_angle_step_rad turn along curved runs (keeping turn < 60 deg between adjacent lines).
    let step_rad = curve_angle_step_rad.clamp(0.08, 0.6);
    let mut kept: Vec<(Vec2, Vec2)> = Vec::new();
    let mut last_dir: Option<Vec2> = None;

    for &(pt, dir, len, _) in &edges {
        let keep_edge = if len >= min_long_edge_mm {
            true
        } else if let Some(prev_d) = last_dir {
            let turn = cross2(prev_d, dir).atan2(dot2(prev_d, dir)).abs();
            turn >= step_rad
        } else {
            true
        };
        if keep_edge {
            // Avoid keeping nearly-parallel duplicate tangent lines.
            if let Some(prev_d) = last_dir
                && cross2(prev_d, dir).abs() <= 1e-4
                && dot2(prev_d, dir) > 0.0
            {
                continue;
            }
            kept.push((pt, dir));
            last_dir = Some(dir);
        }
    }

    // Ensure wrap-around doesn't duplicate the first direction.
    while kept.len() > 3 {
        let first_d = kept[0].1;
        let last_d = kept[kept.len() - 1].1;
        if cross2(last_d, first_d).abs() <= 1e-4 && dot2(last_d, first_d) > 0.0 {
            kept.pop();
        } else {
            break;
        }
    }

    // Verify no adjacent kept edges have an obtuse turn >= 120 deg (which would make half-plane
    // intersection shoot far away); if so, fall back to all non-parallel hull edges.
    let mut turn_ok = kept.len() >= 3;
    if turn_ok {
        for i in 0..kept.len() {
            let d0 = kept[i].1;
            let d1 = kept[(i + 1) % kept.len()].1;
            let turn = cross2(d0, d1).atan2(dot2(d0, d1));
            if turn <= 1e-5 || turn > 2.2 {
                turn_ok = false;
                break;
            }
        }
    }
    if !turn_ok {
        kept = edges.iter().map(|&(p, d, _, _)| (p, d)).collect();
    }

    let m = kept.len();
    let mut verts: Vec<Vec2> = Vec::with_capacity(m);
    for i in 0..m {
        let (p0, d0) = kept[i];
        let (p1, d1) = kept[(i + 1) % m];
        if let Some(inter) = line_intersection(p0, d0, p1, d1)
            && verts.last().is_none_or(|last| dist2(*last, inter) > 1e-6)
        {
            verts.push(inter);
        }
    }
    if verts.len() >= 2 && dist2(*verts.first().unwrap(), *verts.last().unwrap()) <= 1e-6 {
        verts.pop();
    }

    let simplified = simplify_collinear_closed(&verts);
    Polygon2D::new(simplified)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn polygon_normalizes_to_ccw_and_rejects_self_intersection() {
        // CW square -> normalized to CCW
        let sq = Polygon2D::new(vec![[0.0, 0.0], [0.0, 10.0], [10.0, 10.0], [10.0, 0.0]])
            .expect("valid square");
        assert!(sq.signed_area() > 0.0);
        assert!((sq.signed_area() - 100.0).abs() < 1e-9);

        // Bowtie self-intersection -> rejected
        let bowtie = Polygon2D::new(vec![[0.0, 0.0], [10.0, 10.0], [10.0, 0.0], [0.0, 10.0]]);
        assert!(matches!(bowtie, Err(CamError::InvalidInput { .. })));
    }

    #[test]
    fn offset_collapse_and_split_and_acute_bevel() {
        let rect = Polygon2D::rect(0.0, 0.0, 10.0, 4.0).unwrap();
        assert!(rect.offset(-2.5).unwrap().is_empty());

        let inset = rect.offset(-1.0).unwrap();
        assert_eq!(inset.len(), 1);
        assert!((inset[0].signed_area() - 16.0).abs() < 1e-6);

        // Dumbbell polygon: two 10x10 lobes connected by a 2mm wide bridge -> -2mm splits into 2 loops!
        let dumbbell = Polygon2D::new(vec![
            [0.0, 0.0],
            [10.0, 0.0],
            [10.0, 4.0],
            [16.0, 4.0],
            [16.0, 0.0],
            [26.0, 0.0],
            [26.0, 10.0],
            [16.0, 10.0],
            [16.0, 6.0],
            [10.0, 6.0],
            [10.0, 10.0],
            [0.0, 10.0],
        ])
        .unwrap();
        let split = dumbbell.offset(-2.0).unwrap();
        assert_eq!(split.len(), 2);

        // Acute triangle outward offset: miter bevel limit keeps bounds bounded
        let wedge = Polygon2D::new(vec![[0.0, 0.0], [20.0, 1.0], [0.0, 2.0]]).unwrap();
        let out = wedge.offset(2.0).unwrap();
        assert_eq!(out.len(), 1);
        let (_, max_b) = out[0].bounds();
        assert!(max_b[0] < 25.0);
    }

    #[test]
    fn conservative_outer_polygon_encloses_circle_and_preserves_box() {
        // Pure rectangle -> exact 4 vertices
        let rect_pts = vec![
            [0.0, 0.0],
            [80.0, 0.0],
            [80.0, 60.0],
            [0.0, 60.0],
            [40.0, 30.0],
        ];
        let poly_rect = conservative_outer_polygon_from_points(&rect_pts, 0.0, 1.0, 0.2).unwrap();
        assert_eq!(poly_rect.vertices.len(), 4);
        assert!((poly_rect.signed_area() - 4800.0).abs() < 1e-6);

        // Dense circle of radius 18 -> clean polygon strictly enclosing every circle point
        let mut circle_pts = Vec::new();
        for k in 0..180 {
            let a = std::f64::consts::TAU * (k as f64) / 180.0;
            circle_pts.push([40.0 + 18.0 * a.cos(), 30.0 + 18.0 * a.sin()]);
        }
        let poly_circ =
            conservative_outer_polygon_from_points(&circle_pts, 0.02, 1.0, 0.25).unwrap();
        assert!(poly_circ.vertices.len() <= 40);
        for &pt in &circle_pts {
            assert!(poly_circ.contains_point(pt), "missing point {pt:?}");
        }
    }
}
