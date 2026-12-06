//! Adaptive curve flattening for quadratic Beziers, cubic Beziers, and SVG elliptical arcs.
//!
//! Elliptical arcs are converted to center parameterization following W3C SVG 1.1
//! Appendix F.6.5/F.6.6 and approximated with cubic Beziers spanning at most 90 degrees
//! per segment (`k = 4/3 * tan(delta / 4)`).
//! Quadratic and cubic Beziers are subdivided recursively using de Casteljau's algorithm
//! until the control-polygon flatness bound guarantees distance <= `tolerance`.

use crate::geom::{Matrix, Point, Polyline};
use crate::path::{MAX_COORD, Path, PathCmd, PathError};

const MAX_SUBDIV_DEPTH: u32 = 16;

fn check_point(p: Point) -> Result<(), PathError> {
    if !p.is_finite() {
        return Err(PathError::NonFiniteCoordinate);
    }
    if p.x.abs() > MAX_COORD || p.y.abs() > MAX_COORD {
        return Err(PathError::CoordinateOutOfRange);
    }
    Ok(())
}

fn dist_point_to_segment(p: Point, a: Point, b: Point) -> f32 {
    let vx = b.x - a.x;
    let vy = b.y - a.y;
    let len_sq = vx * vx + vy * vy;
    if len_sq <= 1e-18 {
        return p.distance(a);
    }
    let cross = (p.x - a.x) * vy - (p.y - a.y) * vx;
    cross.abs() / len_sq.sqrt()
}

/// Flatness bound for a quadratic Bezier: `max_{t in [0,1]} d(B(t), line(p0, p2)) <= 0.5 * d(p1, line(p0, p2))`.
fn flatten_quad_rec(
    p0: Point,
    p1: Point,
    p2: Point,
    tol: f32,
    depth: u32,
    out: &mut Vec<Point>,
) {
    let d = dist_point_to_segment(p1, p0, p2);
    // Also check midpoint chord deviation against p0-p2 in case p1 projects far outside [p0, p2].
    let mid = Point::new(
        0.25 * p0.x + 0.5 * p1.x + 0.25 * p2.x,
        0.25 * p0.y + 0.5 * p1.y + 0.25 * p2.y,
    );
    let chord_mid = Point::new(0.5 * (p0.x + p2.x), 0.5 * (p0.y + p2.y));
    let err = (0.5 * d).max(mid.distance(chord_mid));

    if (err <= tol && d * 0.5 <= tol) || depth >= MAX_SUBDIV_DEPTH {
        out.push(p2);
        return;
    }

    let q0 = Point::new(0.5 * (p0.x + p1.x), 0.5 * (p0.y + p1.y));
    let q1 = Point::new(0.5 * (p1.x + p2.x), 0.5 * (p1.y + p2.y));
    let m = Point::new(0.5 * (q0.x + q1.x), 0.5 * (q0.y + q1.y));
    flatten_quad_rec(p0, q0, m, tol, depth + 1, out);
    flatten_quad_rec(m, q1, p2, tol, depth + 1, out);
}

/// Flatness bound for a cubic Bezier: Wang's / Hain's bound via control-point distance to chord.
fn flatten_cubic_rec(
    p0: Point,
    p1: Point,
    p2: Point,
    p3: Point,
    tol: f32,
    depth: u32,
    out: &mut Vec<Point>,
) {
    // Deviation of B(t) from the linear interpolation L(t) = (1-t)p0 + t*p3:
    // ||B(t) - L(t)|| <= (3/4) * max(||p1 - (2p0+p3)/3||, ||p2 - (p0+2p3)/3||)
    let e1x = p1.x - (2.0 * p0.x + p3.x) / 3.0;
    let e1y = p1.y - (2.0 * p0.y + p3.y) / 3.0;
    let e2x = p2.x - (p0.x + 2.0 * p3.x) / 3.0;
    let e2y = p2.y - (p0.y + 2.0 * p3.y) / 3.0;
    let err1 = (e1x * e1x + e1y * e1y).sqrt();
    let err2 = (e2x * e2x + e2y * e2y).sqrt();
    let param_err = 0.75 * err1.max(err2);

    let d1 = dist_point_to_segment(p1, p0, p3);
    let d2 = dist_point_to_segment(p2, p0, p3);
    let geom_err = 0.75 * d1.max(d2);

    if param_err.min(geom_err) <= tol && geom_err <= tol || depth >= MAX_SUBDIV_DEPTH {
        out.push(p3);
        return;
    }

    let p01 = Point::new(0.5 * (p0.x + p1.x), 0.5 * (p0.y + p1.y));
    let p12 = Point::new(0.5 * (p1.x + p2.x), 0.5 * (p1.y + p2.y));
    let p23 = Point::new(0.5 * (p2.x + p3.x), 0.5 * (p2.y + p3.y));
    let p012 = Point::new(0.5 * (p01.x + p12.x), 0.5 * (p01.y + p12.y));
    let p123 = Point::new(0.5 * (p12.x + p23.x), 0.5 * (p12.y + p23.y));
    let p0123 = Point::new(0.5 * (p012.x + p123.x), 0.5 * (p012.y + p123.y));

    flatten_cubic_rec(p0, p01, p012, p0123, tol, depth + 1, out);
    flatten_cubic_rec(p0123, p123, p23, p3, tol, depth + 1, out);
}

/// Converts an SVG elliptical arc in user space into cubic Bezier segments in user space.
#[allow(clippy::too_many_arguments)]
pub fn arc_to_cubics(
    start: Point,
    rx_in: f32,
    ry_in: f32,
    x_axis_rotation_deg: f32,
    large_arc: bool,
    sweep: bool,
    end: Point,
) -> Vec<[Point; 3]> {
    let dx = (start.x as f64 - end.x as f64) * 0.5;
    let dy = (start.y as f64 - end.y as f64) * 0.5;
    if dx.abs() <= 1e-12 && dy.abs() <= 1e-12 {
        return Vec::new();
    }
    let mut rx = (rx_in as f64).abs();
    let mut ry = (ry_in as f64).abs();
    if rx <= 1e-12 || ry <= 1e-12 {
        // SVG F.6.2: zero radius treats arc as straight line segment.
        return vec![[start, end, end]];
    }

    let phi = (x_axis_rotation_deg as f64).to_radians();
    let (sin_phi, cos_phi) = phi.sin_cos();

    let x1p = cos_phi * dx + sin_phi * dy;
    let y1p = -sin_phi * dx + cos_phi * dy;

    let rx_sq = rx * rx;
    let ry_sq = ry * ry;
    let x1p_sq = x1p * x1p;
    let y1p_sq = y1p * y1p;

    let lambda = x1p_sq / rx_sq + y1p_sq / ry_sq;
    if lambda > 1.0 {
        let s = lambda.sqrt();
        rx *= s;
        ry *= s;
    }

    let rx_sq = rx * rx;
    let ry_sq = ry * ry;
    let num = (rx_sq * ry_sq - rx_sq * y1p_sq - ry_sq * x1p_sq).max(0.0);
    let den = rx_sq * y1p_sq + ry_sq * x1p_sq;
    let factor = if den <= 1e-18 {
        0.0
    } else {
        (num / den).sqrt() * if large_arc == sweep { -1.0 } else { 1.0 }
    };

    let cxp = factor * (rx * y1p) / ry;
    let cyp = factor * -(ry * x1p) / rx;

    let cx = cos_phi * cxp - sin_phi * cyp + 0.5 * (start.x as f64 + end.x as f64);
    let cy = sin_phi * cxp + cos_phi * cyp + 0.5 * (start.y as f64 + end.y as f64);

    let angle = |ux: f64, uy: f64, vx: f64, vy: f64| -> f64 {
        let dot = ux * vx + uy * vy;
        let len = ((ux * ux + uy * uy) * (vx * vx + vy * vy)).sqrt();
        let cos_a = if len <= 1e-18 {
            1.0
        } else {
            (dot / len).clamp(-1.0, 1.0)
        };
        let mut a = cos_a.acos();
        if ux * vy - uy * vx < 0.0 {
            a = -a;
        }
        a
    };

    let ux = (x1p - cxp) / rx;
    let uy = (y1p - cyp) / ry;
    let vx = (-x1p - cxp) / rx;
    let vy = (-y1p - cyp) / ry;

    let theta1 = angle(1.0, 0.0, ux, uy);
    let mut dtheta = angle(ux, uy, vx, vy);
    if !sweep && dtheta > 0.0 {
        dtheta -= std::f64::consts::TAU;
    } else if sweep && dtheta < 0.0 {
        dtheta += std::f64::consts::TAU;
    }

    let segments = ((dtheta.abs() / std::f64::consts::FRAC_PI_2).ceil() as usize).max(1);
    let delta = dtheta / (segments as f64);
    let alpha = (4.0 / 3.0) * (delta * 0.25).tan();

    let mut out = Vec::with_capacity(segments);
    for i in 0..segments {
        let t1 = theta1 + (i as f64) * delta;
        let t2 = if i + 1 == segments {
            theta1 + dtheta
        } else {
            t1 + delta
        };
        let (s1, c1) = t1.sin_cos();
        let (s2, c2) = t2.sin_cos();

        let p1x = c1 - alpha * s1;
        let p1y = s1 + alpha * c1;
        let p2x = c2 + alpha * s2;
        let p2y = s2 - alpha * c2;

        let map_pt = |px: f64, py: f64| -> Point {
            let ex = rx * px;
            let ey = ry * py;
            Point::new(
                (cos_phi * ex - sin_phi * ey + cx) as f32,
                (sin_phi * ex + cos_phi * ey + cy) as f32,
            )
        };

        let cp1 = map_pt(p1x, p1y);
        let cp2 = map_pt(p2x, p2y);
        let ep = if i + 1 == segments {
            end
        } else {
            map_pt(c2, s2)
        };
        out.push([cp1, cp2, ep]);
    }
    out
}

/// Flattens `path` transformed by `matrix` into polylines within `tolerance` (in destination pixels).
pub fn flatten(path: &Path, matrix: Matrix, tolerance: f32) -> Result<Vec<Polyline>, PathError> {
    if !tolerance.is_finite() || tolerance <= 0.0 {
        return Err(PathError::InvalidTolerance);
    }
    if !matrix.is_finite() {
        return Err(PathError::InvalidMatrix);
    }
    path.validate()?;

    let mut polylines = Vec::new();
    let mut current_pts: Vec<Point> = Vec::new();
    let mut current_user = Point::new(0.0, 0.0);
    let mut start_user = Point::new(0.0, 0.0);
    let mut has_subpath = false;

    for &cmd in &path.cmds {
        match cmd {
            PathCmd::MoveTo { x, y } => {
                if !current_pts.is_empty() {
                    polylines.push(Polyline::new(std::mem::take(&mut current_pts), false));
                }
                let p_user = Point::new(x, y);
                let p_dev = matrix.apply(p_user);
                check_point(p_dev)?;
                current_user = p_user;
                start_user = p_user;
                has_subpath = true;
                current_pts.push(p_dev);
            }
            PathCmd::LineTo { x, y } => {
                if !has_subpath {
                    let p_dev = matrix.apply(current_user);
                    check_point(p_dev)?;
                    start_user = current_user;
                    has_subpath = true;
                    current_pts.push(p_dev);
                }
                let p_user = Point::new(x, y);
                let p_dev = matrix.apply(p_user);
                check_point(p_dev)?;
                current_user = p_user;
                current_pts.push(p_dev);
            }
            PathCmd::QuadTo { cx, cy, x, y } => {
                if !has_subpath {
                    let p_dev = matrix.apply(current_user);
                    check_point(p_dev)?;
                    start_user = current_user;
                    has_subpath = true;
                    current_pts.push(p_dev);
                }
                let p0 = *current_pts.last().expect("subpath started");
                let p1 = matrix.apply(Point::new(cx, cy));
                let p2 = matrix.apply(Point::new(x, y));
                check_point(p1)?;
                check_point(p2)?;
                flatten_quad_rec(p0, p1, p2, tolerance, 0, &mut current_pts);
                current_user = Point::new(x, y);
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
                    let p_dev = matrix.apply(current_user);
                    check_point(p_dev)?;
                    start_user = current_user;
                    has_subpath = true;
                    current_pts.push(p_dev);
                }
                let p0 = *current_pts.last().expect("subpath started");
                let p1 = matrix.apply(Point::new(c1x, c1y));
                let p2 = matrix.apply(Point::new(c2x, c2y));
                let p3 = matrix.apply(Point::new(x, y));
                check_point(p1)?;
                check_point(p2)?;
                check_point(p3)?;
                flatten_cubic_rec(p0, p1, p2, p3, tolerance, 0, &mut current_pts);
                current_user = Point::new(x, y);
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
                    let p_dev = matrix.apply(current_user);
                    check_point(p_dev)?;
                    start_user = current_user;
                    has_subpath = true;
                    current_pts.push(p_dev);
                }
                let end_user = Point::new(x, y);
                let cubics = arc_to_cubics(
                    current_user,
                    rx,
                    ry,
                    x_axis_rotation_deg,
                    large_arc,
                    sweep,
                    end_user,
                );
                if cubics.is_empty() {
                    let p_dev = matrix.apply(end_user);
                    check_point(p_dev)?;
                    current_pts.push(p_dev);
                } else {
                    for [uc1, uc2, ue] in cubics {
                        let p0 = *current_pts.last().expect("subpath started");
                        let p1 = matrix.apply(uc1);
                        let p2 = matrix.apply(uc2);
                        let p3 = matrix.apply(ue);
                        check_point(p1)?;
                        check_point(p2)?;
                        check_point(p3)?;
                        flatten_cubic_rec(p0, p1, p2, p3, tolerance, 0, &mut current_pts);
                    }
                }
                current_user = end_user;
            }
            PathCmd::Close => {
                if has_subpath && !current_pts.is_empty() {
                    polylines.push(Polyline::new(std::mem::take(&mut current_pts), true));
                    current_user = start_user;
                    has_subpath = false;
                }
            }
        }
    }

    if !current_pts.is_empty() {
        polylines.push(Polyline::new(current_pts, false));
    }

    Ok(polylines)
}
