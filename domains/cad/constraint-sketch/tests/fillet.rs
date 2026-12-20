use std::f64::consts::{FRAC_PI_2, FRAC_PI_3, FRAC_PI_4, PI};

use constraint_sketch::fillet::{
    Arc, ChamferResult, Corner, FilletError, FilletResult, P2, Seg, chamfer_angle, chamfer_lines,
    fillet_arcs, fillet_line_arc, fillet_lines,
};

const EPS: f64 = 1e-9;

fn p(x: f64, y: f64) -> P2 {
    P2::new(x, y)
}

fn seg(a: P2, b: P2) -> Seg {
    Seg::new(a, b)
}

fn dist(a: P2, b: P2) -> f64 {
    (a.x - b.x).hypot(a.y - b.y)
}

fn close(a: P2, b: P2, tol: f64) -> bool {
    dist(a, b) < tol
}

fn line_dist(s: &Seg, q: P2) -> f64 {
    let dx = s.b.x - s.a.x;
    let dy = s.b.y - s.a.y;
    let len = dx.hypot(dy);
    ((q.x - s.a.x) * dy - (q.y - s.a.y) * dx).abs() / len
}

fn unit_dir(s: &Seg) -> P2 {
    let len = s.length();
    p((s.b.x - s.a.x) / len, (s.b.y - s.a.y) / len)
}

fn cross(a: P2, b: P2) -> f64 {
    a.x * b.y - a.y * b.x
}

/// Unit tangent of an arc (CCW perpendicular) at point `q`.
fn circle_tangent(center: P2, q: P2) -> P2 {
    let r = dist(center, q);
    p(-(q.y - center.y) / r, (q.x - center.x) / r)
}

fn as_seg(c: &Corner) -> Seg {
    match c {
        Corner::Seg(s) => *s,
        Corner::Arc(_) => panic!("expected segment, got {c:?}"),
    }
}

fn as_arc(c: &Corner) -> Arc {
    match c {
        Corner::Arc(a) => *a,
        Corner::Seg(_) => panic!("expected arc, got {c:?}"),
    }
}

/// Checks that the fillet arc runs between the tangent points and is G1
/// tangent to the line through `s` at `tangent`.
fn assert_line_tangent(res: &FilletResult, s: &Seg, tangent: P2) {
    let arc = res.arc;
    assert!(
        (line_dist(s, arc.center) - arc.radius).abs() < EPS,
        "center-line residual {}",
        (line_dist(s, arc.center) - arc.radius).abs()
    );
    assert!(line_dist(s, tangent) < EPS, "tangent point off the line");
    assert!(
        (dist(arc.center, tangent) - arc.radius).abs() < EPS,
        "tangent point off the arc"
    );
    let t = circle_tangent(arc.center, tangent);
    assert!(
        cross(t, unit_dir(s)).abs() < EPS,
        "tangent directions not parallel"
    );
}

fn assert_circle_tangent(res: &FilletResult, other: &Arc, tangent: P2) {
    let arc = res.arc;
    let d = dist(arc.center, other.center);
    let ext = (d - (other.radius + arc.radius)).abs();
    let int = (d - (other.radius - arc.radius).abs()).abs();
    assert!(
        ext.min(int) < EPS,
        "center-circle residual {}",
        ext.min(int)
    );
    assert!(
        (dist(other.center, tangent) - other.radius).abs() < EPS,
        "tangent point off the curve"
    );
    assert!(
        (dist(arc.center, tangent) - arc.radius).abs() < EPS,
        "tangent point off the fillet arc"
    );
    let t1 = circle_tangent(arc.center, tangent);
    let t2 = circle_tangent(other.center, tangent);
    assert!(cross(t1, t2).abs() < EPS, "tangent directions not parallel");
}

fn assert_arc_endpoints(res: &FilletResult) {
    assert!(close(res.arc.start_point(), res.tangent_a, EPS));
    assert!(close(res.arc.end_point(), res.tangent_b, EPS));
}

/// Corner at the origin: `a` runs from (-la, 0) to the origin, `b` leaves
/// the origin at `angle` (CCW from +x) with length `lb`.
fn corner(la: f64, lb: f64, angle: f64) -> (Seg, Seg) {
    (
        seg(p(-la, 0.0), p(0.0, 0.0)),
        seg(p(0.0, 0.0), p(lb * angle.cos(), lb * angle.sin())),
    )
}

#[test]
fn right_angle_corner_r1_gives_quarter_arc() {
    let a = seg(p(-3.0, 0.0), p(0.0, 0.0));
    let b = seg(p(0.0, 0.0), p(0.0, 3.0));
    let res = fillet_lines(a, b, 1.0).unwrap();
    assert!((res.arc.sweep.abs() - FRAC_PI_2).abs() < EPS);
    assert!(close(res.arc.center, p(-1.0, 1.0), EPS));
    assert!((res.arc.radius - 1.0).abs() < EPS);
    assert!(close(res.tangent_a, p(-1.0, 0.0), EPS));
    assert!(close(res.tangent_b, p(0.0, 1.0), EPS));
    assert!((dist(res.tangent_a, p(0.0, 0.0)) - 1.0).abs() < EPS);
    assert!((dist(res.tangent_b, p(0.0, 0.0)) - 1.0).abs() < EPS);
    assert_arc_endpoints(&res);
    assert_line_tangent(&res, &a, res.tangent_a);
    assert_line_tangent(&res, &b, res.tangent_b);
}

#[test]
fn trimmed_segments_end_at_tangent_points_and_keep_order() {
    let a = seg(p(-3.0, 0.0), p(0.0, 0.0));
    let b = seg(p(0.0, 0.0), p(0.0, 3.0));
    let res = fillet_lines(a, b, 1.0).unwrap();
    let ta = as_seg(&res.trim_a);
    let tb = as_seg(&res.trim_b);
    assert_eq!(ta.a, a.a);
    assert_eq!(ta.b, res.tangent_a);
    assert_eq!(tb.a, res.tangent_b);
    assert_eq!(tb.b, b.b);

    // Reversed input orientation is preserved too.
    let ar = seg(a.b, a.a);
    let br = seg(b.b, b.a);
    let res = fillet_lines(ar, br, 1.0).unwrap();
    let ta = as_seg(&res.trim_a);
    let tb = as_seg(&res.trim_b);
    assert_eq!(ta.a, res.tangent_a);
    assert_eq!(ta.b, ar.b);
    assert_eq!(tb.a, br.a);
    assert_eq!(tb.b, res.tangent_b);
    assert!(close(res.tangent_a, p(-1.0, 0.0), EPS));
    assert!(close(res.tangent_b, p(0.0, 1.0), EPS));
}

#[test]
fn sixty_degree_corner() {
    // Interior angle 60° between +x (along `a`) and 60° (along `b`).
    let a = seg(p(4.0, 0.0), p(0.0, 0.0));
    let b = seg(p(0.0, 0.0), p(4.0 * FRAC_PI_3.cos(), 4.0 * FRAC_PI_3.sin()));
    let r = 0.5;
    let res = fillet_lines(a, b, r).unwrap();
    let t = r / (PI / 6.0).tan();
    assert!((dist(res.tangent_a, p(0.0, 0.0)) - t).abs() < EPS);
    assert!((dist(res.tangent_b, p(0.0, 0.0)) - t).abs() < EPS);
    assert!((res.arc.sweep.abs() - (PI - FRAC_PI_3)).abs() < EPS);
    // Center on the bisector at r / sin(θ/2).
    assert!((dist(res.arc.center, p(0.0, 0.0)) - r / (PI / 6.0).sin()).abs() < EPS);
    assert!((res.arc.center.y / res.arc.center.x - (PI / 6.0).tan()).abs() < EPS);
    assert_arc_endpoints(&res);
    assert_line_tangent(&res, &a, res.tangent_a);
    assert_line_tangent(&res, &b, res.tangent_b);
}

#[test]
fn one_hundred_twenty_degree_corner() {
    let theta = 2.0 * FRAC_PI_3;
    let a = seg(p(5.0, 0.0), p(0.0, 0.0));
    let b = seg(p(0.0, 0.0), p(5.0 * theta.cos(), 5.0 * theta.sin()));
    let r = 2.0;
    let res = fillet_lines(a, b, r).unwrap();
    let t = r / (theta / 2.0).tan();
    assert!((dist(res.tangent_a, p(0.0, 0.0)) - t).abs() < EPS);
    assert!((dist(res.tangent_b, p(0.0, 0.0)) - t).abs() < EPS);
    assert!((res.arc.sweep.abs() - FRAC_PI_3).abs() < EPS);
    assert_arc_endpoints(&res);
    assert_line_tangent(&res, &a, res.tangent_a);
    assert_line_tangent(&res, &b, res.tangent_b);
}

#[test]
fn left_and_right_turns_flip_sweep_sign() {
    let a = seg(p(-2.0, 0.0), p(0.0, 0.0));
    let left = seg(p(0.0, 0.0), p(0.0, 2.0));
    let right = seg(p(0.0, 0.0), p(0.0, -2.0));
    let l = fillet_lines(a, left, 0.5).unwrap();
    let r = fillet_lines(a, right, 0.5).unwrap();
    assert!(l.arc.sweep > 0.0, "left turn must sweep CCW");
    assert!(r.arc.sweep < 0.0, "right turn must sweep CW");
    assert!((l.arc.sweep + r.arc.sweep).abs() < EPS);
    assert!(close(l.arc.center, p(-0.5, 0.5), EPS));
    assert!(close(r.arc.center, p(-0.5, -0.5), EPS));
    assert_arc_endpoints(&l);
    assert_arc_endpoints(&r);
}

#[test]
fn max_radius_is_exactly_accepted() {
    let (a, b) = corner(2.0, 3.0, FRAC_PI_3);
    let max = match fillet_lines(a, b, 100.0) {
        Err(FilletError::RadiusTooLarge { max }) => max,
        other => panic!("expected RadiusTooLarge, got {other:?}"),
    };
    let theta = PI - FRAC_PI_3;
    assert!((max - 2.0 * (theta / 2.0).tan()).abs() < EPS);
    let res = fillet_lines(a, b, max).unwrap();
    // The shorter segment is consumed completely.
    let ta = as_seg(&res.trim_a);
    assert!(ta.length() < EPS);
    assert!(close(res.tangent_a, a.a, EPS));
    assert_arc_endpoints(&res);
    assert_line_tangent(&res, &a, res.tangent_a);
    assert_line_tangent(&res, &b, res.tangent_b);
}

#[test]
fn max_radius_plus_epsilon_is_rejected_with_max() {
    let (a, b) = corner(3.0, 2.0, FRAC_PI_2);
    let expected = 2.0 * FRAC_PI_4.tan();
    let r = expected * (1.0 + 1e-9);
    match fillet_lines(a, b, r) {
        Err(FilletError::RadiusTooLarge { max }) => assert!((max - expected).abs() < 1e-12),
        other => panic!("expected RadiusTooLarge, got {other:?}"),
    }
}

#[test]
fn parallel_segments_are_rejected() {
    // Folding back onto itself: zero interior angle.
    let a = seg(p(2.0, 0.0), p(0.0, 0.0));
    let b = seg(p(0.0, 0.0), p(3.0, 0.0));
    assert_eq!(fillet_lines(a, b, 0.5), Err(FilletError::Parallel));
    assert_eq!(chamfer_lines(a, b, 0.5, 0.5), Err(FilletError::Parallel));
}

#[test]
fn collinear_segments_are_rejected() {
    let a = seg(p(-2.0, 0.0), p(0.0, 0.0));
    let b = seg(p(0.0, 0.0), p(3.0, 0.0));
    assert_eq!(fillet_lines(a, b, 0.5), Err(FilletError::Collinear));
    assert_eq!(chamfer_lines(a, b, 0.5, 0.5), Err(FilletError::Collinear));
}

#[test]
fn non_positive_radius_is_rejected() {
    let (a, b) = corner(2.0, 2.0, FRAC_PI_2);
    assert_eq!(fillet_lines(a, b, 0.0), Err(FilletError::NonPositiveRadius));
    assert_eq!(
        fillet_lines(a, b, -1.0),
        Err(FilletError::NonPositiveRadius)
    );
    assert_eq!(fillet_lines(a, b, f64::NAN), Err(FilletError::Degenerate));
    assert_eq!(
        fillet_lines(a, b, f64::INFINITY),
        Err(FilletError::Degenerate)
    );
    let arc = Arc {
        center: p(0.0, 5.0),
        radius: 1.0,
        start_angle: 0.0,
        sweep: PI,
    };
    assert_eq!(
        fillet_line_arc(a, arc, 0.0, p(0.0, 0.0)),
        Err(FilletError::NonPositiveRadius)
    );
    assert_eq!(
        fillet_arcs(arc, arc, -2.0, p(0.0, 0.0)),
        Err(FilletError::NonPositiveRadius)
    );
    assert_eq!(
        chamfer_lines(a, b, 0.0, 1.0),
        Err(FilletError::NonPositiveRadius)
    );
    assert_eq!(
        chamfer_angle(a, b, -1.0, 0.5),
        Err(FilletError::NonPositiveRadius)
    );
}

#[test]
fn segments_without_shared_endpoint_are_rejected() {
    let a = seg(p(-2.0, 0.0), p(0.0, 0.0));
    let b = seg(p(0.0, 1e-6), p(0.0, 2.0));
    assert_eq!(fillet_lines(a, b, 0.5), Err(FilletError::NotShared));
    assert_eq!(chamfer_lines(a, b, 0.5, 0.5), Err(FilletError::NotShared));
    // Within the 1e-9 tolerance counts as shared.
    let b = seg(p(0.0, 5e-10), p(0.0, 2.0));
    assert!(fillet_lines(a, b, 0.5).is_ok());
}

#[test]
fn invalid_inputs_fail_closed() {
    let good = seg(p(-2.0, 0.0), p(0.0, 0.0));
    let nan = seg(p(0.0, 0.0), p(f64::NAN, 1.0));
    let inf = seg(p(0.0, 0.0), p(f64::INFINITY, 1.0));
    let zero = seg(p(0.0, 0.0), p(0.0, 0.0));
    for bad in [nan, inf, zero] {
        assert_eq!(fillet_lines(good, bad, 0.5), Err(FilletError::Degenerate));
        assert_eq!(
            chamfer_lines(good, bad, 0.5, 0.5),
            Err(FilletError::Degenerate)
        );
    }
    let arc = Arc {
        center: p(0.0, 3.0),
        radius: 1.0,
        start_angle: PI,
        sweep: PI,
    };
    let bad_arcs = [
        Arc { radius: 0.0, ..arc },
        Arc {
            radius: -1.0,
            ..arc
        },
        Arc { sweep: 0.0, ..arc },
        Arc {
            sweep: f64::NAN,
            ..arc
        },
        Arc {
            center: p(f64::INFINITY, 0.0),
            ..arc
        },
    ];
    for bad in bad_arcs {
        assert_eq!(
            fillet_line_arc(good, bad, 0.5, p(0.0, 0.0)),
            Err(FilletError::Degenerate)
        );
        assert_eq!(
            fillet_arcs(arc, bad, 0.5, p(0.0, 0.0)),
            Err(FilletError::Degenerate)
        );
    }
    assert_eq!(
        fillet_line_arc(good, arc, 0.5, p(f64::NAN, 0.0)),
        Err(FilletError::Degenerate)
    );
    let (a, b) = corner(2.0, 2.0, FRAC_PI_2);
    assert_eq!(
        chamfer_angle(a, b, 1.0, f64::NAN),
        Err(FilletError::Degenerate)
    );
    assert_eq!(chamfer_angle(a, b, 1.0, 0.0), Err(FilletError::Degenerate));
    assert_eq!(chamfer_angle(a, b, 1.0, PI), Err(FilletError::Degenerate));
}

#[test]
fn line_arc_external_tangency() {
    let s = seg(p(-3.0, 0.0), p(3.0, 0.0));
    // Lower half of a circle above the line.
    let arc = Arc {
        center: p(0.0, 1.5),
        radius: 1.0,
        start_angle: PI,
        sweep: PI,
    };
    let r = 0.5;
    let res = fillet_line_arc(s, arc, r, p(2.0, 0.5)).unwrap();
    let x = (1.5f64 * 1.5 - 1.0).sqrt();
    assert!(close(res.arc.center, p(x, 0.5), EPS));
    // External: center distance R + r.
    assert!((dist(res.arc.center, arc.center) - 1.5).abs() < EPS);
    assert!(close(res.tangent_a, p(x, 0.0), EPS));
    assert_arc_endpoints(&res);
    assert_line_tangent(&res, &s, res.tangent_a);
    assert_circle_tangent(&res, &arc, res.tangent_b);

    // The segment keeps its far (right) end and its orientation.
    let ts = as_seg(&res.trim_a);
    assert_eq!(ts.a, res.tangent_a);
    assert_eq!(ts.b, s.b);
    // The arc keeps its sweep sign and now starts at the tangent point.
    let ta = as_arc(&res.trim_b);
    assert!(ta.sweep > 0.0);
    assert!(close(ta.start_point(), res.tangent_b, EPS));
    assert!(close(ta.end_point(), arc.end_point(), EPS));
    assert_eq!(ta.center, arc.center);
    assert_eq!(ta.radius, arc.radius);

    // The mirrored hint picks the mirrored candidate.
    let res = fillet_line_arc(s, arc, r, p(-2.0, 0.5)).unwrap();
    assert!(close(res.arc.center, p(-x, 0.5), EPS));
    assert_line_tangent(&res, &s, res.tangent_a);
    assert_circle_tangent(&res, &arc, res.tangent_b);
    let ts = as_seg(&res.trim_a);
    assert_eq!(ts.a, s.a);
    assert_eq!(ts.b, res.tangent_a);
    let ta = as_arc(&res.trim_b);
    assert!(close(ta.start_point(), arc.start_point(), EPS));
    assert!(close(ta.end_point(), res.tangent_b, EPS));
}

#[test]
fn line_arc_internal_tangency() {
    // The line is a chord of the circle; fillet inside the circle.
    let s = seg(p(0.0, 0.0), p(3.0, 0.0));
    let arc = Arc {
        center: p(0.0, 1.0),
        radius: 2.0,
        start_angle: 200f64.to_radians(),
        sweep: 140f64.to_radians(),
    };
    let r = 0.3;
    let res = fillet_line_arc(s, arc, r, p(1.2, -0.2)).unwrap();
    let x = (1.7f64 * 1.7 - 1.3 * 1.3).sqrt();
    assert!(close(res.arc.center, p(x, -0.3), EPS));
    // Internal: center distance R - r.
    assert!((dist(res.arc.center, arc.center) - 1.7).abs() < EPS);
    assert_arc_endpoints(&res);
    assert_line_tangent(&res, &s, res.tangent_a);
    assert_circle_tangent(&res, &arc, res.tangent_b);
    let ts = as_seg(&res.trim_a);
    let ta = as_arc(&res.trim_b);
    assert!(close(ts.a, s.a, EPS) || close(ts.b, s.b, EPS));
    assert!(ts.a == res.tangent_a || ts.b == res.tangent_a);
    assert!(ta.sweep > 0.0 && ta.sweep < arc.sweep);
    assert!(
        close(ta.start_point(), res.tangent_b, EPS) || close(ta.end_point(), res.tangent_b, EPS)
    );
}

#[test]
fn line_arc_without_reachable_candidate_is_no_solution() {
    let s = seg(p(-1.0, 0.0), p(1.0, 0.0));
    let arc = Arc {
        center: p(0.0, 10.0),
        radius: 1.0,
        start_angle: 0.0,
        sweep: PI,
    };
    assert_eq!(
        fillet_line_arc(s, arc, 0.5, p(0.0, 5.0)),
        Err(FilletError::NoSolution)
    );
}

/// Two overlapping circles forming a lens: `a` is the right part of the
/// left circle, `b` the left part of the right circle.
fn lens() -> (Arc, Arc) {
    (
        Arc {
            center: p(-1.5, 0.0),
            radius: 2.0,
            start_angle: (-80f64).to_radians(),
            sweep: 160f64.to_radians(),
        },
        Arc {
            center: p(1.5, 0.0),
            radius: 2.0,
            start_angle: 100f64.to_radians(),
            sweep: 160f64.to_radians(),
        },
    )
}

#[test]
fn arc_arc_hint_selects_top_or_bottom() {
    let (a, b) = lens();
    let r = 0.3;
    let y = (2.3f64 * 2.3 - 1.5 * 1.5).sqrt();
    let top = fillet_arcs(a, b, r, p(0.0, 1.6)).unwrap();
    let bottom = fillet_arcs(a, b, r, p(0.0, -1.6)).unwrap();
    assert!(close(top.arc.center, p(0.0, y), EPS));
    assert!(close(bottom.arc.center, p(0.0, -y), EPS));
    for res in [&top, &bottom] {
        assert_arc_endpoints(res);
        assert_circle_tangent(res, &a, res.tangent_a);
        assert_circle_tangent(res, &b, res.tangent_b);
        assert!(res.arc.sweep.abs() < PI);
        let ta = as_arc(&res.trim_a);
        let tb = as_arc(&res.trim_b);
        assert!(ta.sweep > 0.0 && tb.sweep > 0.0, "sweep signs preserved");
        assert!(ta.sweep < a.sweep && tb.sweep < b.sweep);
        let on_a = close(ta.start_point(), res.tangent_a, EPS)
            || close(ta.end_point(), res.tangent_a, EPS);
        let on_b = close(tb.start_point(), res.tangent_b, EPS)
            || close(tb.end_point(), res.tangent_b, EPS);
        assert!(on_a && on_b);
    }
    // The external fillets round the notches of the union of both disks,
    // so each arc keeps its outer part beyond the tangent point.
    let ta = as_arc(&top.trim_a);
    assert!(close(ta.start_point(), top.tangent_a, EPS));
    assert!(close(ta.end_point(), a.end_point(), EPS));
    let ta = as_arc(&bottom.trim_a);
    assert!(close(ta.start_point(), a.start_point(), EPS));
    assert!(close(ta.end_point(), bottom.tangent_a, EPS));
}

#[test]
fn arc_arc_inner_candidate() {
    let (a, b) = lens();
    let r = 0.3;
    // Inside the lens: both offset circles at R - r.
    let y = (1.7f64 * 1.7 - 1.5 * 1.5).sqrt();
    let res = fillet_arcs(a, b, r, p(0.0, 0.7)).unwrap();
    assert!(close(res.arc.center, p(0.0, y), EPS));
    assert!((dist(res.arc.center, a.center) - 1.7).abs() < EPS);
    assert!((dist(res.arc.center, b.center) - 1.7).abs() < EPS);
    assert_arc_endpoints(&res);
    assert_circle_tangent(&res, &a, res.tangent_a);
    assert_circle_tangent(&res, &b, res.tangent_b);
}

#[test]
fn chamfer_symmetric() {
    let (a, b) = corner(3.0, 3.0, FRAC_PI_2);
    let ChamferResult {
        seg: c,
        trim_a,
        trim_b,
    } = chamfer_lines(a, b, 1.0, 1.0).unwrap();
    assert!(close(c.a, p(-1.0, 0.0), EPS));
    assert!(close(c.b, p(0.0, 1.0), EPS));
    assert_eq!(trim_a, seg(a.a, c.a));
    assert_eq!(trim_b, seg(c.b, b.b));
    assert!((c.length() - 2f64.sqrt()).abs() < EPS);
}

#[test]
fn chamfer_asymmetric_and_limits() {
    let (a, b) = corner(3.0, 2.0, FRAC_PI_2);
    let res = chamfer_lines(a, b, 2.5, 0.5).unwrap();
    assert!(close(res.seg.a, p(-2.5, 0.0), EPS));
    assert!(close(res.seg.b, p(0.0, 0.5), EPS));
    // Exact lengths are accepted, larger ones report the segment length.
    assert!(chamfer_lines(a, b, 3.0, 2.0).is_ok());
    assert_eq!(
        chamfer_lines(a, b, 3.0 + 1e-9, 1.0),
        Err(FilletError::RadiusTooLarge { max: 3.0 })
    );
    assert_eq!(
        chamfer_lines(a, b, 1.0, 2.0 + 1e-9),
        Err(FilletError::RadiusTooLarge { max: 2.0 })
    );
}

#[test]
fn chamfer_angle_45_degrees() {
    let (a, b) = corner(3.0, 3.0, FRAC_PI_2);
    let res = chamfer_angle(a, b, 1.0, FRAC_PI_4).unwrap();
    let sym = chamfer_lines(a, b, 1.0, 1.0).unwrap();
    assert!(close(res.seg.a, sym.seg.a, EPS));
    assert!(close(res.seg.b, sym.seg.b, EPS));
    assert!(close(res.trim_a.b, sym.trim_a.b, EPS));
    assert!(close(res.trim_b.a, sym.trim_b.a, EPS));
}

#[test]
fn chamfer_angle_general_and_limits() {
    let (a, b) = corner(3.0, 3.0, FRAC_PI_2);
    // 60° at the cut on `a`: second distance is d * tan(60°).
    let res = chamfer_angle(a, b, 1.0, FRAC_PI_3).unwrap();
    assert!(close(res.seg.b, p(0.0, 3f64.sqrt()), EPS));
    // The angle with `a` must leave room for the triangle.
    assert_eq!(
        chamfer_angle(a, b, 1.0, FRAC_PI_2),
        Err(FilletError::NoSolution)
    );
    // Too long on `b`: max is lb / tan(60°).
    let expected = 3.0 / FRAC_PI_3.tan();
    let max = match chamfer_angle(a, b, expected * (1.0 + 1e-9), FRAC_PI_3) {
        Err(FilletError::RadiusTooLarge { max }) => max,
        other => panic!("expected RadiusTooLarge, got {other:?}"),
    };
    assert!((max - expected).abs() < 1e-12);
    // The reported max is accepted exactly and consumes all of `b`.
    let res = chamfer_angle(a, b, max, FRAC_PI_3).unwrap();
    assert!(close(res.seg.b, b.b, EPS));
}

#[test]
fn output_is_deterministic() {
    let (a, b) = lens();
    let r1 = fillet_arcs(a, b, 0.3, p(0.0, 1.6)).unwrap();
    let r2 = fillet_arcs(a, b, 0.3, p(0.0, 1.6)).unwrap();
    assert_eq!(r1, r2);
    let (s, t) = corner(2.0, 3.0, 1.0);
    assert_eq!(fillet_lines(s, t, 0.4), fillet_lines(s, t, 0.4));
}

struct Lcg(u64);

impl Lcg {
    fn next_f64(&mut self) -> f64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }

    fn range(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * self.next_f64()
    }
}

#[test]
fn random_corners_satisfy_tangency() {
    let mut rng = Lcg(0x5eed_f111e7);
    for i in 0..50 {
        let v = p(rng.range(-10.0, 10.0), rng.range(-10.0, 10.0));
        let dir_a = rng.range(0.0, 2.0 * PI);
        let theta = rng.range(15f64.to_radians(), 165f64.to_radians());
        let sign = if rng.next_f64() < 0.5 { 1.0 } else { -1.0 };
        let dir_b = dir_a + sign * theta;
        let la = rng.range(1.0, 5.0);
        let lb = rng.range(1.0, 5.0);
        let far_a = p(v.x + la * dir_a.cos(), v.y + la * dir_a.sin());
        let far_b = p(v.x + lb * dir_b.cos(), v.y + lb * dir_b.sin());
        let a = if i % 2 == 0 {
            seg(far_a, v)
        } else {
            seg(v, far_a)
        };
        let b = if i % 3 == 0 {
            seg(far_b, v)
        } else {
            seg(v, far_b)
        };
        let max = la.min(lb) * (theta / 2.0).tan();
        let r = max * rng.range(0.05, 1.0);
        let res = fillet_lines(a, b, r).unwrap_or_else(|e| panic!("corner {i}: {e}"));
        assert_arc_endpoints(&res);
        assert_line_tangent(&res, &a, res.tangent_a);
        assert_line_tangent(&res, &b, res.tangent_b);
        assert!((res.arc.sweep.abs() - (PI - theta)).abs() < EPS);
        let t = r / (theta / 2.0).tan();
        assert!((dist(res.tangent_a, v) - t).abs() < EPS);
        assert!((dist(res.tangent_b, v) - t).abs() < EPS);
        // Trimmed segments keep the far endpoints in their original slot.
        let ta = as_seg(&res.trim_a);
        let tb = as_seg(&res.trim_b);
        if i % 2 == 0 {
            assert_eq!((ta.a, ta.b), (a.a, res.tangent_a));
        } else {
            assert_eq!((ta.a, ta.b), (res.tangent_a, a.b));
        }
        if i % 3 == 0 {
            assert_eq!((tb.a, tb.b), (b.a, res.tangent_b));
        } else {
            assert_eq!((tb.a, tb.b), (res.tangent_b, b.b));
        }
        // Sweep follows the turn: path a -> v -> b.
        let din = p(-dir_a.cos(), -dir_a.sin());
        let dout = p(dir_b.cos(), dir_b.sin());
        assert_eq!(res.arc.sweep > 0.0, cross(din, dout) > 0.0);
    }
}

// --- HR-G2202 regressions -------------------------------------------------

fn arc_has_endpoint_near(c: &Corner, q: P2, tol: f64) -> bool {
    match c {
        Corner::Arc(a) => close(a.start_point(), q, tol) || close(a.end_point(), q, tol),
        Corner::Seg(_) => false,
    }
}

#[test]
fn small_arc_tangent_just_before_start_trims_to_start() {
    // 1 mm arc in metre units; the fillet touches it a hair before its start.
    let arc = Arc {
        center: p(0.0, 0.0),
        radius: 1e-3,
        start_angle: 0.0,
        sweep: FRAC_PI_2,
    };
    let y = -5e-4 - 5e-10;
    let line = seg(p(0.0, y), p(3e-3, y));
    let res = fillet_line_arc(line, arc, 5e-4, p(1.5e-3, 0.0)).expect("fillet");
    assert!(close(res.tangent_b, arc.start_point(), 1e-9));
    assert!(
        arc_has_endpoint_near(&res.trim_b, res.tangent_b, 1e-9),
        "trimmed arc {:?} must meet tangent point {:?}",
        res.trim_b,
        res.tangent_b
    );
}

#[test]
fn small_negative_arc_tangent_just_before_start_trims_to_start() {
    // Mirror image: negative sweep from angle 0 down to -π/2.
    let arc = Arc {
        center: p(0.0, 0.0),
        radius: 1e-3,
        start_angle: 0.0,
        sweep: -FRAC_PI_2,
    };
    let y = 5e-4 + 5e-10;
    let line = seg(p(0.0, y), p(3e-3, y));
    let res = fillet_line_arc(line, arc, 5e-4, p(1.5e-3, 0.0)).expect("fillet");
    assert!(close(res.tangent_b, arc.start_point(), 1e-9));
    assert!(
        arc_has_endpoint_near(&res.trim_b, res.tangent_b, 1e-9),
        "trimmed arc {:?} must meet tangent point {:?}",
        res.trim_b,
        res.tangent_b
    );
}

#[test]
fn small_arc_tangent_just_past_end_trims_to_end() {
    // Arc from -π/2 to 0; the fillet touches it a hair past its end.
    let arc = Arc {
        center: p(0.0, 0.0),
        radius: 1e-3,
        start_angle: -FRAC_PI_2,
        sweep: FRAC_PI_2,
    };
    let y = 5e-4 + 5e-10;
    let line = seg(p(0.0, y), p(3e-3, y));
    let res = fillet_line_arc(line, arc, 5e-4, p(1.5e-3, 0.0)).expect("fillet");
    assert!(close(res.tangent_b, arc.end_point(), 1e-9));
    assert!(
        arc_has_endpoint_near(&res.trim_b, res.tangent_b, 1e-9),
        "trimmed arc {:?} must meet tangent point {:?}",
        res.trim_b,
        res.tangent_b
    );
}

#[test]
fn tiny_arcs_are_degenerate() {
    let line = seg(p(-1.0, -1.0), p(1.0, -1.0));
    for radius in [1e-10, 1e-12, 1e-300] {
        let arc = Arc {
            center: p(0.0, 0.0),
            radius,
            start_angle: 0.0,
            sweep: FRAC_PI_2,
        };
        assert_eq!(
            fillet_line_arc(line, arc, 0.5, p(0.0, 0.0)).unwrap_err(),
            FilletError::Degenerate
        );
        let other = Arc {
            center: p(3.0, 0.0),
            radius: 1.0,
            start_angle: 0.0,
            sweep: PI,
        };
        assert_eq!(
            fillet_arcs(arc, other, 0.5, p(0.0, 0.0)).unwrap_err(),
            FilletError::Degenerate
        );
    }
}

#[test]
fn small_arc_rejects_tangent_outside_span() {
    // Radius 1e-6: an unbounded tolerance of SHARED_TOL / r would accept
    // points 1e-3 rad outside the arc. The tangent here sits 1e-4 rad before
    // the start, so no fillet exists on the bounded arc.
    let r_arc = 1e-6;
    let arc = Arc {
        center: p(0.0, 0.0),
        radius: r_arc,
        start_angle: 0.0,
        sweep: FRAC_PI_2,
    };
    let phi: f64 = -1e-4;
    let r = 5e-7;
    // Line tangent to the fillet circle centred on the ray at angle `phi`.
    let c = p((r_arc + r) * phi.cos(), (r_arc + r) * phi.sin());
    let y = c.y - r;
    let line = seg(p(-1e-5, y), p(1e-5, y));
    match fillet_line_arc(line, arc, r, c) {
        Err(FilletError::NoSolution) => {}
        Ok(res) => {
            let v = p(res.tangent_b.x, res.tangent_b.y);
            let ang = v.y.atan2(v.x);
            assert!(
                (-1e-6..=FRAC_PI_2 + 1e-6).contains(&ang),
                "tangent angle {ang} outside arc span"
            );
            assert!(arc_has_endpoint_near(&res.trim_b, res.tangent_b, 1e-12));
        }
        Err(e) => panic!("unexpected error {e:?}"),
    }
}

#[test]
fn fillet_lines_overflow_is_degenerate() {
    let a = seg(p(-1e308, 1e308), p(0.0, 1e308));
    let b = seg(p(0.0, 1e308), p(1e308, 1.5e308));
    assert_eq!(
        fillet_lines(a, b, 1.5e308).unwrap_err(),
        FilletError::Degenerate
    );
}

#[test]
fn fillet_lines_short_b_uses_its_own_endpoint() {
    // `b` is 2e-9 long and starts 0.9e-9 from `a`'s end. The true corner is
    // 90°, so the fillet sweep must be π/2 and the trimmed `b` must stay on
    // `b`'s own direction.
    let a = seg(p(1.0, 0.0), p(0.0, 0.0));
    let b = seg(p(0.9e-9, 0.0), p(0.9e-9, 2e-9));
    let res = fillet_lines(a, b, 1e-9).expect("fillet");
    assert!(
        (res.arc.sweep.abs() - FRAC_PI_2).abs() < 1e-9,
        "sweep {}",
        res.arc.sweep
    );
    let d = p(res.tangent_b.x, res.tangent_b.y);
    assert!(
        (d.x - 0.0).abs() < 1e-18,
        "tangent_b {d:?} must follow b's direction from the vertex"
    );
}
