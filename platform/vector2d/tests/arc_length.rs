use std::f64::consts::{FRAC_PI_2, SQRT_2};

use vector2d::arc_length::{
    ArcError, ArcLengthTable, BezierCurve, CubicBez, MAX_SAMPLES, MAX_TOL, MIN_SAMPLES, MIN_TOL,
    Pt, QuadBez, arc_length, arc_length_between,
};

/// Exact closed-form arc length of a quadratic Bezier curve.
///
/// Derived from the analytic antiderivative of `sqrt(A t^2 + B t + C)`.
fn quad_closed_form_exact(q: QuadBez) -> f64 {
    let ax = q.p0.x - 2.0 * q.p1.x + q.p2.x;
    let ay = q.p0.y - 2.0 * q.p1.y + q.p2.y;
    let bx = 2.0 * (q.p1.x - q.p0.x);
    let by = 2.0 * (q.p1.y - q.p0.y);

    let a = 4.0 * (ax * ax + ay * ay);
    let b = 4.0 * (ax * bx + ay * by);
    let c = bx * bx + by * by;

    if a == 0.0 {
        return c.sqrt();
    }

    let sqrt_a = a.sqrt();
    let sqrt_c = c.sqrt();
    let sqrt_abc = (a + b + c).sqrt();
    let num = 2.0 * sqrt_a * sqrt_abc + 2.0 * a + b;
    let den = 2.0 * sqrt_a * sqrt_c + b;
    let linear = (2.0 * a + b) * sqrt_abc - b * sqrt_c;
    let disc = 4.0 * a * c - b * b;
    let log_term = if disc.abs() <= 1e-24 * a * c {
        0.0
    } else {
        disc * (num / den).ln() / (2.0 * sqrt_a)
    };
    (linear + log_term) / (4.0 * a)
}

fn assert_close(actual: f64, expected: f64, tol: f64, label: &str) {
    assert!(
        (actual - expected).abs() <= tol,
        "{label}: actual={actual:.16e}, expected={expected:.16e}, diff={:.3e}, tol={tol:.3e}",
        (actual - expected).abs()
    );
}

#[test]
fn quad_eval_and_derivative_endpoints_and_midpoint() {
    let q = QuadBez::new(Pt::new(0.0, 0.0), Pt::new(1.0, 2.0), Pt::new(4.0, 0.0));
    assert_eq!(q.eval(0.0), q.p0);
    assert_eq!(q.eval(1.0), q.p2);
    assert_eq!(q.eval(0.5), Pt::new(1.5, 1.0));
    assert_eq!(q.derivative(0.0), Pt::new(2.0, 4.0));
    assert_eq!(q.derivative(1.0), Pt::new(6.0, -4.0));
    assert_eq!(q.derivative(0.5), Pt::new(4.0, 0.0));

    // Verify derivative against central finite difference.
    let h = 1e-7;
    let t = 0.37;
    let fd = (q.eval(t + h) - q.eval(t - h)).scale(0.5 / h);
    let d = q.derivative(t);
    assert_close(d.x, fd.x, 1e-8, "quad deriv x");
    assert_close(d.y, fd.y, 1e-8, "quad deriv y");
}

#[test]
fn cubic_eval_and_derivative_endpoints_and_midpoint() {
    let c = CubicBez::new(
        Pt::new(1.0, -1.0),
        Pt::new(2.0, 3.0),
        Pt::new(5.0, -2.0),
        Pt::new(7.0, 4.0),
    );
    assert_eq!(c.eval(0.0), c.p0);
    assert_eq!(c.eval(1.0), c.p3);
    assert_eq!(c.derivative(0.0), Pt::new(3.0, 12.0));
    assert_eq!(c.derivative(1.0), Pt::new(6.0, 18.0));

    let h = 1e-7;
    for t in [0.15, 0.5, 0.82] {
        let fd = (c.eval(t + h) - c.eval(t - h)).scale(0.5 / h);
        let d = c.derivative(t);
        assert_close(d.x, fd.x, 1e-7, "cubic deriv x");
        assert_close(d.y, fd.y, 1e-7, "cubic deriv y");
    }
}

#[test]
fn straight_line_cubic_equals_segment_length() {
    // Uniform linear parameterization.
    let line = CubicBez::new(
        Pt::new(0.0, 0.0),
        Pt::new(1.0, 4.0 / 3.0),
        Pt::new(2.0, 8.0 / 3.0),
        Pt::new(3.0, 4.0),
    );
    assert_close(arc_length(line, 1e-12).unwrap(), 5.0, 1e-12, "uniform line");

    // Non-uniform collinear parameterization along diagonal (still strictly monotone).
    let nonuniform = CubicBez::new(
        Pt::new(-2.0, -1.0),
        Pt::new(-1.8, -0.8),
        Pt::new(0.9, 1.9),
        Pt::new(3.0, 4.0),
    );
    let expected = Pt::new(-2.0, -1.0).distance(Pt::new(3.0, 4.0));
    assert_close(
        arc_length(nonuniform, 1e-12).unwrap(),
        expected,
        1e-11,
        "nonuniform line",
    );
}

#[test]
fn straight_line_quad_equals_segment_length() {
    let line = QuadBez::new(Pt::new(-1.0, 2.0), Pt::new(0.5, 4.0), Pt::new(5.0, 10.0));
    let expected = line.p0.distance(line.p2);
    assert_close(
        arc_length(line, 1e-12).unwrap(),
        expected,
        1e-12,
        "quad line",
    );
}

#[test]
fn quarter_circle_cubic_matches_known_value() {
    let k = (4.0 / 3.0) * (SQRT_2 - 1.0);
    let quarter = CubicBez::new(
        Pt::new(1.0, 0.0),
        Pt::new(1.0, k),
        Pt::new(k, 1.0),
        Pt::new(0.0, 1.0),
    );
    let len = arc_length(quarter, 1e-12).unwrap();
    // Standard cubic approximation deviates from pi/2 by ~2.0e-4 in arc length.
    assert_close(len, FRAC_PI_2, 5e-4, "quarter circle vs pi/2");

    // Cross-check against independent composite midpoint rule with 10,000 steps.
    let n = 10_000usize;
    let dt = 1.0 / n as f64;
    let ref_len: f64 = (0..n)
        .map(|i| quarter.derivative((i as f64 + 0.5) * dt).norm() * dt)
        .sum();
    assert_close(len, ref_len, 1e-8, "quarter circle vs midpoint ref");
}

#[test]
fn quadratic_matches_closed_form_formula_1e10() {
    let cases = [
        QuadBez::new(Pt::new(0.0, 0.0), Pt::new(1.0, 2.0), Pt::new(2.0, 0.0)),
        QuadBez::new(Pt::new(-3.0, 1.0), Pt::new(2.0, 7.5), Pt::new(5.0, -2.0)),
        QuadBez::new(Pt::new(0.0, 0.0), Pt::new(0.1, 10.0), Pt::new(1.0, 0.5)),
        QuadBez::new(
            Pt::new(10.0, -5.0),
            Pt::new(40.0, 25.0),
            Pt::new(80.0, -10.0),
        ),
    ];

    for (i, q) in cases.into_iter().enumerate() {
        let num = arc_length(q, 1e-12).unwrap();
        let exact = quad_closed_form_exact(q);
        assert_close(num, exact, 1e-10, &format!("quad closed form case {i}"));
    }
}

#[test]
fn additivity_cubic_and_quad() {
    let cubic = CubicBez::new(
        Pt::new(0.0, 0.0),
        Pt::new(0.5, 3.0),
        Pt::new(2.5, -2.5),
        Pt::new(4.0, 1.0),
    );
    let quad = QuadBez::new(Pt::new(0.0, 0.0), Pt::new(3.0, 5.0), Pt::new(6.0, 1.0));
    let tol = 1e-10;

    let total_c = arc_length(cubic, tol).unwrap();
    let total_q = arc_length(quad, tol).unwrap();
    for t in [0.1, 0.25, 0.5, 0.73, 0.91] {
        let l1 = arc_length_between(cubic, 0.0, t, tol).unwrap();
        let l2 = arc_length_between(cubic, t, 1.0, tol).unwrap();
        assert_close(l1 + l2, total_c, tol, &format!("cubic additivity t={t}"));

        let q1 = arc_length_between(quad, 0.0, t, tol).unwrap();
        let q2 = arc_length_between(quad, t, 1.0, tol).unwrap();
        assert_close(q1 + q2, total_q, tol, &format!("quad additivity t={t}"));
    }
}

#[test]
fn sub_interval_additivity_chain() {
    let c = CubicBez::new(
        Pt::new(-1.0, 2.0),
        Pt::new(1.0, 5.0),
        Pt::new(3.0, -4.0),
        Pt::new(5.0, 2.0),
    );
    let tol = 1e-10;
    let total = arc_length(c, tol).unwrap();
    let a = arc_length_between(c, 0.0, 0.2, tol).unwrap();
    let b = arc_length_between(c, 0.2, 0.63, tol).unwrap();
    let d = arc_length_between(c, 0.63, 1.0, tol).unwrap();
    assert_close(a + b + d, total, 3.0 * tol, "chain additivity");
}

#[test]
fn arc_length_table_is_monotone() {
    let curves: [CubicBez; 2] = [
        CubicBez::new(
            Pt::new(0.0, 0.0),
            Pt::new(1.0, 4.0),
            Pt::new(3.0, -3.0),
            Pt::new(4.0, 1.0),
        ),
        // Cusp curve.
        CubicBez::new(
            Pt::new(0.0, 0.0),
            Pt::new(1.0, 1.0),
            Pt::new(0.0, 1.0),
            Pt::new(1.0, 0.0),
        ),
    ];

    for (idx, c) in curves.into_iter().enumerate() {
        let table = ArcLengthTable::build(c, 128).unwrap();
        assert_eq!(table.sample_count(), 128);
        assert_eq!(table.params().len(), 128);
        assert_eq!(table.lengths().len(), 128);
        assert_eq!(table.params()[0], 0.0);
        assert_eq!(table.params()[127], 1.0);
        assert_eq!(table.lengths()[0], 0.0);
        assert!(table.total_length() > 0.0);

        for w in table.lengths().windows(2) {
            assert!(
                w[1] >= w[0],
                "curve {idx}: table not monotone: {} < {}",
                w[1],
                w[0]
            );
        }
        for w in table.params().windows(2) {
            assert!(w[1] > w[0], "curve {idx}: params not strictly increasing");
        }
    }
}

#[test]
fn t_at_length_round_trip_cubic() {
    let c = CubicBez::new(
        Pt::new(0.0, 0.0),
        Pt::new(0.2, 2.5),
        Pt::new(2.8, -1.5),
        Pt::new(3.0, 2.0),
    );
    let tol = 1e-10;
    let table = ArcLengthTable::build_with_tol(c, 64, tol).unwrap();
    let total = table.total_length();

    for i in 0..=40 {
        let s = total * (i as f64 / 40.0);
        let t = table.t_at_length(s).unwrap();
        assert!((0.0..=1.0).contains(&t));
        let recovered_s = arc_length_between(c, 0.0, t, tol * 0.25).unwrap();
        assert!(
            (recovered_s - s).abs() < tol,
            "s={s}, t={t}, recovered={recovered_s}, diff={:.3e}",
            (recovered_s - s).abs()
        );
    }
}

#[test]
fn t_at_length_round_trip_quad() {
    let q = QuadBez::new(Pt::new(-1.0, 0.5), Pt::new(1.5, 4.0), Pt::new(4.0, -1.0));
    let tol = 1e-10;
    let table = ArcLengthTable::build_with_tol(q, 32, tol).unwrap();
    let total = table.total_length();

    for i in 0..=25 {
        let s = total * (i as f64 / 25.0);
        let t = table.t_at_length(s).unwrap();
        let recovered_s = arc_length_between(q, 0.0, t, tol * 0.25).unwrap();
        assert!((recovered_s - s).abs() < tol);
    }
}

#[test]
fn t_at_length_minimal_samples_two() {
    let c = CubicBez::new(
        Pt::new(0.0, 0.0),
        Pt::new(1.0, 3.0),
        Pt::new(2.0, -2.0),
        Pt::new(3.0, 1.0),
    );
    let tol = 1e-9;
    let table = ArcLengthTable::build_with_tol(c, MIN_SAMPLES, tol).unwrap();
    let s = 0.37 * table.total_length();
    let t = table.t_at_length(s).unwrap();
    let recovered = arc_length_between(c, 0.0, t, tol * 0.1).unwrap();
    assert!((recovered - s).abs() < tol);
}

#[test]
fn t_at_length_boundaries_and_clamped_variant() {
    let q = QuadBez::new(Pt::new(0.0, 0.0), Pt::new(1.0, 1.0), Pt::new(2.0, 0.0));
    let table = ArcLengthTable::build(q, 32).unwrap();
    let total = table.total_length();

    assert_eq!(table.t_at_length(0.0).unwrap(), 0.0);
    assert_eq!(table.t_at_length(-0.0).unwrap(), 0.0);
    assert_eq!(table.t_at_length(total).unwrap(), 1.0);

    // Strict variant errors on out-of-range and non-finite inputs.
    for bad in [
        -1e-9,
        total + 1e-9,
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
    ] {
        assert!(
            matches!(
                table.t_at_length(bad),
                Err(ArcError::LengthOutOfRange { .. })
            ),
            "expected LengthOutOfRange for s={bad}"
        );
    }

    // Clamped variant clamps cleanly without panicking.
    assert_eq!(table.t_at_length_clamped(-5.0), 0.0);
    assert_eq!(table.t_at_length_clamped(f64::NEG_INFINITY), 0.0);
    assert_eq!(table.t_at_length_clamped(f64::NAN), 0.0);
    assert_eq!(table.t_at_length_clamped(total + 5.0), 1.0);
    assert_eq!(table.t_at_length_clamped(f64::INFINITY), 1.0);
}

#[test]
fn point_at_length_strict_and_clamped() {
    let c = CubicBez::new(
        Pt::new(0.0, 0.0),
        Pt::new(1.0, 2.0),
        Pt::new(3.0, 2.0),
        Pt::new(4.0, 0.0),
    );
    let table = ArcLengthTable::build(c, 64).unwrap();
    let total = table.total_length();

    assert_eq!(table.point_at_length(0.0).unwrap(), c.p0);
    assert_eq!(table.point_at_length(total).unwrap(), c.p3);
    assert!(table.point_at_length(-0.1).is_err());
    assert!(table.point_at_length(total + 0.1).is_err());

    assert_eq!(table.point_at_length_clamped(-10.0), c.p0);
    assert_eq!(table.point_at_length_clamped(total + 10.0), c.p3);
    assert_eq!(table.point_at_length_clamped(f64::NAN), c.p0);

    // Symmetric curve midpoint sits at x = 2.0.
    let mid = table.point_at_length(0.5 * total).unwrap();
    assert_close(mid.x, 2.0, 1e-9, "symmetric midpoint x");
}

#[test]
fn uniform_points_spacing_variance_below_tol() {
    let tol = 1e-9;
    let c = CubicBez::new(
        Pt::new(0.0, 0.0),
        Pt::new(0.1, 4.0),
        Pt::new(3.9, -2.0),
        Pt::new(4.0, 1.0),
    );
    let table = ArcLengthTable::build_with_tol(c, 128, tol).unwrap();
    let n = 21;
    let pts = table.uniform_points(n).unwrap();
    assert_eq!(pts.len(), n);
    assert_eq!(pts[0], c.p0);
    assert_eq!(pts[n - 1], c.p3);

    // Measure exact arc-length spacings between consecutive uniform sample parameters.
    let total = table.total_length();
    let expected_step = total / (n - 1) as f64;
    let params: Vec<f64> = (0..n)
        .map(|i| {
            table
                .t_at_length(total * i as f64 / (n - 1) as f64)
                .unwrap()
        })
        .collect();
    let spacings: Vec<f64> = params
        .windows(2)
        .map(|w| arc_length_between(c, w[0], w[1], tol * 0.1).unwrap())
        .collect();
    let mean = spacings.iter().sum::<f64>() / spacings.len() as f64;
    let variance = spacings
        .iter()
        .map(|s| (s - mean) * (s - mean))
        .sum::<f64>()
        / spacings.len() as f64;
    assert_close(mean, expected_step, tol, "uniform mean spacing");
    assert!(variance < tol, "variance too large: {variance:.3e}");

    // For a straight line, chord lengths themselves are equally spaced.
    let line = CubicBez::new(
        Pt::new(0.0, 0.0),
        Pt::new(2.0, 0.0),
        Pt::new(8.0, 0.0),
        Pt::new(10.0, 0.0),
    );
    let line_table = ArcLengthTable::build_with_tol(line, 64, tol).unwrap();
    let line_pts = line_table.uniform_points(11).unwrap();
    for w in line_pts.windows(2) {
        assert_close(w[0].distance(w[1]), 1.0, tol, "line uniform chord");
    }
}

#[test]
fn uniform_points_edge_cases() {
    let q = QuadBez::new(Pt::new(0.0, 0.0), Pt::new(1.0, 2.0), Pt::new(2.0, 0.0));
    let table = ArcLengthTable::build(q, 16).unwrap();

    assert_eq!(table.uniform_points(0), Err(ArcError::InvalidPointCount(0)));
    assert_eq!(
        table.uniform_points(MAX_SAMPLES + 1),
        Err(ArcError::InvalidPointCount(MAX_SAMPLES + 1))
    );
    assert_eq!(
        table.uniform_points(usize::MAX),
        Err(ArcError::InvalidPointCount(usize::MAX))
    );
    assert_eq!(table.uniform_points(1).unwrap(), vec![q.p0]);
    assert_eq!(table.uniform_points(2).unwrap(), vec![q.p0, q.p2]);

    let degen = CubicBez::new(
        Pt::new(3.0, 4.0),
        Pt::new(3.0, 4.0),
        Pt::new(3.0, 4.0),
        Pt::new(3.0, 4.0),
    );
    let degen_table = ArcLengthTable::build(degen, 8).unwrap();
    assert_eq!(
        degen_table.uniform_points(5).unwrap(),
        vec![Pt::new(3.0, 4.0); 5]
    );
}

#[test]
fn cusp_cubic_arc_length_and_inversion() {
    // Classic cubic Bezier with an exact cusp at t = 0.5 where B'(0.5) = (0, 0).
    let cusp = CubicBez::new(
        Pt::new(0.0, 0.0),
        Pt::new(1.0, 1.0),
        Pt::new(0.0, 1.0),
        Pt::new(1.0, 0.0),
    );
    assert_eq!(cusp.derivative(0.5), Pt::new(0.0, 0.0));

    let tol = 1e-10;
    let total = arc_length(cusp, tol).unwrap();
    let left = arc_length_between(cusp, 0.0, 0.5, tol).unwrap();
    let right = arc_length_between(cusp, 0.5, 1.0, tol).unwrap();
    assert_close(left, right, tol, "cusp symmetry");
    assert_close(left + right, total, tol, "cusp additivity");

    let table = ArcLengthTable::build_with_tol(cusp, 64, tol).unwrap();
    // Exact cusp midpoint and points immediately adjacent to the cusp.
    for frac in [0.5, 0.49999, 0.50001] {
        let s = frac * table.total_length();
        let t = table.t_at_length(s).unwrap();
        let recovered = arc_length_between(cusp, 0.0, t, tol * 0.25).unwrap();
        assert!(
            (recovered - s).abs() < tol,
            "cusp frac={frac}: err={:.3e}",
            (recovered - s).abs()
        );
    }
    let t_mid = table.t_at_length(0.5 * table.total_length()).unwrap();
    assert_close(t_mid, 0.5, 1e-4, "cusp t_mid");
}

#[test]
fn coincident_control_points_cubic_and_folding_quad() {
    // Coincident endpoints create B'(0) = 0 and B'(1) = 0.
    let c = CubicBez::new(
        Pt::new(0.0, 0.0),
        Pt::new(0.0, 0.0),
        Pt::new(1.0, 1.0),
        Pt::new(1.0, 1.0),
    );
    let expected = SQRT_2;
    assert_close(
        arc_length(c, 1e-11).unwrap(),
        expected,
        1e-10,
        "coincident cubic",
    );

    let table = ArcLengthTable::build_with_tol(c, 32, 1e-10).unwrap();
    let t = table.t_at_length(0.5 * table.total_length()).unwrap();
    assert_close(t, 0.5, 1e-7, "coincident cubic midpoint");

    // Collinear folding quadratic: goes from (0,0) to (0.5,0) and back to (0,0).
    let fold = QuadBez::new(Pt::new(0.0, 0.0), Pt::new(1.0, 0.0), Pt::new(0.0, 0.0));
    assert_close(
        arc_length(fold, 1e-10).unwrap(),
        1.0,
        1e-9,
        "folding quad length",
    );
}

#[test]
fn degenerate_point_curve_length_zero_and_t_zero() {
    let p = Pt::new(7.5, -3.25);
    let q = QuadBez::new(p, p, p);
    let c = CubicBez::new(p, p, p, p);

    assert_eq!(arc_length(q, 1e-10).unwrap(), 0.0);
    assert_eq!(arc_length(c, 1e-10).unwrap(), 0.0);
    assert_eq!(arc_length_between(c, 0.2, 0.8, 1e-10).unwrap(), 0.0);

    let table_q = ArcLengthTable::build(q, 16).unwrap();
    let table_c = ArcLengthTable::build(c, 16).unwrap();
    assert_eq!(table_q.total_length(), 0.0);
    assert_eq!(table_c.total_length(), 0.0);
    assert_eq!(table_q.t_at_length(0.0).unwrap(), 0.0);
    assert_eq!(table_c.t_at_length(0.0).unwrap(), 0.0);
    assert_eq!(table_c.t_at_length_clamped(5.0), 0.0);
    assert_eq!(table_c.t_at_length_clamped(-5.0), 0.0);
    assert!(table_c.t_at_length(0.01).is_err());
    assert_eq!(table_c.point_at_length(0.0).unwrap(), p);
}

#[test]
fn validation_rejects_invalid_tol() {
    let c = CubicBez::new(
        Pt::new(0.0, 0.0),
        Pt::new(1.0, 1.0),
        Pt::new(2.0, 1.0),
        Pt::new(3.0, 0.0),
    );
    for bad in [
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
        0.0,
        -1e-6,
        MIN_TOL * 0.5,
        MAX_TOL + 1e-6,
    ] {
        assert!(
            matches!(arc_length(c, bad), Err(ArcError::InvalidTolerance(_))),
            "expected InvalidTolerance for tol={bad}"
        );
        assert!(
            matches!(
                ArcLengthTable::build_with_tol(c, 16, bad),
                Err(ArcError::InvalidTolerance(_))
            ),
            "expected table InvalidTolerance for tol={bad}"
        );
    }
    assert!(arc_length(c, MIN_TOL).is_ok());
    assert!(arc_length(c, MAX_TOL).is_ok());
}

#[test]
fn validation_rejects_non_finite_control_points() {
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let bad_quads = [
            QuadBez::new(Pt::new(bad, 0.0), Pt::new(1.0, 1.0), Pt::new(2.0, 0.0)),
            QuadBez::new(Pt::new(0.0, 0.0), Pt::new(1.0, bad), Pt::new(2.0, 0.0)),
            QuadBez::new(Pt::new(0.0, 0.0), Pt::new(1.0, 1.0), Pt::new(bad, 0.0)),
        ];
        for q in bad_quads {
            assert_eq!(arc_length(q, 1e-9), Err(ArcError::NonFiniteControlPoint));
            assert_eq!(
                ArcLengthTable::build(q, 16),
                Err(ArcError::NonFiniteControlPoint)
            );
        }

        let bad_cubics = [
            CubicBez::new(
                Pt::new(bad, 0.0),
                Pt::new(1.0, 1.0),
                Pt::new(2.0, 1.0),
                Pt::new(3.0, 0.0),
            ),
            CubicBez::new(
                Pt::new(0.0, 0.0),
                Pt::new(1.0, bad),
                Pt::new(2.0, 1.0),
                Pt::new(3.0, 0.0),
            ),
            CubicBez::new(
                Pt::new(0.0, 0.0),
                Pt::new(1.0, 1.0),
                Pt::new(bad, 1.0),
                Pt::new(3.0, 0.0),
            ),
            CubicBez::new(
                Pt::new(0.0, 0.0),
                Pt::new(1.0, 1.0),
                Pt::new(2.0, 1.0),
                Pt::new(3.0, bad),
            ),
        ];
        for c in bad_cubics {
            assert_eq!(arc_length(c, 1e-9), Err(ArcError::NonFiniteControlPoint));
            assert_eq!(
                ArcLengthTable::build(c, 16),
                Err(ArcError::NonFiniteControlPoint)
            );
        }
    }
}

#[test]
fn validation_rejects_invalid_samples_and_params() {
    let q = QuadBez::new(Pt::new(0.0, 0.0), Pt::new(1.0, 1.0), Pt::new(2.0, 0.0));
    for bad in [0usize, 1, MAX_SAMPLES + 1] {
        assert_eq!(
            ArcLengthTable::build(q, bad),
            Err(ArcError::InvalidSamples(bad))
        );
    }
    assert!(ArcLengthTable::build(q, MIN_SAMPLES).is_ok());

    for (t0, t1) in [
        (-0.1, 0.5),
        (0.0, 1.1),
        (0.7, 0.3),
        (f64::NAN, 0.5),
        (0.2, f64::INFINITY),
    ] {
        assert_eq!(
            arc_length_between(q, t0, t1, 1e-9),
            Err(ArcError::InvalidParameter)
        );
    }
    assert_eq!(arc_length_between(q, 0.4, 0.4, 1e-9).unwrap(), 0.0);
}

#[test]
fn determinism_repeated_runs_bit_identical() {
    let c = CubicBez::new(
        Pt::new(0.0, 0.0),
        Pt::new(1.2, 3.4),
        Pt::new(5.6, -2.1),
        Pt::new(7.8, 0.9),
    );
    let len1 = arc_length(c, 1e-11).unwrap();
    let len2 = arc_length(c, 1e-11).unwrap();
    assert_eq!(len1.to_bits(), len2.to_bits());

    let t1 = ArcLengthTable::build_with_tol(c, 64, 1e-10).unwrap();
    let t2 = ArcLengthTable::build_with_tol(c, 64, 1e-10).unwrap();
    assert_eq!(t1.lengths(), t2.lengths());

    let p1 = t1.uniform_points(17).unwrap();
    let p2 = t2.uniform_points(17).unwrap();
    assert_eq!(p1, p2);

    // Reversing control point order preserves arc length.
    let rev = CubicBez::new(c.p3, c.p2, c.p1, c.p0);
    assert_close(
        arc_length(rev, 1e-11).unwrap(),
        len1,
        1e-11,
        "reversed length",
    );
}

#[test]
fn large_and_small_scale_curves() {
    let base = CubicBez::new(
        Pt::new(0.0, 0.0),
        Pt::new(1.0, 2.0),
        Pt::new(3.0, -1.0),
        Pt::new(4.0, 0.5),
    );
    let base_len = arc_length(base, 1e-11).unwrap();

    for scale in [1e-6, 1e6] {
        let scaled = CubicBez::new(
            base.p0.scale(scale),
            base.p1.scale(scale),
            base.p2.scale(scale),
            base.p3.scale(scale),
        );
        let len = arc_length(scaled, 1e-12).unwrap();
        let rel_err = ((len / scale) - base_len).abs() / base_len;
        assert!(
            rel_err < 1e-11,
            "scale={scale}: rel_err={rel_err:.3e}, len={len}, expected={}",
            base_len * scale
        );
    }

    // Confirm BezierCurve trait object-free generic dispatch works uniformly.
    fn total_via_trait<C: BezierCurve>(c: C) -> f64 {
        arc_length(c, 1e-10).unwrap()
    }
    assert_close(total_via_trait(base), base_len, 1e-10, "trait dispatch");
}

#[test]
fn non_finite_length_from_extreme_finite_control_points() {
    // Control points are finite, but p1 - p0 and p2 - p1 overflow to +inf and -inf,
    // yielding inf - inf = NaN inside the derivative.
    let nan_quad = QuadBez::new(
        Pt::new(-1e308, 0.0),
        Pt::new(1e308, 0.0),
        Pt::new(-1e308, 0.0),
    );
    assert_eq!(arc_length(nan_quad, 1e-10), Err(ArcError::NonFiniteLength));
    assert_eq!(
        arc_length_between(nan_quad, 0.1, 0.9, 1e-10),
        Err(ArcError::NonFiniteLength)
    );
    assert_eq!(
        ArcLengthTable::build(nan_quad, 16),
        Err(ArcError::NonFiniteLength)
    );

    // Finite control points whose derivative overflows to +inf without cancellation.
    let inf_quad = QuadBez::new(Pt::new(0.0, 0.0), Pt::new(1e308, 0.0), Pt::new(1e308, 0.0));
    assert_eq!(arc_length(inf_quad, 1e-10), Err(ArcError::NonFiniteLength));
    assert_eq!(
        arc_length_between(inf_quad, 0.0, 0.5, 1e-10),
        Err(ArcError::NonFiniteLength)
    );
    assert_eq!(
        ArcLengthTable::build(inf_quad, 16),
        Err(ArcError::NonFiniteLength)
    );

    // Cubic with alternating extremes producing NaN derivatives.
    let nan_cubic = CubicBez::new(
        Pt::new(-1e308, 0.0),
        Pt::new(1e308, 0.0),
        Pt::new(-1e308, 0.0),
        Pt::new(1e308, 0.0),
    );
    assert_eq!(arc_length(nan_cubic, 1e-10), Err(ArcError::NonFiniteLength));
    assert_eq!(
        arc_length_between(nan_cubic, 0.2, 0.8, 1e-10),
        Err(ArcError::NonFiniteLength)
    );
    assert_eq!(
        ArcLengthTable::build(nan_cubic, 16),
        Err(ArcError::NonFiniteLength)
    );
}

#[test]
fn error_display_messages_are_non_empty() {
    let errs = [
        ArcError::NonFiniteControlPoint,
        ArcError::NonFiniteLength,
        ArcError::InvalidTolerance(f64::NAN),
        ArcError::InvalidSamples(1),
        ArcError::InvalidParameter,
        ArcError::LengthOutOfRange {
            s: 2.0,
            length: 1.0,
        },
        ArcError::InvalidPointCount(0),
        ArcError::InvalidPointCount(MAX_SAMPLES + 1),
    ];
    for e in errs {
        let msg = e.to_string();
        assert!(!msg.is_empty(), "empty Display for {e:?}");
        let _: &dyn std::error::Error = &e;
    }
}
