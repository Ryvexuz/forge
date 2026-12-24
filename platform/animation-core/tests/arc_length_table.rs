use std::f64::consts::FRAC_PI_2;

use animation_core::arc_length_table::{ArcLengthError, ArcLengthTable, CubicBezier3};

const K: f64 = 0.5523;

fn curve(p: [[f64; 3]; 4]) -> CubicBezier3 {
    CubicBezier3::new(p).expect("finite control points")
}

fn table(c: CubicBezier3, samples: usize) -> ArcLengthTable {
    ArcLengthTable::build(c, samples).expect("valid table")
}

fn dist(a: [f64; 3], b: [f64; 3]) -> f64 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

fn straight_even() -> CubicBezier3 {
    curve([
        [0.0, 0.0, 0.0],
        [1.0, 2.0, 2.0],
        [2.0, 4.0, 4.0],
        [3.0, 6.0, 6.0],
    ])
}

fn straight_uneven() -> CubicBezier3 {
    curve([
        [0.0, 0.0, 0.0],
        [0.2, 0.0, 0.0],
        [3.5, 0.0, 0.0],
        [4.0, 0.0, 0.0],
    ])
}

fn quarter_circle() -> CubicBezier3 {
    curve([
        [1.0, 0.0, 0.0],
        [1.0, K, 0.0],
        [K, 1.0, 0.0],
        [0.0, 1.0, 0.0],
    ])
}

fn s_curve() -> CubicBezier3 {
    curve([
        [0.0, 0.0, 0.0],
        [3.0, 4.0, -1.0],
        [-1.0, 5.0, 2.0],
        [4.0, 1.0, 3.0],
    ])
}

fn helix_like() -> CubicBezier3 {
    curve([
        [1.0, 0.0, 0.0],
        [1.0, 1.2, 0.5],
        [-1.0, 1.2, 1.0],
        [-1.0, 0.0, 1.5],
    ])
}

fn cusp() -> CubicBezier3 {
    // Coincident inner points with the end legs crossing back over each other
    // (p3 - p2 = -(p1 - p0)): the curve runs out, stops at t = 0.5 with zero
    // speed and retraces its path, a true cusp.
    curve([
        [0.0, 0.0, 0.0],
        [2.0, 1.0, 0.0],
        [2.0, 1.0, 0.0],
        [0.0, 0.0, 0.0],
    ])
}

#[test]
fn straight_line_even_points_exact_length_and_linear_t() {
    let c = straight_even();
    let tab = table(c, 32);
    assert!((tab.total_length() - 9.0).abs() < 1e-12);
    assert!((c.length_gauss(1) - 9.0).abs() < 1e-12);
    for k in 0..=50 {
        let s = 9.0 * k as f64 / 50.0;
        let t = tab.t_at_distance(s).unwrap();
        assert!((t - s / 9.0).abs() < 1e-12, "t({s}) = {t}");
    }
}

#[test]
fn straight_line_uneven_points_reproduces_linear_arc_length() {
    let c = straight_uneven();
    let tab = table(c, 64);
    assert!((tab.total_length() - 4.0).abs() < 1e-9);
    // Arc length equals the x coordinate along the segment.
    for k in 0..=40 {
        let t = k as f64 / 40.0;
        let d = tab.distance_at_t(t).unwrap();
        assert!((d - c.eval(t)[0]).abs() < 1e-9, "t={t}: {d}");
    }
    for k in 0..=40 {
        let s = 4.0 * k as f64 / 40.0;
        let p = c.eval(tab.t_at_distance(s).unwrap());
        assert!((p[0] - s).abs() < 1e-9, "s={s}: x={}", p[0]);
    }
}

#[test]
fn quarter_circle_length_near_half_pi() {
    let c = quarter_circle();
    let l = c.length_gauss(16);
    assert!((l - FRAC_PI_2).abs() < 3e-4, "length {l}");
    let tab = table(c, 64);
    assert!((tab.total_length() - FRAC_PI_2).abs() < 3e-4);
}

#[test]
fn gauss_length_converges_with_segments() {
    let c = s_curve();
    let reference = c.length_gauss(4096);
    let mut prev_err = f64::INFINITY;
    for seg in [1usize, 2, 4, 8, 16] {
        let err = (c.length_gauss(seg) - reference).abs();
        assert!(err <= prev_err + 1e-13, "seg {seg}: {err} > {prev_err}");
        prev_err = err;
    }
    assert!(prev_err < 1e-9, "16 segments error {prev_err}");
}

#[test]
fn zero_segments_treated_as_one() {
    let c = s_curve();
    assert_eq!(c.length_gauss(0), c.length_gauss(1));
}

#[test]
fn table_total_matches_gauss() {
    let c = s_curve();
    let tab = table(c, 100);
    let g = c.length_gauss(2048);
    assert!((tab.total_length() - g).abs() < 1e-9 * g);
}

#[test]
fn endpoints_map_exactly() {
    let tab = table(s_curve(), 50);
    let l = tab.total_length();
    assert_eq!(tab.t_at_distance(0.0).unwrap(), 0.0);
    assert_eq!(tab.t_at_distance(l).unwrap(), 1.0);
    assert_eq!(tab.distance_at_t(0.0).unwrap(), 0.0);
    assert_eq!(tab.distance_at_t(1.0).unwrap(), l);
    assert_eq!(tab.lengths()[0], 0.0);
    assert_eq!(tab.ts()[0], 0.0);
    assert_eq!(*tab.ts().last().unwrap(), 1.0);
}

#[test]
fn round_trip_s_to_t_to_s_200_samples() {
    for c in [s_curve(), quarter_circle(), helix_like(), straight_uneven()] {
        let tab = table(c, 64);
        let l = tab.total_length();
        for k in 0..200 {
            let s = l * k as f64 / 199.0;
            let t = tab.t_at_distance(s).unwrap();
            let back = tab.distance_at_t(t).unwrap();
            assert!((back - s).abs() <= 1e-9 * l, "s={s} t={t} back={back}");
        }
    }
}

#[test]
fn round_trip_t_to_s_to_t() {
    let tab = table(s_curve(), 40);
    for k in 0..=100 {
        let t = k as f64 / 100.0;
        let s = tab.distance_at_t(t).unwrap();
        let back = tab.t_at_distance(s).unwrap();
        assert!((back - t).abs() < 1e-8, "t={t} back={back}");
    }
}

#[test]
fn t_of_s_is_monotonic() {
    let tab = table(helix_like(), 33);
    let l = tab.total_length();
    let mut prev = -1.0;
    for k in 0..=1000 {
        let t = tab.t_at_distance(l * k as f64 / 1000.0).unwrap();
        assert!(t > prev || (k == 0 && t == 0.0), "k={k}: {t} <= {prev}");
        assert!((0.0..=1.0).contains(&t));
        prev = t;
    }
}

#[test]
fn lengths_strictly_increasing_from_zero() {
    let tab = table(s_curve(), 77);
    assert_eq!(tab.lengths().len(), 77);
    assert_eq!(tab.ts().len(), 77);
    assert!(tab.lengths().windows(2).all(|w| w[1] > w[0]));
    assert!(tab.ts().windows(2).all(|w| w[1] > w[0]));
}

#[test]
fn uniform_points_equal_arc_spacing() {
    let c = s_curve();
    let tab = table(c, 64);
    let l = tab.total_length();
    let n = 25;
    let pts = tab.uniform_points(n).unwrap();
    assert_eq!(pts.len(), n);
    assert_eq!(pts[0], c.eval(0.0));
    assert_eq!(pts[n - 1], c.eval(1.0));
    let step = l / (n - 1) as f64;
    let mut prev_s = 0.0;
    for (k, p) in pts.iter().enumerate().skip(1) {
        let t = tab.t_at_distance(step * k as f64).unwrap();
        let q = c.eval(t);
        assert!(dist(*p, q) <= 1e-12 * l, "k={k}: {p:?} vs {q:?}");
        let s = tab.distance_at_t(t).unwrap();
        assert!(((s - prev_s) - step).abs() <= 1e-6 * l, "k={k}");
        prev_s = s;
    }
}

#[test]
fn uniform_points_on_uneven_line_equal_chords() {
    let tab = table(straight_uneven(), 64);
    let pts = tab.uniform_points(11).unwrap();
    for w in pts.windows(2) {
        assert!((dist(w[0], w[1]) - 0.4).abs() <= 1e-6 * 4.0);
    }
}

#[test]
fn uniform_points_rejects_n_below_two() {
    let tab = table(s_curve(), 8);
    for n in [0, 1] {
        assert_eq!(
            tab.uniform_points(n),
            Err(ArcLengthError::TooFewSamples { got: n, min: 2 })
        );
    }
    assert_eq!(tab.uniform_points(2).unwrap().len(), 2);
}

#[test]
fn degenerate_curve_rejected() {
    let p = [1.5, -2.0, 3.0];
    let c = curve([p; 4]);
    assert_eq!(c.length_gauss(8), 0.0);
    assert_eq!(
        ArcLengthTable::build(c, 16),
        Err(ArcLengthError::DegenerateCurve)
    );
}

#[test]
fn too_few_samples_rejected() {
    for n in [0, 1] {
        assert_eq!(
            ArcLengthTable::build(s_curve(), n),
            Err(ArcLengthError::TooFewSamples { got: n, min: 2 })
        );
    }
    // The minimum table (one interval) is still integrated to convergence.
    let tab = table(s_curve(), 2);
    let reference = s_curve().length_gauss(1 << 14);
    assert!((tab.total_length() - reference).abs() <= 1e-12 * reference);
}

#[test]
fn non_finite_control_points_rejected() {
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let mut p = [[0.0; 3]; 4];
        p[2][1] = bad;
        assert_eq!(CubicBezier3::new(p), Err(ArcLengthError::NonFinite));
    }
}

#[test]
fn out_of_range_distance_rejected() {
    let tab = table(s_curve(), 16);
    let l = tab.total_length();
    assert_eq!(
        tab.t_at_distance(-0.01),
        Err(ArcLengthError::OutOfRange { value: -0.01 })
    );
    let over = l * 1.001;
    assert_eq!(
        tab.t_at_distance(over),
        Err(ArcLengthError::OutOfRange { value: over })
    );
    assert_eq!(tab.t_at_distance(f64::NAN), Err(ArcLengthError::NonFinite));
    assert_eq!(
        tab.t_at_distance(f64::INFINITY),
        Err(ArcLengthError::NonFinite)
    );
    // Within the slack it clamps.
    assert_eq!(tab.t_at_distance(-1e-13).unwrap(), 0.0);
    assert_eq!(tab.t_at_distance(l + 1e-13).unwrap(), 1.0);
}

#[test]
fn out_of_range_t_rejected() {
    let tab = table(s_curve(), 16);
    assert_eq!(
        tab.distance_at_t(1.5),
        Err(ArcLengthError::OutOfRange { value: 1.5 })
    );
    assert_eq!(
        tab.distance_at_t(-1e-6),
        Err(ArcLengthError::OutOfRange { value: -1e-6 })
    );
    assert_eq!(tab.distance_at_t(f64::NAN), Err(ArcLengthError::NonFinite));
    assert_eq!(tab.distance_at_t(-1e-13).unwrap(), 0.0);
    assert_eq!(tab.distance_at_t(1.0 + 1e-13).unwrap(), tab.total_length());
}

#[test]
fn helix_like_3d_curve() {
    let c = helix_like();
    let tab = table(c, 128);
    let l = tab.total_length();
    let g = c.length_gauss(1024);
    assert!((l - g).abs() < 1e-10 * g);
    // Length exceeds the end-to-end chord and is below the control polygon.
    let p = c.control_points();
    let chord = dist(p[0], p[3]);
    let poly = dist(p[0], p[1]) + dist(p[1], p[2]) + dist(p[2], p[3]);
    assert!(l > chord && l < poly, "chord {chord} < {l} < {poly}");
    // z rises monotonically, so uniform points do too.
    let pts = tab.uniform_points(20).unwrap();
    assert!(pts.windows(2).all(|w| w[1][2] > w[0][2]));
}

#[test]
fn derivative_matches_finite_difference() {
    let c = helix_like();
    let h = 1e-6;
    for k in 1..20 {
        let t = k as f64 / 20.0;
        let d = c.derivative(t);
        let a = c.eval(t - h);
        let b = c.eval(t + h);
        for i in 0..3 {
            let fd = (b[i] - a[i]) / (2.0 * h);
            assert!((d[i] - fd).abs() < 1e-7, "t={t} axis {i}: {} vs {fd}", d[i]);
        }
        assert!((c.speed(t) - dist([0.0; 3], d)).abs() < 1e-15);
    }
}

#[test]
fn eval_hits_endpoints() {
    let c = s_curve();
    let p = c.control_points();
    assert_eq!(c.eval(0.0), p[0]);
    assert_eq!(c.eval(1.0), p[3]);
}

#[test]
fn deterministic_results() {
    let a = table(s_curve(), 57);
    let b = table(s_curve(), 57);
    assert_eq!(a, b);
    let l = a.total_length();
    for k in 0..=30 {
        let s = l * k as f64 / 30.0;
        assert_eq!(
            a.t_at_distance(s).unwrap().to_bits(),
            b.t_at_distance(s).unwrap().to_bits()
        );
    }
    assert_eq!(a.uniform_points(13), b.uniform_points(13));
}

#[test]
fn cusp_curve_handled_without_panic() {
    let c = cusp();
    assert!(c.speed(0.5) < 1e-12);
    // Odd sample count puts the zero-speed point on a table node.
    for samples in [33, 32] {
        let tab = table(c, samples);
        let l = tab.total_length();
        assert!(l.is_finite() && l > 0.0);
        let mut prev = -1.0;
        for k in 0..=200 {
            let s = l * k as f64 / 200.0;
            let t = tab.t_at_distance(s).unwrap();
            assert!(t.is_finite() && (0.0..=1.0).contains(&t));
            assert!(t >= prev);
            prev = t;
            let back = tab.distance_at_t(t).unwrap();
            assert!((back - s).abs() <= 1e-6 * l, "s={s} back={back}");
        }
        let pts = tab.uniform_points(9).unwrap();
        assert!(pts.iter().flatten().all(|v| v.is_finite()));
    }
}

/// Collinear curve along x whose speed has its only zero (an off-center
/// cusp / reversal) at `t0`, placed 5% of an interval before `t = 1`.
fn last_interval_cusp(samples: usize) -> (CubicBezier3, f64) {
    let h = 1.0 / (samples - 1) as f64;
    let t0 = 1.0 - 0.05 * h;
    let a = ((1.0 - t0).powi(2) - t0 * t0) / (2.0 * (1.0 - t0) * t0);
    let c = curve([
        [0.0, 0.0, 0.0],
        [-1.0, 0.0, 0.0],
        [-1.0 + a, 0.0, 0.0],
        [a, 0.0, 0.0],
    ]);
    (c, t0)
}

/// Checks the HR-G2707 invariants on `t` values dense near the end and
/// across every interval boundary: `distance_at_t` stays in `[0, L]`, is
/// monotone, and always inverts through `t_at_distance`.
fn assert_distance_bounded_and_invertible(tab: &ArcLengthTable) {
    let l = tab.total_length();
    let mut ts: Vec<f64> = (1..1000).map(|k| k as f64 / 1000.0).collect();
    ts.extend((1..200).map(|k| 1.0 - k as f64 * 1e-4 / 200.0));
    for w in tab.ts().windows(2) {
        let h = w[1] - w[0];
        ts.extend([w[1] - 1e-9 * h, w[1] - 0.05 * h, w[1] - 0.01 * h]);
    }
    ts.retain(|t| *t > 0.0 && *t < 1.0);
    ts.sort_by(f64::total_cmp);
    let mut prev = 0.0;
    for &t in &ts {
        let d = tab.distance_at_t(t).unwrap();
        assert!((0.0..=l).contains(&d), "t={t} d={d} L={l}");
        assert!(d >= prev, "non-monotone at t={t}: {d} < {prev}");
        prev = d;
        let back = tab
            .t_at_distance(d)
            .unwrap_or_else(|e| panic!("t={t} d={d}: {e}"));
        assert!((0.0..=1.0).contains(&back));
    }
}

#[test]
fn off_center_cusp_in_last_interval_stays_in_range() {
    for samples in [2, 3, 8, 16, 32, 64] {
        let (c, t0) = last_interval_cusp(samples);
        assert!(c.speed(t0) < 1e-9 * c.speed(0.0), "samples={samples}");
        let tab = table(c, samples);
        let l = tab.total_length();
        let d = tab.distance_at_t(t0).unwrap();
        assert!(d <= l, "samples={samples} d={d} L={l}");
        assert!(tab.t_at_distance(d).is_ok(), "samples={samples}");
        assert_distance_bounded_and_invertible(&tab);
    }
}

#[test]
fn off_center_cusp_length_matches_exact() {
    // Speed has a single zero at t0 in (0, 1); the other root of x'(t) is
    // 1 / (2 a t0) < 0. So the exact length is the sum of the two monotone
    // runs |x(t0) - x(0)| + |x(1) - x(t0)|.
    for samples in [2, 8, 64] {
        let (c, t0) = last_interval_cusp(samples);
        let x0 = c.eval(0.0)[0];
        let xc = c.eval(t0)[0];
        let x1 = c.eval(1.0)[0];
        let to_cusp = (xc - x0).abs();
        let exact = to_cusp + (x1 - xc).abs();
        let tab = table(c, samples);
        let l = tab.total_length();
        assert!(
            (l - exact).abs() <= 1e-9 * exact,
            "samples={samples} L={l} exact={exact}"
        );
        let d = tab.distance_at_t(t0).unwrap();
        assert!(
            (d - to_cusp).abs() <= 1e-9 * exact,
            "samples={samples} d={d} exact={to_cusp}"
        );
    }
}

#[test]
fn tight_smooth_bend_in_single_interval_stays_in_range() {
    let (base, t0) = last_interval_cusp(2);
    let mut p = base.control_points();
    p[2][1] = 0.1;
    p[3][1] = 0.2;
    let c = curve(p);
    let min_speed = (1..10_000)
        .map(|k| c.speed(k as f64 / 10_000.0))
        .fold(f64::INFINITY, f64::min);
    assert!(min_speed > 0.0, "bend must stay regular");
    for samples in [2, 4, 16] {
        let tab = table(c, samples);
        let d = tab.distance_at_t(t0).unwrap();
        assert!(d <= tab.total_length(), "samples={samples}");
        assert!(tab.t_at_distance(d).is_ok());
        assert!(
            (tab.total_length() - c.length_gauss(1 << 14)).abs() <= 1e-9 * tab.total_length(),
            "samples={samples}"
        );
        assert_distance_bounded_and_invertible(&tab);
    }
}

#[test]
fn error_display_is_informative() {
    let e = ArcLengthError::TooFewSamples { got: 1, min: 2 };
    assert!(e.to_string().contains('1') && e.to_string().contains('2'));
    assert!(
        ArcLengthError::OutOfRange { value: 3.5 }
            .to_string()
            .contains("3.5")
    );
}

/// HR-G2707-R2 reproducer: x' has roots at `0.5 ± eps`, so the curve runs
/// forward, back a tiny distance between the cusps, then forward again.
/// `y` lifts it off the axis into a regular (cusp-free) 3D curve.
fn close_cusps(eps: f64, y: f64) -> (CubicBezier3, [f64; 2]) {
    let (r1, r2) = (0.5 - eps, 0.5 + eps);
    let d0 = r1 * r2;
    let e = -(r1 + r2) / 2.0;
    let d1 = d0 + e;
    let d2 = 1.0 - d0 + 2.0 * d1;
    let c = curve([
        [0.0, 0.0, 0.0],
        [d0, 0.0, 0.0],
        [d0 + d1, y, 0.0],
        [d0 + d1 + d2, 2.0 * y, 0.0],
    ]);
    (c, [r1, r2])
}

/// Exact length of the planar-x part: the sum of the three monotone runs.
fn close_cusps_axis_length(c: &CubicBezier3, r: [f64; 2]) -> f64 {
    let x = |t: f64| c.eval(t)[0];
    (x(r[0]) - x(0.0)).abs() + (x(r[1]) - x(r[0])).abs() + (x(1.0) - x(r[1])).abs()
}

fn assert_round_trips(tab: &ArcLengthTable) {
    let l = tab.total_length();
    for k in 1..64 {
        let s = l * k as f64 / 64.0;
        let t = tab.t_at_distance(s).unwrap();
        let back = tab.distance_at_t(t).unwrap();
        assert!((back - s).abs() <= 1e-9 * l, "s={s} t={t} back={back}");
    }
}

#[test]
fn two_close_cusps_length_exact_and_invertible() {
    for eps in [1e-3, 2e-4, 1e-4, 5e-5, 1e-5] {
        let (c, r) = close_cusps(eps, 0.0);
        let exact = close_cusps_axis_length(&c, r);
        for samples in [2, 64] {
            let tab = table(c, samples);
            let l = tab.total_length();
            assert!(
                (l - exact).abs() <= 1e-12 * exact,
                "eps={eps} samples={samples} L={l} exact={exact}"
            );
            let d = tab.distance_at_t(0.5).unwrap();
            let x = |t: f64| c.eval(t)[0];
            let to_mid = (x(r[0]) - x(0.0)).abs() + (x(0.5) - x(r[0])).abs();
            assert!((d - to_mid).abs() <= 1e-12 * exact, "eps={eps} d={d}");
            assert_round_trips(&tab);
            assert_distance_bounded_and_invertible(&tab);
        }
    }
}

#[test]
fn smooth_near_cusp_3d_length_bounded_and_invertible() {
    // The lift adds at most the y variation 2y to the axis length.
    for y in [1e-8, 1e-10] {
        let (c, r) = close_cusps(1e-4, y);
        let axis = close_cusps_axis_length(&c, r);
        for samples in [2, 64] {
            let tab = table(c, samples);
            let l = tab.total_length();
            assert!(
                l >= axis - 1e-12 && l <= axis + 2.0 * y + 1e-12,
                "y={y} samples={samples} L={l} axis={axis}"
            );
            assert_round_trips(&tab);
            assert_distance_bounded_and_invertible(&tab);
        }
    }
}
