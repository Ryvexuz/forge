use vector2d::flatten::{arc_to_cubics, flatten};
use vector2d::geom::{Matrix, Point};
use vector2d::path::Path;

fn point_to_segment_dist(p: Point, a: Point, b: Point) -> f32 {
    let vx = b.x - a.x;
    let vy = b.y - a.y;
    let len_sq = vx * vx + vy * vy;
    if len_sq <= 1e-18 {
        return p.distance(a);
    }
    let t = (((p.x - a.x) * vx + (p.y - a.y) * vy) / len_sq).clamp(0.0, 1.0);
    let proj = Point::new(a.x + t * vx, a.y + t * vy);
    p.distance(proj)
}

fn point_to_polyline_dist(p: Point, pts: &[Point]) -> f32 {
    let mut best = f32::INFINITY;
    for w in pts.windows(2) {
        best = best.min(point_to_segment_dist(p, w[0], w[1]));
    }
    best
}

fn eval_quad(p0: Point, p1: Point, p2: Point, t: f32) -> Point {
    let u = 1.0 - t;
    Point::new(
        u * u * p0.x + 2.0 * u * t * p1.x + t * t * p2.x,
        u * u * p0.y + 2.0 * u * t * p1.y + t * t * p2.y,
    )
}

fn eval_cubic(p0: Point, p1: Point, p2: Point, p3: Point, t: f32) -> Point {
    let u = 1.0 - t;
    let u2 = u * u;
    let t2 = t * t;
    Point::new(
        u2 * u * p0.x + 3.0 * u2 * t * p1.x + 3.0 * u * t2 * p2.x + t2 * t * p3.x,
        u2 * u * p0.y + 3.0 * u2 * t * p1.y + 3.0 * u * t2 * p2.y + t2 * t * p3.y,
    )
}

#[test]
fn flatten_error_within_tolerance() {
    for &tol in &[0.25_f32, 0.05, 0.01] {
        // Quadratic Bezier
        let qp0 = Point::new(10.0, 20.0);
        let qp1 = Point::new(90.0, 180.0);
        let qp2 = Point::new(200.0, 30.0);
        let mut qpath = Path::new();
        qpath.move_to(qp0.x, qp0.y);
        qpath.quad_to(qp1.x, qp1.y, qp2.x, qp2.y);
        let qpolys = flatten(&qpath, Matrix::IDENTITY, tol).unwrap();
        assert_eq!(qpolys.len(), 1);
        for i in 0..=1000 {
            let t = (i as f32) / 1000.0;
            let pt = eval_quad(qp0, qp1, qp2, t);
            let d = point_to_polyline_dist(pt, &qpolys[0].points);
            assert!(
                d <= tol + 1e-4,
                "quad error {d} exceeded tolerance {tol} at t={t}"
            );
        }

        // Cubic Bezier
        let cp0 = Point::new(5.0, 50.0);
        let cp1 = Point::new(40.0, 220.0);
        let cp2 = Point::new(180.0, -40.0);
        let cp3 = Point::new(240.0, 120.0);
        let mut cpath = Path::new();
        cpath.move_to(cp0.x, cp0.y);
        cpath.cubic_to(cp1.x, cp1.y, cp2.x, cp2.y, cp3.x, cp3.y);
        let cpolys = flatten(&cpath, Matrix::IDENTITY, tol).unwrap();
        assert_eq!(cpolys.len(), 1);
        for i in 0..=1000 {
            let t = (i as f32) / 1000.0;
            let pt = eval_cubic(cp0, cp1, cp2, cp3, t);
            let d = point_to_polyline_dist(pt, &cpolys[0].points);
            assert!(
                d <= tol + 1e-4,
                "cubic error {d} exceeded tolerance {tol} at t={t}"
            );
        }

        // Elliptical arc (circular quarter/half arc checked against circle radius 60 around (100,100))
        let start = Point::new(40.0, 100.0);
        let end = Point::new(160.0, 100.0);
        let mut apath = Path::new();
        apath.move_to(start.x, start.y);
        apath.arc_to(60.0, 60.0, 0.0, false, true, end.x, end.y);
        let apolys = flatten(&apath, Matrix::IDENTITY, tol).unwrap();
        assert_eq!(apolys.len(), 1);
        let cubics = arc_to_cubics(start, 60.0, 60.0, 0.0, false, true, end);
        let mut prev = start;
        for [c1, c2, ce] in cubics {
            for i in 0..=1000 {
                let t = (i as f32) / 1000.0;
                let pt = eval_cubic(prev, c1, c2, ce, t);
                let d = point_to_polyline_dist(pt, &apolys[0].points);
                assert!(
                    d <= tol + 1e-4,
                    "arc error {d} exceeded tolerance {tol} at t={t}"
                );
            }
            prev = ce;
        }
    }

    // Empty path and degenerate all-equal curve produce no error or panic.
    assert!(flatten(&Path::new(), Matrix::IDENTITY, 0.25).unwrap().is_empty());
    let mut deg = Path::new();
    deg.move_to(5.0, 5.0);
    deg.cubic_to(5.0, 5.0, 5.0, 5.0, 5.0, 5.0);
    assert_eq!(flatten(&deg, Matrix::IDENTITY, 0.01).unwrap().len(), 1);
}

#[test]
fn flatten_rejects_nan_and_huge() {
    let mut p_nan = Path::new();
    p_nan.move_to(f32::NAN, 0.0);
    assert!(flatten(&p_nan, Matrix::IDENTITY, 0.25).is_err());

    let mut p_inf = Path::new();
    p_inf.move_to(0.0, f32::INFINITY);
    assert!(flatten(&p_inf, Matrix::IDENTITY, 0.25).is_err());

    let mut p_huge = Path::new();
    p_huge.move_to(2.0e9, 0.0);
    assert!(flatten(&p_huge, Matrix::IDENTITY, 0.25).is_err());

    let p_ok = Path::new();
    assert!(flatten(&p_ok, Matrix::IDENTITY, 0.0).is_err());
    assert!(flatten(&p_ok, Matrix::IDENTITY, f32::NAN).is_err());
    assert!(flatten(&p_ok, Matrix::translate(f32::INFINITY, 0.0), 0.25).is_err());
}
