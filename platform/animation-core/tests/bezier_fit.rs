use animation_core::bezier_fit::{
    CubicBezier, FitError, MAX_SEGMENTS, P2, chord_length_params, fit_curve, max_sq_distance,
};
use std::f64::consts::{FRAC_PI_2, PI, TAU};

fn p(x: f64, y: f64) -> P2 {
    P2::new(x, y)
}

fn arc(radius: f64, from: f64, to: f64, n: usize) -> Vec<P2> {
    (0..n)
        .map(|i| {
            let a = from + (to - from) * i as f64 / (n - 1) as f64;
            p(radius * a.cos(), radius * a.sin())
        })
        .collect()
}

fn sine(n: usize) -> Vec<P2> {
    (0..n)
        .map(|i| {
            let x = 4.0 * PI * i as f64 / (n - 1) as f64;
            p(x, x.sin())
        })
        .collect()
}

fn zigzag(n: usize) -> Vec<P2> {
    (0..n)
        .map(|i| p(i as f64, if i % 2 == 0 { 0.0 } else { 1.0 }))
        .collect()
}

fn wavy() -> Vec<P2> {
    (0..120)
        .map(|i| {
            let t = i as f64 / 119.0;
            p(10.0 * t + (7.0 * t).sin(), 3.0 * (5.0 * t).cos() + t * t)
        })
        .collect()
}

/// Distance from `q` to the nearest point of `curve`: dense sampling followed
/// by golden-section refinement around the best sample.
fn nearest_on_segment(curve: &CubicBezier, q: P2) -> f64 {
    const SAMPLES: usize = 400;
    let dist = |t: f64| curve.eval(t).distance(q);
    let mut best_i = 0;
    let mut best = f64::INFINITY;
    for i in 0..=SAMPLES {
        let d = dist(i as f64 / SAMPLES as f64);
        if d < best {
            best = d;
            best_i = i;
        }
    }
    let mut lo = (best_i.saturating_sub(1)) as f64 / SAMPLES as f64;
    let mut hi = ((best_i + 1).min(SAMPLES)) as f64 / SAMPLES as f64;
    let g = (5.0_f64.sqrt() - 1.0) / 2.0;
    for _ in 0..80 {
        let a = hi - g * (hi - lo);
        let b = lo + g * (hi - lo);
        if dist(a) < dist(b) {
            hi = b;
        } else {
            lo = a;
        }
    }
    best.min(dist(0.5 * (lo + hi)))
}

fn nearest_on_spline(curves: &[CubicBezier], q: P2) -> f64 {
    curves
        .iter()
        .map(|c| nearest_on_segment(c, q))
        .fold(f64::INFINITY, f64::min)
}

fn assert_within(curves: &[CubicBezier], points: &[P2], tol: f64) {
    for (i, &q) in points.iter().enumerate() {
        let d = nearest_on_spline(curves, q);
        assert!(
            d <= tol * (1.0 + 1e-9),
            "point {i} {q:?} is {d} from the spline (tol {tol})"
        );
    }
}

fn assert_chain(curves: &[CubicBezier], points: &[P2]) {
    assert!(!curves.is_empty());
    assert_eq!(curves[0].p0, points[0]);
    assert_eq!(curves[curves.len() - 1].p3, points[points.len() - 1]);
    for w in curves.windows(2) {
        assert_eq!(w[0].p3, w[1].p0, "segments must share endpoints exactly");
        let a = w[0].p3 - w[0].p2;
        let b = w[1].p1 - w[1].p0;
        assert!(
            a.length() > 0.0 && b.length() > 0.0,
            "joint handles must be non-degenerate"
        );
        // Compare unit directions so the check also works at extreme scales.
        let (a, b) = (a * (1.0 / a.length()), b * (1.0 / b.length()));
        let cross = a.x * b.y - a.y * b.x;
        let angle = cross.atan2(a.dot(b)).abs();
        assert!(angle < 1e-9, "tangent angle at joint is {angle}");
    }
}

fn assert_fit(points: &[P2], tol: f64) -> Vec<CubicBezier> {
    let curves = fit_curve(points, tol).expect("fit");
    assert_chain(&curves, points);
    assert_within(&curves, points, tol);
    curves
}

fn close(a: P2, b: P2, eps: f64) -> bool {
    a.distance(b) <= eps
}

#[test]
fn two_points_give_straight_segment_with_third_handles() {
    let a = p(1.0, 2.0);
    let b = p(7.0, -4.0);
    let curves = fit_curve(&[a, b], 0.1).unwrap();
    assert_eq!(curves.len(), 1);
    let c = curves[0];
    assert_eq!(c.p0, a);
    assert_eq!(c.p3, b);
    assert!(close(c.p1, p(3.0, 0.0), 1e-12), "{:?}", c.p1);
    assert!(close(c.p2, p(5.0, -2.0), 1e-12), "{:?}", c.p2);
    for i in 0..=10 {
        let t = i as f64 / 10.0;
        let q = c.eval(t);
        let expected = p(a.x + (b.x - a.x) * t, a.y + (b.y - a.y) * t);
        assert!(close(q, expected, 1e-12));
    }
}

#[test]
fn collinear_points_give_one_segment() {
    let xs = [0.0, 0.3, 1.1, 1.5, 2.6, 3.0, 4.2, 5.0];
    let pts: Vec<P2> = xs.iter().map(|&x| p(x, 0.5 * x + 1.0)).collect();
    let curves = assert_fit(&pts, 1e-6);
    assert_eq!(curves.len(), 1);
    for c in [curves[0].p1, curves[0].p2] {
        assert!(
            (c.y - (0.5 * c.x + 1.0)).abs() < 1e-12,
            "handle {c:?} off the line"
        );
    }
}

#[test]
fn exact_cubic_samples_reproduce_control_points() {
    // A cubic with evenly spaced collinear control points moves at constant
    // speed, so chord-length parameters are its true parameters and the fit
    // must recover it exactly from interior samples alone.
    let a = p(-1.5, 2.0);
    let b = p(4.5, -1.0);
    let truth = CubicBezier {
        p0: a,
        p1: a + (b - a) * (1.0 / 3.0),
        p2: a + (b - a) * (2.0 / 3.0),
        p3: b,
    };
    let pts: Vec<P2> = (0..=30).map(|i| truth.eval(i as f64 / 30.0)).collect();
    let curves = assert_fit(&pts, 1e-9);
    assert_eq!(curves.len(), 1);
    let c = curves[0];
    for (got, want) in [
        (c.p0, truth.p0),
        (c.p1, truth.p1),
        (c.p2, truth.p2),
        (c.p3, truth.p3),
    ] {
        assert!(close(got, want, 1e-6), "{got:?} vs {want:?}");
    }
}

#[test]
fn curved_cubic_samples_fit_in_one_segment_tracking_the_source() {
    // Chord-length parameters differ from a curved cubic's own parameters and
    // four reparametrisation passes do not fully close that gap, so the
    // control points are only approximately recovered; the shape must still
    // be a single segment that stays within tolerance of the source curve.
    let truth = CubicBezier {
        p0: p(0.0, 0.0),
        p1: p(1.0, 2.0),
        p2: p(3.0, 2.5),
        p3: p(4.0, 0.0),
    };
    let pts: Vec<P2> = (0..=200).map(|i| truth.eval(i as f64 / 200.0)).collect();
    let tol = 1e-2;
    let curves = assert_fit(&pts, tol);
    assert_eq!(curves.len(), 1);
    let c = curves[0];
    for (got, want) in [(c.p1, truth.p1), (c.p2, truth.p2)] {
        assert!(close(got, want, 0.2), "{got:?} vs {want:?}");
    }
    let dense: Vec<P2> = (0..=1000).map(|i| truth.eval(i as f64 / 1000.0)).collect();
    assert_within(&curves, &dense, tol);
}

#[test]
fn quarter_circle_fits_in_at_most_two_segments() {
    let pts = arc(1.0, 0.0, FRAC_PI_2, 50);
    let curves = assert_fit(&pts, 1e-3);
    assert!(curves.len() <= 2, "{} segments", curves.len());
}

#[test]
fn full_circle_closes_and_stays_in_tolerance() {
    let pts = arc(2.0, 0.0, TAU, 97);
    assert!(pts[0].distance(pts[96]) < 1e-12);
    let curves = assert_fit(&pts, 1e-3);
    assert!(
        curves.len() >= 4 && curves.len() <= 16,
        "{} segments",
        curves.len()
    );
}

#[test]
fn exactly_closed_loop_is_fitted() {
    let mut pts = arc(1.0, 0.0, TAU, 64);
    let start = pts[0];
    *pts.last_mut().unwrap() = start;
    let curves = assert_fit(&pts, 1e-3);
    assert_eq!(curves[0].p0, curves[curves.len() - 1].p3);
}

#[test]
fn sine_wave_fits() {
    let pts = sine(200);
    let curves = assert_fit(&pts, 1e-2);
    assert!(
        curves.len() >= 2 && curves.len() <= 20,
        "{} segments",
        curves.len()
    );
}

#[test]
fn zigzag_forces_many_splits() {
    let pts = zigzag(41);
    let curves = assert_fit(&pts, 0.01);
    assert!(curves.len() >= 20, "{} segments", curves.len());
}

#[test]
fn hairpin_with_coincident_neighbours_fits() {
    let pts = vec![
        p(0.0, 0.0),
        p(1.0, 0.0),
        p(2.0, 0.0),
        p(1.0, 0.0),
        p(0.0, 0.0),
    ];
    assert_fit(&pts, 1e-3);
}

#[test]
fn endpoints_are_interpolated_exactly() {
    for pts in [sine(60), wavy(), zigzag(9), arc(3.0, 0.2, 2.5, 30)] {
        let curves = fit_curve(&pts, 0.05).unwrap();
        assert_eq!(curves[0].p0, pts[0]);
        assert_eq!(curves[curves.len() - 1].p3, pts[pts.len() - 1]);
        assert_eq!(curves[0].eval(0.0), pts[0]);
        assert_eq!(curves[curves.len() - 1].eval(1.0), pts[pts.len() - 1]);
    }
}

#[test]
fn joints_are_g1_continuous() {
    for pts in [sine(150), wavy(), zigzag(15)] {
        let curves = fit_curve(&pts, 1e-3).unwrap();
        assert!(curves.len() > 1);
        assert_chain(&curves, &pts);
        for w in curves.windows(2) {
            let a = w[0].derivative(1.0);
            let b = w[1].derivative(0.0);
            let angle = (a.x * b.y - a.y * b.x).atan2(a.dot(b)).abs();
            assert!(angle < 1e-9, "derivative angle {angle}");
        }
    }
}

#[test]
fn error_bound_holds_for_five_tolerances() {
    let pts = wavy();
    for tol in [1e-4, 1e-3, 1e-2, 1e-1, 1.0] {
        assert_fit(&pts, tol);
    }
}

#[test]
fn duplicate_points_are_removed() {
    let clean = sine(40);
    let mut dup = Vec::new();
    for (i, &q) in clean.iter().enumerate() {
        dup.push(q);
        if i % 3 == 0 {
            dup.push(q);
            dup.push(q);
        }
    }
    let a = fit_curve(&clean, 1e-3).unwrap();
    let b = fit_curve(&dup, 1e-3).unwrap();
    assert_eq!(a, b);
    assert_chain(&b, &dup);
    assert_within(&b, &dup, 1e-3);

    let two = fit_curve(&[p(0.0, 0.0), p(0.0, 0.0), p(3.0, 0.0), p(3.0, 0.0)], 0.1).unwrap();
    assert_eq!(two.len(), 1);
    assert!(close(two[0].p1, p(1.0, 0.0), 1e-12));
}

#[test]
fn coincident_and_short_inputs_are_rejected() {
    assert_eq!(fit_curve(&[], 1.0), Err(FitError::TooFewPoints));
    assert_eq!(fit_curve(&[p(1.0, 1.0)], 1.0), Err(FitError::TooFewPoints));
    assert_eq!(
        fit_curve(&[p(1.0, 1.0); 5], 1.0),
        Err(FitError::AllCoincident)
    );
    assert_eq!(
        fit_curve(&[p(0.0, 0.0), p(-0.0, 0.0)], 1.0),
        Err(FitError::AllCoincident)
    );
}

#[test]
fn non_finite_inputs_are_rejected() {
    let good = sine(10);
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let mut pts = good.clone();
        pts[4].x = bad;
        assert_eq!(fit_curve(&pts, 0.1), Err(FitError::NonFinite));
        let mut pts = good.clone();
        pts[7].y = bad;
        assert_eq!(fit_curve(&pts, 0.1), Err(FitError::NonFinite));
        assert_eq!(fit_curve(&good, bad), Err(FitError::NonFinite));
    }
    // Finite coordinates whose distances overflow are refused, not fitted.
    let huge = [p(-1.0e308, 0.0), p(1.0e308, 0.0), p(1.0e308, 1.0e308)];
    assert_eq!(fit_curve(&huge, 1.0), Err(FitError::NonFinite));
}

#[test]
fn non_positive_tolerance_is_rejected() {
    let pts = sine(10);
    assert_eq!(fit_curve(&pts, 0.0), Err(FitError::NonPositiveTolerance));
    assert_eq!(fit_curve(&pts, -0.0), Err(FitError::NonPositiveTolerance));
    assert_eq!(fit_curve(&pts, -1.0), Err(FitError::NonPositiveTolerance));
}

#[test]
fn tiny_tolerances_terminate_within_bound() {
    let pts = wavy();
    let curves = assert_fit(&pts, 1e-9);
    assert!(curves.len() < pts.len());
    // A tolerance whose square underflows demands exact parametric hits; the
    // fit must still terminate. The nearest-point checker itself is only
    // accurate to about 1e-15 here.
    let curves = fit_curve(&pts, 1e-300).unwrap();
    assert_chain(&curves, &pts);
    assert!(curves.len() < pts.len());
    assert_within(&curves, &pts, 1e-14);
}

#[test]
fn chord_length_params_are_monotone_in_unit_interval() {
    let pts = wavy();
    let u = chord_length_params(&pts);
    assert_eq!(u.len(), pts.len());
    assert_eq!(u[0], 0.0);
    assert_eq!(u[u.len() - 1], 1.0);
    for w in u.windows(2) {
        assert!(w[0] < w[1]);
        assert!((0.0..=1.0).contains(&w[1]));
    }
    let even = chord_length_params(&[p(0.0, 0.0), p(1.0, 0.0), p(1.0, 1.0), p(1.0, 3.0)]);
    assert_eq!(even, vec![0.0, 0.25, 0.5, 1.0]);
    assert!(chord_length_params(&[]).is_empty());
    assert_eq!(chord_length_params(&[p(2.0, 2.0)]), vec![0.0]);
    assert_eq!(chord_length_params(&[p(2.0, 2.0); 3]), vec![0.0, 0.5, 1.0]);
}

#[test]
fn max_sq_distance_reports_worst_point() {
    let line = CubicBezier {
        p0: p(0.0, 0.0),
        p1: p(1.0, 0.0),
        p2: p(2.0, 0.0),
        p3: p(3.0, 0.0),
    };
    let pts = [p(0.0, 0.0), p(1.0, 0.5), p(2.0, -2.0), p(3.0, 0.0)];
    let params = [0.0, 1.0 / 3.0, 2.0 / 3.0, 1.0];
    let (err, idx) = max_sq_distance(&line, &pts, &params);
    assert_eq!(idx, 2);
    assert!((err - 4.0).abs() < 1e-12);
    assert_eq!(max_sq_distance(&line, &[], &[]), (0.0, 0));
}

#[test]
fn bezier_eval_and_derivative_match_definition() {
    let c = CubicBezier {
        p0: p(0.0, 0.0),
        p1: p(1.0, 3.0),
        p2: p(4.0, -1.0),
        p3: p(5.0, 2.0),
    };
    assert_eq!(c.eval(0.0), c.p0);
    assert_eq!(c.eval(1.0), c.p3);
    assert!(close(c.derivative(0.0), (c.p1 - c.p0) * 3.0, 1e-12));
    assert!(close(c.derivative(1.0), (c.p3 - c.p2) * 3.0, 1e-12));
    let h = 1e-6;
    for t in [0.1, 0.37, 0.5, 0.81] {
        let fd = (c.eval(t + h) - c.eval(t - h)) * (0.5 / h);
        assert!(close(c.derivative(t), fd, 1e-6));
    }
}

#[test]
fn translation_invariance() {
    let pts = wavy();
    let shift = p(123.25, -57.5);
    let moved: Vec<P2> = pts.iter().map(|&q| q + shift).collect();
    let a = fit_curve(&pts, 1e-2).unwrap();
    let b = fit_curve(&moved, 1e-2).unwrap();
    assert_eq!(a.len(), b.len());
    for (ca, cb) in a.iter().zip(&b) {
        for (qa, qb) in [
            (ca.p0, cb.p0),
            (ca.p1, cb.p1),
            (ca.p2, cb.p2),
            (ca.p3, cb.p3),
        ] {
            assert!(close(qa + shift, qb, 1e-6), "{qa:?} + shift vs {qb:?}");
        }
    }
    assert_within(&b, &moved, 1e-2);
}

#[test]
fn uniform_scale_invariance_with_scaled_tolerance() {
    let pts = wavy();
    let a = fit_curve(&pts, 1e-2).unwrap();
    for s in [8.0, 0.125, 3.0] {
        let scaled: Vec<P2> = pts.iter().map(|&q| q * s).collect();
        let b = fit_curve(&scaled, 1e-2 * s).unwrap();
        assert_eq!(a.len(), b.len(), "scale {s}");
        for (ca, cb) in a.iter().zip(&b) {
            for (qa, qb) in [
                (ca.p0, cb.p0),
                (ca.p1, cb.p1),
                (ca.p2, cb.p2),
                (ca.p3, cb.p3),
            ] {
                assert!(close(qa * s, qb, 1e-9 * s), "scale {s}: {qa:?} vs {qb:?}");
            }
        }
        assert_within(&b, &scaled, 1e-2 * s);
    }
}

#[test]
fn output_is_deterministic() {
    let pts = wavy();
    let a = fit_curve(&pts, 1e-3).unwrap();
    for _ in 0..5 {
        let b = fit_curve(&pts, 1e-3).unwrap();
        assert_eq!(a.len(), b.len());
        for (ca, cb) in a.iter().zip(&b) {
            for (qa, qb) in [
                (ca.p0, cb.p0),
                (ca.p1, cb.p1),
                (ca.p2, cb.p2),
                (ca.p3, cb.p3),
            ] {
                assert_eq!(qa.x.to_bits(), qb.x.to_bits());
                assert_eq!(qa.y.to_bits(), qb.y.to_bits());
            }
        }
    }
}

#[test]
fn segment_count_decreases_as_tolerance_grows() {
    for pts in [sine(200), wavy(), arc(5.0, 0.0, 1.5 * TAU, 150)] {
        let mut prev = usize::MAX;
        let mut counts = Vec::new();
        for tol in [1e-5, 1e-4, 1e-3, 1e-2, 1e-1, 1.0] {
            let n = fit_curve(&pts, tol).unwrap().len();
            counts.push(n);
            assert!(n <= prev, "segment counts not monotone: {counts:?}");
            prev = n;
        }
        assert!(counts[0] > counts[counts.len() - 1], "{counts:?}");
    }
}

/// Deterministic pseudo-random scatter (64-bit LCG).
fn scatter(n: usize) -> Vec<P2> {
    let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut next = || {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (state >> 11) as f64 / (1u64 << 53) as f64
    };
    (0..n).map(|_| p(next(), next())).collect()
}

#[test]
fn segment_cap_is_enforced() {
    // Each cubic can pass exactly through only a handful of scattered points,
    // so 40k points at a near-zero tolerance need more than the cap.
    let pts = scatter(40_000);
    assert_eq!(fit_curve(&pts, 1e-12), Err(FitError::TooManySegments));
    // The same scatter, short enough to stay under the cap, still fits.
    let few = scatter(2_000);
    let curves = fit_curve(&few, 1e-12).unwrap();
    assert!(curves.len() <= MAX_SEGMENTS);
    assert_chain(&curves, &few);
}

/// HR-G2904: a tolerance above `sqrt(f64::MAX)` used to square to infinity,
/// so `err <= tol_sq` accepted any fit, however far off.
#[test]
fn huge_tolerance_does_not_overflow_into_accepting_bad_fits() {
    let pts = [p(0.0, 0.0), p(0.0, 1e205), p(1e205, 0.0)];
    assert_fit(&pts, 1e200);

    let big: Vec<P2> = arc(1e205, 0.0, PI, 40);
    let curves = assert_fit(&big, 1e200);
    assert!(
        curves.len() > 1,
        "a half circle cannot fit one cubic to 1e-5"
    );
}

/// HR-G2904: a tolerance below `sqrt(f64::MIN_POSITIVE)` used to square to
/// zero while tiny errors also squared to zero, so `0.0 <= 0.0` accepted fits
/// whose error was many orders of magnitude above `max_error`.
#[test]
fn tiny_scale_tolerance_does_not_underflow_into_accepting_bad_fits() {
    let pts = [p(0.0, 0.0), p(0.0, 1e-180), p(1e-180, 0.0)];
    assert_fit(&pts, 1e-200);

    // 1e-186 is still far below sqrt(f64::MIN_POSITIVE), so both it and the
    // per-sample errors square to zero, but it stays within f64 precision of
    // 1e-180-scale coordinates.
    let small: Vec<P2> = arc(1e-180, 0.0, PI, 40);
    let curves = assert_fit(&small, 1e-186);
    assert!(
        curves.len() > 1,
        "a half circle cannot fit one cubic to 1e-6"
    );
}
