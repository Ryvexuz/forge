use std::f64::consts::{PI, TAU};

use cam::trochoidal::{
    MAX_TROCHOID_POINTS, MIN_ARC_SEGMENTS_PER_REV, SlotPath, Trochoid, TrochoidError,
    TrochoidOptions, TrochoidParams, TrochoidPath, check_radial_engagement, engagement_angle,
    engagement_angle_at, generate_trochoidal, max_radial_engagement,
};

const BOUND_TOL: f64 = 1e-9;

fn params() -> TrochoidParams {
    TrochoidParams {
        tool_diameter: 10.0,
        slot_width: 16.0,
        stepover: 2.0,
        feed_xy: 1200.0,
        arc_segments_per_rev: 36,
        climb: true,
    }
}

fn straight() -> SlotPath {
    SlotPath::line([0.0, 0.0], [50.0, 0.0])
}

fn l_shape() -> SlotPath {
    SlotPath::polyline(vec![[0.0, 0.0], [30.0, 0.0], [30.0, 30.0]])
}

fn gen_default(p: &TrochoidParams, path: &SlotPath) -> TrochoidPath {
    generate_trochoidal(p, path, &TrochoidOptions::default()).expect("valid trochoid")
}

fn dist_to_segment(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let ab = [b[0] - a[0], b[1] - a[1]];
    let ap = [p[0] - a[0], p[1] - a[1]];
    let t = ((ap[0] * ab[0] + ap[1] * ab[1]) / (ab[0] * ab[0] + ab[1] * ab[1])).clamp(0.0, 1.0);
    let q = [a[0] + t * ab[0], a[1] + t * ab[1]];
    (p[0] - q[0]).hypot(p[1] - q[1])
}

fn dist_to_polyline(p: [f64; 2], pts: &[[f64; 2]]) -> f64 {
    pts.windows(2)
        .map(|w| dist_to_segment(p, w[0], w[1]))
        .fold(f64::INFINITY, f64::min)
}

fn xy(p: [f64; 3]) -> [f64; 2] {
    [p[0], p[1]]
}

fn assert_within_slot(path: &TrochoidPath, slot: &SlotPath, p: &TrochoidParams) {
    let limit = 0.5 * (p.slot_width - p.tool_diameter) + BOUND_TOL;
    for (i, pt) in path.points.iter().enumerate() {
        let d = dist_to_polyline(xy(*pt), &slot.points);
        assert!(d <= limit, "point {i} at distance {d} > {limit}");
    }
}

fn max_gap(path: &TrochoidPath) -> f64 {
    path.points
        .windows(2)
        .map(|w| (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1]))
        .fold(0.0, f64::max)
}

fn checksum(path: &TrochoidPath) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for p in &path.points {
        for v in p {
            let q = (v * 1e6).round() as i64;
            for b in q.to_le_bytes() {
                h ^= u64::from(b);
                h = h.wrapping_mul(0x0000_0100_0000_01b3);
            }
        }
    }
    h
}

// ---- geometry invariants ------------------------------------------------

#[test]
fn straight_slot_points_stay_within_slot_minus_tool_radius() {
    let p = params();
    let slot = straight();
    let path = gen_default(&p, &slot);
    assert_within_slot(&path, &slot, &p);
    // The loops actually reach the slot walls (the full width is cut).
    let max_y = path.points.iter().map(|q| q[1]).fold(f64::MIN, f64::max);
    let min_y = path.points.iter().map(|q| q[1]).fold(f64::MAX, f64::min);
    assert!((max_y - 3.0).abs() < 1e-9 && (min_y + 3.0).abs() < 1e-9);
    // The end dwell loops sweep both round end caps.
    let max_x = path.points.iter().map(|q| q[0]).fold(f64::MIN, f64::max);
    let min_x = path.points.iter().map(|q| q[0]).fold(f64::MAX, f64::min);
    assert!((max_x - 53.0).abs() < 1e-9 && (min_x + 3.0).abs() < 1e-9);
}

#[test]
fn diagonal_slot_points_stay_within_bounds() {
    let p = TrochoidParams {
        stepover: 1.3,
        ..params()
    };
    let slot = SlotPath::line([-7.5, 4.0], [21.0, -18.25]);
    let path = gen_default(&p, &slot);
    assert_within_slot(&path, &slot, &p);
}

#[test]
fn l_shaped_corner_points_stay_within_bounds() {
    let p = params();
    let slot = l_shape();
    let path = gen_default(&p, &slot);
    assert_within_slot(&path, &slot, &p);
}

#[test]
fn l_shaped_corner_round_join_reaches_outer_corner() {
    let p = params();
    let slot = l_shape();
    let path = gen_default(&p, &slot);
    let r = path.trochoid_radius;
    let v = [30.0, 0.0];
    let out = [0.5f64.sqrt(), -(0.5f64.sqrt())];
    let reach = path
        .points
        .iter()
        .map(|q| (q[0] - v[0]) * out[0] + (q[1] - v[1]) * out[1])
        .fold(f64::MIN, f64::max);
    assert!(reach <= r + BOUND_TOL, "reach {reach} beyond round join");
    // The dwell loop at the vertex sweeps the round join up to chord sag.
    let sag_limit = r * (PI / path.segments_per_rev as f64).cos();
    assert!(
        reach >= sag_limit - 1e-9,
        "round join not swept: reach {reach}"
    );
}

#[test]
fn l_shaped_corner_engagement_bounded_by_straight_slot() {
    let p = params();
    let t = Trochoid::new(&p, &l_shape()).unwrap();
    let a = t.advance_per_rev();
    for d in t.loop_advances() {
        assert!(d <= a + 1e-12, "loop advance {d} > {a}");
    }
    let straight_eng = engagement_angle(t.tool_radius(), t.radius(), a);
    let corner_eng = t.max_radial_engagement();
    assert!(corner_eng <= straight_eng + 1e-12);
    // Straight legs are longer than one advance, so the bound is attained.
    assert!((corner_eng - straight_eng).abs() < 1e-9);
}

#[test]
fn stepover_progression_is_uniform_and_ends_at_slot_end() {
    let p = TrochoidParams {
        stepover: 2.2,
        ..params()
    };
    let t = Trochoid::new(&p, &straight()).unwrap();
    let path = t.generate(&TrochoidOptions::default()).unwrap();
    let n = path.segments_per_rev;
    let a = path.advance_per_rev;
    // Dwell loop at each end plus whole advancing revolutions.
    let advance_revs = path.revolutions - 2;
    assert_eq!(advance_revs, (50.0f64 / 2.2).ceil() as usize);
    assert!(a <= p.stepover && a > p.stepover * (advance_revs as f64 - 1.0) / advance_revs as f64);
    assert!((a * advance_revs as f64 - 50.0).abs() < 1e-9);
    // Start dwell: revolution 1 starts where revolution 0 started.
    assert_eq!(path.points[0], path.points[n]);
    for k in 2..=advance_revs + 1 {
        let prev = path.points[(k - 1) * n];
        let cur = path.points[k * n];
        assert!((cur[0] - prev[0] - a).abs() < 1e-9, "rev {k} step");
        assert!((cur[1] - prev[1]).abs() < 1e-12);
    }
    let ranges = t.revolution_ranges();
    assert_eq!(ranges.first(), Some(&[0.0, 0.0]));
    assert_eq!(ranges.last(), Some(&[50.0, 50.0]));
    for w in ranges.windows(2) {
        assert_eq!(w[0][1], w[1][0], "revolutions must chain");
        assert!(w[1][1] - w[1][0] <= p.stepover);
    }
    // Final dwell loop is centred on the slot end and closes on itself.
    let last = *path.points.last().unwrap();
    assert!((last[0] - (50.0 + path.trochoid_radius)).abs() < 1e-9);
    assert_eq!(path.points.len(), path.revolutions * n + 1);
}

#[test]
fn path_is_continuous_within_stepover() {
    for (stepover, slot_width) in [(2.0, 16.0), (0.5, 30.0), (5.0, 10.5), (0.05, 14.0)] {
        let p = TrochoidParams {
            stepover,
            slot_width,
            arc_segments_per_rev: MIN_ARC_SEGMENTS_PER_REV,
            ..params()
        };
        for slot in [straight(), l_shape()] {
            let path = gen_default(&p, &slot);
            let gap = max_gap(&path);
            assert!(gap <= stepover + 1e-9, "gap {gap} > stepover {stepover}");
        }
    }
}

#[test]
fn segments_per_rev_raised_when_needed_for_continuity() {
    let p = TrochoidParams {
        stepover: 0.5,
        slot_width: 30.0,
        arc_segments_per_rev: 8,
        ..params()
    };
    let t = Trochoid::new(&p, &straight()).unwrap();
    let r = t.radius();
    assert!(t.segments_per_rev() as f64 >= 1.0 + TAU * r / p.stepover);
    let p2 = TrochoidParams {
        arc_segments_per_rev: 400,
        ..p
    };
    assert_eq!(
        Trochoid::new(&p2, &straight()).unwrap().segments_per_rev(),
        400
    );
}

// ---- engagement ---------------------------------------------------------

#[test]
fn engagement_analytic_matches_sampled() {
    for (stepover, slot_width) in [(2.0, 16.0), (1.0, 20.0), (5.0, 24.0), (0.4, 12.0)] {
        let p = TrochoidParams {
            stepover,
            slot_width,
            ..params()
        };
        for slot in [straight(), l_shape()] {
            let t = Trochoid::new(&p, &slot).unwrap();
            let analytic = t.max_radial_engagement();
            let sampled = t.sampled_radial_engagement(360, 1440);
            assert!(
                (analytic - sampled).abs() < 0.01,
                "analytic {analytic} vs sampled {sampled}"
            );
        }
    }
}

#[test]
fn engagement_angle_is_monotonic_and_zero_without_advance() {
    assert_eq!(engagement_angle(5.0, 3.0, 0.0), 0.0);
    let mut prev = 0.0;
    for i in 1..=50 {
        let d = 5.0 * f64::from(i) / 50.0;
        let e = engagement_angle(5.0, 3.0, d);
        assert!(e > prev && e <= PI, "engagement not increasing at d = {d}");
        prev = e;
    }
    // A vanishing trochoid radius is full slotting: half the tool engaged.
    let limit = engagement_angle(5.0, 1e-9, 2.5);
    assert!((limit - PI).abs() < 1e-6, "limit {limit}");
    assert!(engagement_angle(f64::NAN, 3.0, 1.0).is_nan());
    assert!(engagement_angle(5.0, 3.0, -1.0).is_nan());
    assert!(engagement_angle(0.0, 3.0, 1.0).is_nan());
}

#[test]
fn engagement_angle_is_the_maximum_over_loop_positions() {
    for (r, d) in [(3.0, 2.0), (7.5, 1.0), (0.5, 4.5), (12.0, 5.0)] {
        let max = engagement_angle(5.0, r, d);
        let mut grid_max = 0.0f64;
        for j in 0..20_000 {
            let beta = TAU * f64::from(j) / 20_000.0;
            let e = engagement_angle_at(5.0, r, d, beta);
            assert!(e <= max + 1e-9, "position {beta} exceeds maximum");
            grid_max = grid_max.max(e);
        }
        assert!(max - grid_max < 1e-3);
    }
    // At the outermost loop position the arc is symmetric about the tool
    // radial, so exactly the closed-form half angle is engaged.
    let (r, big_r, d) = (3.0f64, 5.0f64, 2.0f64);
    let e = r + d;
    let half = (((r + big_r).powi(2) - e * e - big_r * big_r) / (2.0 * big_r * e)).acos();
    assert!((engagement_angle_at(big_r, r, d, 0.0) - half).abs() < 1e-12);
    assert!(engagement_angle_at(big_r, r, d, f64::NAN).is_nan());
}

#[test]
fn engagement_cap_exceeded_is_rejected() {
    let p = params();
    let eng = max_radial_engagement(&p, &straight()).unwrap();
    let cap = eng * 0.9;
    let opts = TrochoidOptions {
        max_engagement: Some(cap),
        ..TrochoidOptions::default()
    };
    match generate_trochoidal(&p, &straight(), &opts) {
        Err(TrochoidError::EngagementExceeded { angle, cap: c }) => {
            assert_eq!(angle, eng);
            assert_eq!(c, cap);
        }
        other => panic!("expected EngagementExceeded, got {other:?}"),
    }
    assert!(matches!(
        check_radial_engagement(&p, &straight(), cap),
        Err(TrochoidError::EngagementExceeded { .. })
    ));
}

#[test]
fn engagement_cap_satisfied_is_guaranteed() {
    let p = params();
    let cap = 1.6;
    let opts = TrochoidOptions {
        max_engagement: Some(cap),
        ..TrochoidOptions::default()
    };
    let path = generate_trochoidal(&p, &l_shape(), &opts).unwrap();
    assert!(path.max_engagement <= cap);
    let checked = check_radial_engagement(&p, &l_shape(), cap).unwrap();
    assert_eq!(checked, path.max_engagement);
    // Smaller stepover lowers engagement.
    let fine = TrochoidParams { stepover: 0.5, ..p };
    assert!(max_radial_engagement(&fine, &l_shape()).unwrap() < checked);
}

// ---- direction ----------------------------------------------------------

#[test]
fn climb_and_conventional_are_mirror_images() {
    let climb = params();
    let conv = TrochoidParams {
        climb: false,
        ..climb
    };
    let a = gen_default(&climb, &straight());
    let b = gen_default(&conv, &straight());
    assert_eq!(a.points.len(), b.points.len());
    for (p, q) in a.points.iter().zip(&b.points) {
        assert_eq!(p[0], q[0]);
        assert_eq!(p[1], -q[1]);
    }

    // Diagonal slot: mirror about the centreline line.
    let slot = SlotPath::line([1.0, 2.0], [31.0, 18.0]);
    let a = gen_default(&climb, &slot);
    let b = gen_default(&conv, &slot);
    let d = [30.0 / 34.0, 16.0 / 34.0];
    for (p, q) in a.points.iter().zip(&b.points) {
        let v = [p[0] - 1.0, p[1] - 2.0];
        let along = v[0] * d[0] + v[1] * d[1];
        let m = [
            1.0 + 2.0 * along * d[0] - v[0],
            2.0 + 2.0 * along * d[1] - v[1],
        ];
        assert!((m[0] - q[0]).abs() < 1e-9 && (m[1] - q[1]).abs() < 1e-9);
    }
}

#[test]
fn climb_turns_ccw_and_conventional_turns_cw() {
    for climb in [true, false] {
        let p = TrochoidParams { climb, ..params() };
        for slot in [straight(), l_shape()] {
            let path = gen_default(&p, &slot);
            assert_eq!(path.climb, climb);
            let sign = if climb { 1.0 } else { -1.0 };
            for w in path.points.windows(3) {
                let e1 = [w[1][0] - w[0][0], w[1][1] - w[0][1]];
                let e2 = [w[2][0] - w[1][0], w[2][1] - w[1][1]];
                let turn = e1[0] * e2[1] - e1[1] * e2[0];
                assert!(sign * turn > 0.0, "inconsistent turn {turn} climb={climb}");
            }
        }
    }
}

// ---- arc fitting --------------------------------------------------------

fn assert_arcs_within(path: &TrochoidPath, t: &Trochoid, tol: f64) {
    assert!(!path.arcs.is_empty());
    let mut prev_end = 0;
    for arc in &path.arcs {
        assert!(arc.start_index >= prev_end && arc.end_index >= arc.start_index + 2);
        prev_end = arc.end_index;
        assert_eq!(arc.ccw, path.climb);
        assert_eq!(arc.gcode_word(), if path.climb { "G3" } else { "G2" });
        assert!(arc.sweep > 0.0 && arc.sweep <= PI);
        let c = arc.center;
        let dev = |p: [f64; 2]| ((p[0] - c[0]).hypot(p[1] - c[1]) - arc.radius).abs();
        for p in &path.points[arc.start_index..=arc.end_index] {
            assert!(dev(xy(*p)) <= tol + 1e-12);
        }
        for i in arc.start_index..arc.end_index {
            let mid = 0.5 * (t.param_at_index(i) + t.param_at_index(i + 1));
            assert!(dev(t.eval(mid)) <= tol + 1e-12, "true curve off arc");
        }
    }
}

#[test]
fn arc_fit_respects_chord_tolerance() {
    for climb in [true, false] {
        let p = TrochoidParams { climb, ..params() };
        for slot in [straight(), l_shape()] {
            let t = Trochoid::new(&p, &slot).unwrap();
            let tol = 0.01;
            let path = t
                .generate(&TrochoidOptions {
                    arc_tolerance: Some(tol),
                    ..TrochoidOptions::default()
                })
                .unwrap();
            assert_arcs_within(&path, &t, tol);
        }
    }
}

#[test]
fn looser_arc_tolerance_gives_fewer_longer_arcs() {
    let p = params();
    let t = Trochoid::new(&p, &straight()).unwrap();
    let fit = |tol: f64| {
        t.generate(&TrochoidOptions {
            arc_tolerance: Some(tol),
            ..TrochoidOptions::default()
        })
        .unwrap()
    };
    let tight = fit(0.001);
    let loose = fit(0.05);
    assert_arcs_within(&tight, &t, 0.001);
    assert_arcs_within(&loose, &t, 0.05);
    assert!(loose.arcs.len() < tight.arcs.len());
    let covered: usize = loose.arcs.iter().map(|a| a.end_index - a.start_index).sum();
    assert!(covered * 2 > loose.points.len(), "arcs cover too little");
    // Without a tolerance no arcs are produced and the points are identical.
    let plain = gen_default(&p, &straight());
    assert!(plain.arcs.is_empty());
    assert_eq!(plain.points, loose.points);
}

// ---- rejection cases ----------------------------------------------------

#[test]
fn rejects_tool_not_smaller_than_slot() {
    for slot_width in [10.0, 9.0] {
        let p = TrochoidParams {
            slot_width,
            ..params()
        };
        assert!(matches!(
            Trochoid::new(&p, &straight()),
            Err(TrochoidError::ToolNotSmallerThanSlot { .. })
        ));
    }
}

#[test]
fn rejects_invalid_stepover() {
    for stepover in [0.0, -1.0, 5.000_001, 20.0] {
        let p = TrochoidParams {
            stepover,
            ..params()
        };
        assert!(matches!(
            generate_trochoidal(&p, &straight(), &TrochoidOptions::default()),
            Err(TrochoidError::InvalidStepover { max, .. }) if max == 5.0
        ));
    }
    // Exactly half the tool diameter is accepted.
    let p = TrochoidParams {
        stepover: 5.0,
        ..params()
    };
    assert!(Trochoid::new(&p, &straight()).is_ok());
}

#[test]
fn rejects_non_finite_parameters() {
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let cases = [
            (
                "tool_diameter",
                TrochoidParams {
                    tool_diameter: bad,
                    ..params()
                },
            ),
            (
                "slot_width",
                TrochoidParams {
                    slot_width: bad,
                    ..params()
                },
            ),
            (
                "stepover",
                TrochoidParams {
                    stepover: bad,
                    ..params()
                },
            ),
            (
                "feed_xy",
                TrochoidParams {
                    feed_xy: bad,
                    ..params()
                },
            ),
        ];
        for (name, p) in cases {
            assert_eq!(
                Trochoid::new(&p, &straight()).unwrap_err(),
                TrochoidError::NonFinite { field: name }
            );
        }
    }
}

#[test]
fn rejects_non_positive_tool_and_feed() {
    let p = TrochoidParams {
        tool_diameter: 0.0,
        ..params()
    };
    assert!(matches!(
        Trochoid::new(&p, &straight()),
        Err(TrochoidError::NonPositiveToolDiameter { .. })
    ));
    for feed_xy in [0.0, -5.0] {
        let p = TrochoidParams {
            feed_xy,
            ..params()
        };
        assert!(matches!(
            Trochoid::new(&p, &straight()),
            Err(TrochoidError::NonPositiveFeed { .. })
        ));
    }
}

#[test]
fn rejects_too_few_segments_per_rev() {
    for n in [0, 1, 7] {
        let p = TrochoidParams {
            arc_segments_per_rev: n,
            ..params()
        };
        assert_eq!(
            Trochoid::new(&p, &straight()).unwrap_err(),
            TrochoidError::TooFewSegments { got: n, min: 8 }
        );
    }
    let p = TrochoidParams {
        arc_segments_per_rev: 8,
        ..params()
    };
    assert!(Trochoid::new(&p, &straight()).is_ok());
}

#[test]
fn rejects_polylines_with_fewer_than_two_points() {
    for pts in [vec![], vec![[1.0, 2.0]]] {
        let got = pts.len();
        assert_eq!(
            Trochoid::new(&params(), &SlotPath::polyline(pts)).unwrap_err(),
            TrochoidError::TooFewPoints { got }
        );
    }
}

#[test]
fn rejects_zero_length_segments() {
    let slot = SlotPath::polyline(vec![[0.0, 0.0], [10.0, 0.0], [10.0, 0.0], [10.0, 5.0]]);
    assert_eq!(
        Trochoid::new(&params(), &slot).unwrap_err(),
        TrochoidError::ZeroLengthSegment { index: 1 }
    );
    let slot = SlotPath::line([3.0, 3.0], [3.0, 3.0]);
    assert_eq!(
        Trochoid::new(&params(), &slot).unwrap_err(),
        TrochoidError::ZeroLengthSegment { index: 0 }
    );
}

#[test]
fn rejects_non_finite_centreline() {
    for bad in [f64::NAN, f64::INFINITY] {
        let slot = SlotPath::polyline(vec![[0.0, 0.0], [bad, 1.0]]);
        assert!(matches!(
            Trochoid::new(&params(), &slot),
            Err(TrochoidError::NonFinite { .. })
        ));
    }
    // Finite coordinates whose distance overflows also fail closed.
    let slot = SlotPath::line([-f64::MAX, 0.0], [f64::MAX, 0.0]);
    assert!(matches!(
        Trochoid::new(&params(), &slot),
        Err(TrochoidError::NonFinite { .. })
    ));
}

#[test]
fn rejects_invalid_options() {
    let t = Trochoid::new(&params(), &straight()).unwrap();
    let base = TrochoidOptions::default();
    let cases = [
        TrochoidOptions {
            z: f64::NAN,
            ..base
        },
        TrochoidOptions {
            arc_tolerance: Some(0.0),
            ..base
        },
        TrochoidOptions {
            arc_tolerance: Some(-0.1),
            ..base
        },
        TrochoidOptions {
            arc_tolerance: Some(f64::INFINITY),
            ..base
        },
        TrochoidOptions {
            max_engagement: Some(0.0),
            ..base
        },
        TrochoidOptions {
            max_engagement: Some(4.0),
            ..base
        },
        TrochoidOptions {
            max_engagement: Some(f64::NAN),
            ..base
        },
    ];
    for opts in cases {
        assert!(t.generate(&opts).is_err(), "{opts:?} accepted");
    }
    assert!(matches!(
        check_radial_engagement(&params(), &straight(), -1.0),
        Err(TrochoidError::InvalidEngagementCap { .. })
    ));
}

#[test]
fn rejects_paths_exceeding_point_limit() {
    let p = TrochoidParams {
        stepover: 1e-3,
        ..params()
    };
    let slot = SlotPath::line([0.0, 0.0], [1e6, 0.0]);
    match Trochoid::new(&p, &slot) {
        Err(TrochoidError::TooManyPoints { required, max }) => {
            assert_eq!(max, MAX_TROCHOID_POINTS);
            assert!(required > max as f64);
        }
        other => panic!("expected TooManyPoints, got {other:?}"),
    }
    let errors = [
        TrochoidError::TooManyPoints {
            required: 1e12,
            max: MAX_TROCHOID_POINTS,
        },
        TrochoidError::ZeroLengthSegment { index: 3 },
    ];
    for e in errors {
        assert!(!e.to_string().is_empty());
    }
}

// ---- determinism and metadata -------------------------------------------

#[test]
fn deterministic_point_count_and_checksum() {
    let p = params();
    let a = gen_default(&p, &l_shape());
    let b = gen_default(&p, &l_shape());
    assert_eq!(a, b);
    // Two 30-long legs at stepover 2 -> 30 advancing revolutions + 3 vertex dwells.
    assert_eq!(a.revolutions, 33);
    assert_eq!(a.segments_per_rev, 36);
    assert_eq!(a.points.len(), 33 * 36 + 1);
    assert_eq!(checksum(&a), checksum(&b));
    assert_eq!(checksum(&a), CHECKSUM_L_SHAPE);

    let s = gen_default(&p, &straight());
    assert_eq!(s.points.len(), 27 * 36 + 1);
    assert_eq!(checksum(&s), CHECKSUM_STRAIGHT);
}

const CHECKSUM_L_SHAPE: u64 = 8_335_862_483_644_833_262;
const CHECKSUM_STRAIGHT: u64 = 5_681_468_275_241_210_346;

#[test]
fn z_height_and_cycle_time_are_reported() {
    let p = params();
    let path = generate_trochoidal(
        &p,
        &straight(),
        &TrochoidOptions {
            z: -2.5,
            ..TrochoidOptions::default()
        },
    )
    .unwrap();
    assert!(path.points.iter().all(|q| q[2] == -2.5));
    let len = path.length();
    // Each loop is roughly a circle of radius r.
    let approx = path.revolutions as f64 * TAU * path.trochoid_radius;
    assert!(len > 0.8 * approx && len < 1.5 * approx, "length {len}");
    assert!((path.cycle_time_min() - len / p.feed_xy).abs() < 1e-12);
}

// HR-G2305 blocker 1: unscaled squaring overflowed/underflowed to NaN, which
// `f64::max` swallowed to 0.0 and let `max_engagement` caps pass.

#[test]
fn engagement_angle_at_is_scale_invariant_for_huge_and_tiny_inputs() {
    for beta in [0.0, 0.3, 1.0, 1.7, 2.5, 4.0] {
        let base = engagement_angle_at(5.0, 3.0, 2.0, beta);
        assert!(base.is_finite());
        for scale in [1e200, 1e-170, 1e-300] {
            let v = engagement_angle_at(5.0 * scale, 3.0 * scale, 2.0 * scale, beta);
            assert!(
                (v - base).abs() < 1e-12,
                "beta {beta} scale {scale}: {v} vs {base}"
            );
        }
    }
    let base = engagement_angle(5.0, 3.0, 2.0);
    assert!(base > 0.0);
    for scale in [1e200, 1e-170] {
        let v = engagement_angle(5.0 * scale, 3.0 * scale, 2.0 * scale);
        assert!((v - base).abs() < 1e-12, "scale {scale}: {v} vs {base}");
    }
}

#[test]
fn huge_scale_engagement_matches_unit_scale_and_cap_fails_closed() {
    let scale = 1e199;
    let mut p = params();
    p.tool_diameter *= scale;
    p.slot_width *= scale;
    p.stepover *= scale;
    let slot = SlotPath::line([0.0, 0.0], [50.0 * scale, 0.0]);
    let base = max_radial_engagement(&params(), &straight()).unwrap();
    let huge = max_radial_engagement(&p, &slot).unwrap();
    assert!(base > 0.5);
    assert!((huge - base).abs() < 1e-9, "{huge} vs {base}");

    let options = TrochoidOptions {
        max_engagement: Some(0.5),
        ..TrochoidOptions::default()
    };
    match generate_trochoidal(&p, &slot, &options).unwrap_err() {
        TrochoidError::EngagementExceeded { angle, cap } => {
            assert_eq!(cap, 0.5);
            assert!((angle - base).abs() < 1e-9);
        }
        e => panic!("unexpected error {e:?}"),
    }
    match check_radial_engagement(&p, &slot, 0.5).unwrap_err() {
        TrochoidError::EngagementExceeded { angle, .. } => assert!((angle - base).abs() < 1e-9),
        e => panic!("unexpected error {e:?}"),
    }
    let path = generate_trochoidal(&p, &slot, &TrochoidOptions::default()).unwrap();
    assert!((path.max_engagement - base).abs() < 1e-9);
    assert!(path.points.iter().flatten().all(|v| v.is_finite()));
}

#[test]
fn overflowing_engagement_inputs_propagate_nan_not_zero() {
    // rho = trochoid + tool overflows to infinity: the result must be NaN
    // (which callers reject), never a silently swallowed 0.0.
    assert!(engagement_angle_at(f64::MAX, f64::MAX, f64::MAX, 0.0).is_nan());
    assert!(engagement_angle(f64::MAX, f64::MAX, f64::MAX).is_nan());
    assert!(engagement_angle(-1.0, 3.0, 2.0).is_nan());
}

// HR-G2305 blocker 2: a segment too short to advance the cumulative arc
// length was silently skipped and produced NaN points.

#[test]
fn rejects_segment_lost_to_cumulative_precision() {
    let p = TrochoidParams {
        tool_diameter: 2e15,
        slot_width: 4e15,
        stepover: 1e15,
        ..params()
    };
    let slot = SlotPath::polyline(vec![[0.0, 0.0], [1e16, 0.0], [1e16, 1.0]]);
    assert_eq!(
        Trochoid::new(&p, &slot).unwrap_err(),
        TrochoidError::SegmentBelowPrecision { index: 1 }
    );
    assert_eq!(
        generate_trochoidal(&p, &slot, &TrochoidOptions::default()).unwrap_err(),
        TrochoidError::SegmentBelowPrecision { index: 1 }
    );
    assert!(
        TrochoidError::SegmentBelowPrecision { index: 1 }
            .to_string()
            .contains("segment 1")
    );
}
