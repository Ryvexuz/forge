use std::f64::consts::{FRAC_PI_2, PI, TAU};

use cam::arc_fit::{ArcFitError, ArcFitParams, MAX_ARC_SWEEP, Pt, Seg, circle_through, fit_arcs};

/// Tolerance for [`s_curve`]: above its chord sagitta (~0.0054), below the
/// deviation of the first point past the inflection (~0.04).
const S_TOL: f64 = 0.01;
/// Tolerance for [`line_arc_line`]: above the arc's chord sagitta (~0.0017),
/// below the lead-in line's miss of the first arc point (~0.0067).
const LAL_TOL: f64 = 0.003;

fn params(tolerance: f64) -> ArcFitParams {
    ArcFitParams {
        tolerance,
        min_radius: 0.0,
        max_radius: 1_000.0,
        min_points: 3,
    }
}

/// `steps + 1` points on the circle around `c` from angle `a0` to `a1`.
fn arc_pts(c: Pt, r: f64, a0: f64, a1: f64, steps: usize) -> Vec<Pt> {
    (0..=steps)
        .map(|k| {
            let a = a0 + (a1 - a0) * k as f64 / steps as f64;
            Pt::new(c.x + r * a.cos(), c.y + r * a.sin())
        })
        .collect()
}

fn line_pts(a: Pt, b: Pt, steps: usize) -> Vec<Pt> {
    (0..=steps)
        .map(|k| {
            let t = k as f64 / steps as f64;
            Pt::new(a.x + (b.x - a.x) * t, a.y + (b.y - a.y) * t)
        })
        .collect()
}

/// Appends `more` to `path`, skipping `more[0]` when it repeats the last point.
fn join(mut path: Vec<Pt>, more: Vec<Pt>) -> Vec<Pt> {
    let skip = usize::from(path.last() == more.first());
    path.extend(more.into_iter().skip(skip));
    path
}

fn poly_len(pts: &[Pt]) -> f64 {
    pts.windows(2).map(|w| w[0].dist(w[1])).sum()
}

fn total_len(segs: &[Seg]) -> f64 {
    segs.iter().map(Seg::length).sum()
}

fn arcs(segs: &[Seg]) -> Vec<Seg> {
    segs.iter()
        .copied()
        .filter(|s| matches!(s, Seg::Arc { .. }))
        .collect()
}

fn ccw_flags(segs: &[Seg]) -> Vec<bool> {
    segs.iter()
        .filter_map(|s| match *s {
            Seg::Arc { ccw, .. } => Some(ccw),
            Seg::Line { .. } => None,
        })
        .collect()
}

fn dist_point_segment(p: Pt, a: Pt, b: Pt) -> f64 {
    let (abx, aby) = (b.x - a.x, b.y - a.y);
    let len2 = abx * abx + aby * aby;
    let t = if len2 == 0.0 {
        0.0
    } else {
        (((p.x - a.x) * abx + (p.y - a.y) * aby) / len2).clamp(0.0, 1.0)
    };
    (p.x - a.x - abx * t).hypot(p.y - a.y - aby * t)
}

/// Distance from `p` to the output path, sampling every segment densely.
fn dist_to_path(p: Pt, segs: &[Seg]) -> f64 {
    const SAMPLES: usize = 4096;
    let mut best = f64::INFINITY;
    for s in segs {
        let mut prev = s.point_at(0.0);
        for k in 1..=SAMPLES {
            let cur = s.point_at(k as f64 / SAMPLES as f64);
            best = best.min(dist_point_segment(p, prev, cur));
            prev = cur;
        }
    }
    best
}

fn assert_continuous(input: &[Pt], segs: &[Seg]) {
    assert!(!segs.is_empty());
    assert_eq!(
        segs[0].from(),
        input[0],
        "path must start at first input point"
    );
    assert_eq!(
        segs[segs.len() - 1].to(),
        input[input.len() - 1],
        "path must end at last input point"
    );
    for w in segs.windows(2) {
        assert_eq!(w[0].to(), w[1].from(), "segments must join exactly");
    }
}

fn assert_within_tolerance(input: &[Pt], segs: &[Seg], tol: f64) {
    for (k, &p) in input.iter().enumerate() {
        let d = dist_to_path(p, segs);
        assert!(
            d <= tol + 1e-9,
            "point {k} {p:?} is {d} from path (tol {tol})"
        );
    }
}

fn assert_sweeps_bounded(segs: &[Seg]) {
    for s in segs {
        if let Seg::Arc { .. } = s {
            let sweep = s.sweep();
            assert!(sweep > 0.0 && sweep < TAU, "sweep {sweep}");
            assert!(sweep <= MAX_ARC_SWEEP + 1e-9, "sweep {sweep}");
        }
    }
}

/// Deterministic noise in `[-amp, amp]` from a small LCG.
fn noise(seed: &mut u64, amp: f64) -> f64 {
    *seed = seed
        .wrapping_mul(6_364_136_223_846_793_005)
        .wrapping_add(1_442_695_040_888_963_407);
    let unit = (*seed >> 11) as f64 / (1_u64 << 53) as f64;
    (unit * 2.0 - 1.0) * amp
}

fn noisy_circle(r: f64, steps: usize, amp: f64) -> Vec<Pt> {
    let mut seed = 0x5eed_u64;
    let mut pts: Vec<Pt> = (0..steps)
        .map(|k| {
            let a = TAU * k as f64 / steps as f64;
            let rr = r + noise(&mut seed, amp);
            Pt::new(rr * a.cos(), rr * a.sin())
        })
        .collect();
    pts.push(pts[0]);
    pts
}

fn s_curve() -> Vec<Pt> {
    // CCW quarter around (0,10) from (0,0) to (10,10), then CW quarter around
    // (20,10) from (10,10) to (20,20); tangent-continuous at (10,10).
    let first = arc_pts(Pt::new(0.0, 10.0), 10.0, -FRAC_PI_2, 0.0, 24);
    let mut second = arc_pts(Pt::new(20.0, 10.0), 10.0, PI, FRAC_PI_2, 24);
    second[0] = first[first.len() - 1];
    join(first, second)
}

fn line_arc_line() -> Vec<Pt> {
    let lead = line_pts(Pt::new(-10.0, 0.0), Pt::new(0.0, 0.0), 10);
    let mut arc = arc_pts(Pt::new(0.0, 5.0), 5.0, -FRAC_PI_2, 0.0, 30);
    arc[0] = Pt::new(0.0, 0.0);
    let end = arc[arc.len() - 1];
    let tail = line_pts(end, Pt::new(end.x, end.y + 10.0), 10);
    join(join(lead, arc), tail)
}

#[test]
fn circle_through_known_triangle() {
    let (c, r) = circle_through(Pt::new(0.0, 0.0), Pt::new(2.0, 0.0), Pt::new(0.0, 2.0))
        .expect("non-collinear triangle");
    assert!(
        (c.x - 1.0).abs() < 1e-12 && (c.y - 1.0).abs() < 1e-12,
        "{c:?}"
    );
    assert!((r - 2.0_f64.sqrt()).abs() < 1e-12);

    let center = Pt::new(-7.5, 3.25);
    let pts = arc_pts(center, 4.0, 0.3, 2.9, 2);
    let (c, r) = circle_through(pts[0], pts[1], pts[2]).expect("points on a circle");
    assert!(c.dist(center) < 1e-12 && (r - 4.0).abs() < 1e-12);
}

#[test]
fn circle_through_collinear_is_none() {
    let a = Pt::new(0.0, 0.0);
    assert_eq!(
        circle_through(a, Pt::new(1.0, 1.0), Pt::new(3.0, 3.0)),
        None
    );
    assert_eq!(circle_through(a, a, Pt::new(1.0, 0.0)), None);
    assert_eq!(
        circle_through(a, Pt::new(1.0, 0.0), Pt::new(1.0, 0.0)),
        None
    );
    assert_eq!(
        circle_through(a, Pt::new(f64::NAN, 0.0), Pt::new(0.0, 1.0)),
        None
    );
    // Large coordinates that are collinear up to rounding stay None.
    let big = 1e9;
    assert_eq!(
        circle_through(
            Pt::new(big, big),
            Pt::new(big + 1.0, big + 1.0),
            Pt::new(big + 2.0, big + 2.0)
        ),
        None
    );
}

#[test]
fn straight_polyline_gives_one_line() {
    let input = vec![
        Pt::new(0.0, 0.0),
        Pt::new(0.5, 0.25),
        Pt::new(2.0, 1.0),
        Pt::new(2.1, 1.05),
        Pt::new(7.0, 3.5),
        Pt::new(10.0, 5.0),
    ];
    let segs = fit_arcs(&input, &params(1e-3)).unwrap();
    assert_eq!(
        segs,
        vec![Seg::Line {
            from: input[0],
            to: input[5]
        }]
    );
}

#[test]
fn quarter_arc_gives_one_arc_with_exact_center() {
    let center = Pt::new(3.0, -2.0);
    let input = arc_pts(center, 5.0, 0.0, FRAC_PI_2, 30);
    let segs = fit_arcs(&input, &params(0.005)).unwrap();
    assert_eq!(segs.len(), 1, "{segs:?}");
    match segs[0] {
        Seg::Arc {
            from,
            to,
            center: c,
            ccw,
        } => {
            assert_eq!(from, input[0]);
            assert_eq!(to, input[30]);
            assert!(c.dist(center) < 1e-9, "center {c:?}");
            assert!(ccw);
        }
        Seg::Line { .. } => panic!("expected an arc"),
    }
    assert!((segs[0].radius().unwrap() - 5.0).abs() < 1e-9);
    assert!((segs[0].length() - 5.0 * FRAC_PI_2).abs() < 1e-9);
}

#[test]
fn clockwise_quarter_arc_is_cw() {
    let input = arc_pts(Pt::new(0.0, 0.0), 2.0, FRAC_PI_2, 0.0, 16);
    let segs = fit_arcs(&input, &params(0.005)).unwrap();
    assert_eq!(segs.len(), 1);
    assert_eq!(ccw_flags(&segs), vec![false]);
    assert!(segs[0].to_gcode(3).starts_with("G2 "));
}

#[test]
fn full_circle_splits_into_at_least_two_arcs() {
    let mut input = arc_pts(Pt::new(1.0, 1.0), 10.0, 0.0, TAU, 72);
    input[72] = input[0];
    let segs = fit_arcs(&input, &params(0.02)).unwrap();
    let a = arcs(&segs);
    assert!(a.len() >= 2, "{segs:?}");
    assert_eq!(a.len(), segs.len(), "a sampled circle needs no lines");
    assert_continuous(&input, &segs);
    assert_sweeps_bounded(&segs);
    assert!((total_len(&segs) - TAU * 10.0).abs() < 1e-9);
}

#[test]
fn s_curve_gives_two_arcs_with_opposite_direction() {
    let input = s_curve();
    let segs = fit_arcs(&input, &params(S_TOL)).unwrap();
    assert_eq!(segs.len(), 2, "{segs:?}");
    assert_eq!(ccw_flags(&segs), vec![true, false]);
    assert_eq!(segs[0].to(), Pt::new(10.0, 10.0));
    assert_continuous(&input, &segs);
}

#[test]
fn mixed_line_arc_line() {
    let input = line_arc_line();
    let segs = fit_arcs(&input, &params(LAL_TOL)).unwrap();
    assert_eq!(segs.len(), 3, "{segs:?}");
    assert!(matches!(segs[0], Seg::Line { .. }));
    assert!(matches!(segs[1], Seg::Arc { ccw: true, .. }));
    assert!(matches!(segs[2], Seg::Line { .. }));
    assert_eq!(segs[0].to(), Pt::new(0.0, 0.0));
    let c = match segs[1] {
        Seg::Arc { center, .. } => center,
        Seg::Line { .. } => unreachable!(),
    };
    assert!(c.dist(Pt::new(0.0, 5.0)) < 1e-9, "{c:?}");
}

#[test]
fn output_is_continuous_and_keeps_endpoints() {
    for (input, tol) in [
        (line_arc_line(), LAL_TOL),
        (s_curve(), S_TOL),
        (noisy_circle(20.0, 120, 0.005), 0.02),
        (noisy_circle(20.0, 120, 0.005), 0.002),
    ] {
        let segs = fit_arcs(&input, &params(tol)).unwrap();
        assert_continuous(&input, &segs);
    }
}

#[test]
fn every_input_point_is_within_tolerance_of_output() {
    for (input, tol) in [
        (line_arc_line(), LAL_TOL),
        (s_curve(), S_TOL),
        (noisy_circle(20.0, 120, 0.005), 0.02),
        (noisy_circle(20.0, 120, 0.005), 0.002),
        (arc_pts(Pt::new(0.0, 0.0), 30.0, 0.0, PI, 40), 0.05),
    ] {
        let segs = fit_arcs(&input, &params(tol)).unwrap();
        assert_within_tolerance(&input, &segs, tol);
    }
}

#[test]
fn total_length_stays_within_tolerance_bound() {
    for (input, tol) in [
        (line_arc_line(), LAL_TOL),
        (s_curve(), S_TOL),
        (noisy_circle(20.0, 120, 0.005), 0.02),
        (noisy_circle(20.0, 120, 0.005), 0.002),
    ] {
        let segs = fit_arcs(&input, &params(tol)).unwrap();
        let bound = 2.0 * tol * (input.len() - 1) as f64;
        let diff = (total_len(&segs) - poly_len(&input)).abs();
        assert!(diff <= bound, "length diff {diff} > bound {bound}");
    }
}

#[test]
fn radius_above_max_falls_back_to_lines() {
    let input = arc_pts(Pt::new(0.0, 0.0), 50.0, 0.0, 0.5, 20);
    let mut p = params(0.01);
    assert_eq!(arcs(&fit_arcs(&input, &p).unwrap()).len(), 1);
    p.max_radius = 10.0;
    let segs = fit_arcs(&input, &p).unwrap();
    assert!(arcs(&segs).is_empty(), "{segs:?}");
    assert_continuous(&input, &segs);
    assert_within_tolerance(&input, &segs, p.tolerance);
}

#[test]
fn radius_below_min_falls_back_to_lines() {
    let input = arc_pts(Pt::new(2.0, 2.0), 0.5, 0.0, PI, 24);
    let mut p = params(0.003);
    assert!(!arcs(&fit_arcs(&input, &p).unwrap()).is_empty());
    p.min_radius = 1.0;
    let segs = fit_arcs(&input, &p).unwrap();
    assert!(arcs(&segs).is_empty(), "{segs:?}");
    assert_continuous(&input, &segs);
    assert_within_tolerance(&input, &segs, p.tolerance);
}

#[test]
fn min_points_rejects_short_arcs() {
    let input = arc_pts(Pt::new(0.0, 0.0), 5.0, 0.0, FRAC_PI_2, 3);
    let mut p = params(0.2);
    assert_eq!(arcs(&fit_arcs(&input, &p).unwrap()).len(), 1);
    p.min_points = 5;
    let segs = fit_arcs(&input, &p).unwrap();
    assert!(arcs(&segs).is_empty());
    assert_eq!(segs.len(), 3);
}

#[test]
fn consecutive_duplicates_are_dropped() {
    let clean = arc_pts(Pt::new(0.0, 0.0), 5.0, 0.0, FRAC_PI_2, 20);
    let dup: Vec<Pt> = clean.iter().flat_map(|&p| [p, p]).collect();
    let p = params(0.01);
    assert_eq!(fit_arcs(&dup, &p).unwrap(), fit_arcs(&clean, &p).unwrap());

    let two = [Pt::new(1.0, 1.0), Pt::new(1.0, 1.0), Pt::new(4.0, 5.0)];
    assert_eq!(
        fit_arcs(&two, &p).unwrap(),
        vec![Seg::Line {
            from: two[0],
            to: two[2]
        }]
    );
}

#[test]
fn gcode_golden_line() {
    let s = Seg::Line {
        from: Pt::new(0.0, 0.0),
        to: Pt::new(12.5, -3.0),
    };
    assert_eq!(s.to_gcode(3), "G1 X12.500 Y-3.000");
}

#[test]
fn gcode_golden_arcs_with_ij_relative_to_from() {
    let ccw = Seg::Arc {
        from: Pt::new(10.0, 0.0),
        to: Pt::new(0.0, 10.0),
        center: Pt::new(0.0, 0.0),
        ccw: true,
    };
    assert_eq!(ccw.to_gcode(3), "G3 X0.000 Y10.000 I-10.000 J0.000");
    let cw = Seg::Arc {
        from: Pt::new(1.0, 2.0),
        to: Pt::new(3.0, 4.0),
        center: Pt::new(3.0, 2.0),
        ccw: false,
    };
    assert_eq!(cw.to_gcode(4), "G2 X3.0000 Y4.0000 I2.0000 J0.0000");

    let input = arc_pts(Pt::new(0.0, 0.0), 10.0, 0.0, FRAC_PI_2, 18);
    let segs = fit_arcs(&input, &params(0.02)).unwrap();
    assert_eq!(segs.len(), 1);
    assert_eq!(segs[0].to_gcode(3), "G3 X0.000 Y10.000 I-10.000 J0.000");
}

#[test]
fn gcode_precision_formatting() {
    let s = Seg::Line {
        from: Pt::new(0.0, 0.0),
        to: Pt::new(1.23456, -0.00004),
    };
    assert_eq!(s.to_gcode(0), "G1 X1 Y0");
    assert_eq!(s.to_gcode(2), "G1 X1.23 Y0.00");
    assert_eq!(s.to_gcode(4), "G1 X1.2346 Y0.0000");
    assert_eq!(s.to_gcode(5), "G1 X1.23456 Y-0.00004");
    let neg_zero = Seg::Line {
        from: Pt::new(0.0, 0.0),
        to: Pt::new(-0.0, 2.0),
    };
    assert_eq!(neg_zero.to_gcode(1), "G1 X0.0 Y2.0");
}

#[test]
fn seg_length_and_sweep() {
    let line = Seg::Line {
        from: Pt::new(1.0, 1.0),
        to: Pt::new(4.0, 5.0),
    };
    assert_eq!(line.length(), 5.0);
    assert_eq!(line.sweep(), 0.0);
    let half = Seg::Arc {
        from: Pt::new(2.0, 0.0),
        to: Pt::new(-2.0, 0.0),
        center: Pt::new(0.0, 0.0),
        ccw: false,
    };
    assert!((half.length() - 2.0 * PI).abs() < 1e-12);
    let three_quarter = Seg::Arc {
        from: Pt::new(2.0, 0.0),
        to: Pt::new(0.0, 2.0),
        center: Pt::new(0.0, 0.0),
        ccw: false,
    };
    assert!((three_quarter.sweep() - 1.5 * PI).abs() < 1e-12);
    assert!((three_quarter.length() - 3.0 * PI).abs() < 1e-12);
}

#[test]
fn noisy_circle_tolerance_tuning() {
    let input = noisy_circle(20.0, 120, 0.005);
    let fine_tol = 0.002;
    let coarse_tol = 0.02;
    let fine = fit_arcs(&input, &params(fine_tol)).unwrap();
    let coarse = fit_arcs(&input, &params(coarse_tol)).unwrap();
    assert!(coarse.len() <= 4, "coarse: {} segments", coarse.len());
    assert!(arcs(&coarse).len() >= 2);
    assert!(fine.len() > coarse.len());
    for s in arcs(&coarse) {
        assert!((s.radius().unwrap() - 20.0).abs() < 0.02);
    }
    assert_within_tolerance(&input, &fine, fine_tol);
    assert_within_tolerance(&input, &coarse, coarse_tol);
    assert_sweeps_bounded(&coarse);
}

#[test]
fn error_too_few_points() {
    let p = params(1e-3);
    assert_eq!(fit_arcs(&[], &p), Err(ArcFitError::TooFewPoints));
    assert_eq!(
        fit_arcs(&[Pt::new(1.0, 2.0)], &p),
        Err(ArcFitError::TooFewPoints)
    );
    assert_eq!(
        fit_arcs(&[Pt::new(1.0, 2.0); 5], &p),
        Err(ArcFitError::TooFewPoints)
    );
}

#[test]
fn error_invalid_params() {
    let pts = [Pt::new(0.0, 0.0), Pt::new(1.0, 0.0)];
    let base = params(1e-3);
    let cases = [
        ArcFitParams {
            tolerance: 0.0,
            ..base
        },
        ArcFitParams {
            tolerance: -1.0,
            ..base
        },
        ArcFitParams {
            tolerance: f64::NAN,
            ..base
        },
        ArcFitParams {
            tolerance: f64::INFINITY,
            ..base
        },
        ArcFitParams {
            min_radius: 5.0,
            max_radius: 1.0,
            ..base
        },
        ArcFitParams {
            min_radius: -1.0,
            ..base
        },
        ArcFitParams {
            max_radius: f64::NAN,
            ..base
        },
        ArcFitParams {
            min_points: 2,
            ..base
        },
        ArcFitParams {
            min_points: 0,
            ..base
        },
    ];
    for c in cases {
        assert_eq!(fit_arcs(&pts, &c), Err(ArcFitError::InvalidParams), "{c:?}");
    }
    assert!(fit_arcs(&pts, &ArcFitParams::default()).is_ok());
}

#[test]
fn error_non_finite() {
    let p = params(1e-3);
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let pts = [Pt::new(0.0, 0.0), Pt::new(bad, 1.0), Pt::new(2.0, 2.0)];
        assert_eq!(fit_arcs(&pts, &p), Err(ArcFitError::NonFinite));
        let pts = [Pt::new(0.0, bad)];
        assert_eq!(fit_arcs(&pts, &p), Err(ArcFitError::NonFinite));
    }
    assert!(!ArcFitError::NonFinite.to_string().is_empty());
}

#[test]
fn fitting_is_deterministic() {
    let input = noisy_circle(20.0, 120, 0.005);
    let p = params(0.02);
    let a = fit_arcs(&input, &p).unwrap();
    for _ in 0..3 {
        let b = fit_arcs(&input, &p).unwrap();
        assert_eq!(a, b);
        let ga: Vec<String> = a.iter().map(|s| s.to_gcode(4)).collect();
        let gb: Vec<String> = b.iter().map(|s| s.to_gcode(4)).collect();
        assert_eq!(ga, gb);
    }
}

#[test]
fn reversed_input_reverses_ccw_flags() {
    for (input, tol) in [(s_curve(), S_TOL), (line_arc_line(), LAL_TOL)] {
        let p = params(tol);
        let fwd = fit_arcs(&input, &p).unwrap();
        let rev_in: Vec<Pt> = input.iter().rev().copied().collect();
        let rev = fit_arcs(&rev_in, &p).unwrap();
        assert_eq!(fwd.len(), rev.len());
        assert!(!ccw_flags(&fwd).is_empty(), "{fwd:?}");
        let mut expected: Vec<bool> = ccw_flags(&fwd).into_iter().map(|c| !c).collect();
        expected.reverse();
        assert_eq!(ccw_flags(&rev), expected);
        for (f, r) in fwd.iter().zip(rev.iter().rev()) {
            assert_eq!(f.from(), r.to());
            assert_eq!(f.to(), r.from());
        }
    }
}

#[test]
fn direction_reversal_splits_arcs() {
    let out = arc_pts(Pt::new(0.0, 0.0), 5.0, 0.0, FRAC_PI_2, 20);
    let back: Vec<Pt> = out.iter().rev().copied().collect();
    let input = join(out, back);
    let segs = fit_arcs(&input, &params(0.01)).unwrap();
    assert_eq!(segs.len(), 2, "{segs:?}");
    assert_eq!(ccw_flags(&segs), vec![true, false]);
    assert_eq!(segs[0].to(), Pt::new(5.0 * FRAC_PI_2.cos(), 5.0));
    assert_continuous(&input, &segs);
}

#[test]
fn arcs_never_reach_a_full_turn() {
    let mut input = arc_pts(Pt::new(0.0, 0.0), 3.0, 0.0, 2.0 * TAU, 200);
    input.push(Pt::new(0.0, 0.0));
    let segs = fit_arcs(&input, &params(0.003)).unwrap();
    assert!(arcs(&segs).len() >= 4);
    assert_sweeps_bounded(&segs);
    assert_continuous(&input, &segs);
    assert_within_tolerance(&input, &segs, 0.003);
}

// --- HR-G2906 regressions -------------------------------------------------

fn lines_only(segs: &[Seg]) -> bool {
    segs.iter().all(|s| matches!(s, Seg::Line { .. }))
}

#[test]
fn huge_triangle_is_not_collapsed_into_one_line() {
    // |ab|^2 overflows to inf here; the old projection produced NaN and the
    // NaN distance slipped past the tolerance test.
    let input = [
        Pt::new(0.0, 0.0),
        Pt::new(5e199, 5e199),
        Pt::new(1e200, 0.0),
    ];
    let segs = fit_arcs(&input, &params(0.001)).unwrap();
    assert_eq!(segs.len(), 2, "{segs:?}");
    assert!(lines_only(&segs), "{segs:?}");
    assert_continuous(&input, &segs);
    assert_eq!(segs[0].to(), input[1]);
}

#[test]
fn tiny_triangle_is_not_collapsed_into_one_line() {
    // |ab|^2 underflows to zero here; same NaN bypass as above.
    let input = [
        Pt::new(0.0, 0.0),
        Pt::new(5e-200, 5e-200),
        Pt::new(1e-199, 0.0),
    ];
    let mut p = params(1e-205);
    p.max_radius = 1.0;
    let segs = fit_arcs(&input, &p).unwrap();
    assert_eq!(segs.len(), 2, "{segs:?}");
    assert!(lines_only(&segs), "{segs:?}");
    assert_continuous(&input, &segs);
    assert_eq!(segs[0].to(), input[1]);
}

#[test]
fn huge_and_tiny_lines_still_merge() {
    for s in [1e-200, 1e-8, 1e12, 1e200] {
        let input = line_pts(Pt::new(0.0, 0.0), Pt::new(3.0 * s, 4.0 * s), 50);
        let segs = fit_arcs(&input, &params(s * 1e-9)).unwrap();
        assert_eq!(segs.len(), 1, "scale {s}: {segs:?}");
        assert!(lines_only(&segs));
        assert_continuous(&input, &segs);
    }
}

/// Shallow arc of radius `r` (0.1 mrad sweep) and its tolerance.
fn shallow_arc(r: f64) -> (Vec<Pt>, f64) {
    let input = arc_pts(Pt::new(0.0, 0.0), r, 0.0, 1e-4, 200);
    // Per-step sagitta is r * 3.1e-14; allow ten times that.
    (input, r * 3.1e-13)
}

#[test]
fn large_radius_arcs_are_accepted() {
    // The old collinearity guard compared an L^2 sum with chord^4 and
    // rejected every arc with a chord above ~1e12 (chord^4 = inf past 1e77).
    for r in [1e12, 1e16, 1e100] {
        let (input, tol) = shallow_arc(r);
        let mut p = params(tol);
        p.max_radius = r * 10.0;
        let segs = fit_arcs(&input, &p).unwrap();
        assert_eq!(segs.len(), 1, "r {r}: {segs:?}");
        let rad = segs[0].radius().expect("arc expected");
        assert!((rad / r - 1.0).abs() < 1e-3, "r {r}: radius {rad}");
        assert_continuous(&input, &segs);
    }
}

#[test]
fn small_radius_arcs_are_accepted() {
    for r in [1e-6, 1e-8, 1e-100] {
        let (input, tol) = shallow_arc(r);
        let segs = fit_arcs(&input, &params(tol)).unwrap();
        assert_eq!(segs.len(), 1, "r {r}: {segs:?}");
        let rad = segs[0].radius().expect("arc expected");
        assert!((rad / r - 1.0).abs() < 1e-3, "r {r}: radius {rad}");
        assert_continuous(&input, &segs);
    }
}

/// Points along a unit chord with relative lateral noise of `1e-13`, near the
/// collinearity threshold of short runs.
fn near_collinear() -> Vec<Pt> {
    let mut seed = 0xc011_u64;
    (0..=40)
        .map(|k| Pt::new(k as f64 / 40.0, noise(&mut seed, 1e-13)))
        .collect()
}

fn scale_pt(p: Pt, s: f64) -> Pt {
    Pt::new(p.x * s, p.y * s)
}

#[test]
fn fit_is_exactly_scale_invariant() {
    // Scaling by a power of two is exact, so a dimensionally consistent fit
    // must return exactly the scaled result. The old guard compared an L^2
    // sum with chord^4, so at micro scale it solved centres from noise and at
    // large scale it rejected valid arcs.
    let cases = [
        (near_collinear(), 1e-15),
        (arc_pts(Pt::new(0.0, 0.0), 1.0, 0.0, 1e-4, 200), 3.1e-13),
        (line_arc_line(), LAL_TOL),
        (s_curve(), S_TOL),
    ];
    for (input, tol) in cases {
        let mut p = params(tol);
        p.max_radius = 1e30;
        let base = fit_arcs(&input, &p).unwrap();
        for e in [-300, -30, -20, 40, 300] {
            let s = 2f64.powi(e);
            let scaled: Vec<Pt> = input.iter().map(|&q| scale_pt(q, s)).collect();
            let ps = ArcFitParams {
                tolerance: tol * s,
                max_radius: p.max_radius * s,
                ..p
            };
            let got = fit_arcs(&scaled, &ps).unwrap();
            assert_eq!(got.len(), base.len(), "2^{e}: {got:?} vs {base:?}");
            for (g, b) in got.iter().zip(&base) {
                let want = match *b {
                    Seg::Line { from, to } => Seg::Line {
                        from: scale_pt(from, s),
                        to: scale_pt(to, s),
                    },
                    Seg::Arc {
                        from,
                        to,
                        center,
                        ccw,
                    } => Seg::Arc {
                        from: scale_pt(from, s),
                        to: scale_pt(to, s),
                        center: scale_pt(center, s),
                        ccw,
                    },
                };
                assert_eq!(*g, want, "2^{e}");
            }
        }
    }
}

#[test]
fn backtracking_zigzag_is_not_one_line() {
    // HR-G2906 counterexample: as one line run it would add sqrt(5) * tol per
    // step, breaking the documented bound. `line_fits` now refuses any
    // backward step, so no line run can exceed 2 * tol per step; the greedy
    // prefix scan also stops early here, and the bound must hold either way.
    let tol = 1.0;
    let mut input = vec![Pt::new(0.0, 0.0)];
    for k in 1..1000 {
        input.push(if k % 2 == 1 {
            Pt::new(1.0, 1.0)
        } else {
            Pt::new(0.0, -1.0)
        });
    }
    input.push(Pt::new(1.0, 0.0));
    let segs = fit_arcs(&input, &params(tol)).unwrap();
    assert!(segs.len() > 1, "{segs:?}");
    assert_continuous(&input, &segs);
    let bound = 2.0 * tol * (input.len() - 1) as f64;
    let diff = (total_len(&segs) - poly_len(&input)).abs();
    assert!(diff <= bound, "length diff {diff} > bound {bound}");
}

#[test]
fn forward_zigzag_respects_length_bound() {
    // Worst case without backtracking: every step crosses the full corridor.
    let tol = 0.5;
    let input: Vec<Pt> = (0..=200)
        .map(|k| {
            let y = match k {
                0 | 200 => 0.0,
                _ if k % 2 == 1 => tol,
                _ => -tol,
            };
            Pt::new(k as f64 * 1e-3, y)
        })
        .collect();
    let segs = fit_arcs(&input, &params(tol)).unwrap();
    assert_continuous(&input, &segs);
    assert_within_tolerance(&input, &segs, tol);
    let bound = 2.0 * tol * (input.len() - 1) as f64;
    let diff = (total_len(&segs) - poly_len(&input)).abs();
    assert!(diff <= bound, "length diff {diff} > bound {bound}");
}

#[test]
fn random_paths_respect_documented_guarantees() {
    let mut seed = 0xb0_u64;
    for case in 0..60 {
        let tol = 10f64.powf(noise(&mut seed, 2.0) - 1.0);
        let step = tol * 10f64.powf(noise(&mut seed, 1.5));
        let mut pos = Pt::new(0.0, 0.0);
        let mut heading = 0.0_f64;
        let turn = noise(&mut seed, 1.0);
        let mut input = vec![pos];
        for _ in 0..60 {
            heading += turn + noise(&mut seed, 0.3);
            pos = Pt::new(
                pos.x + step * heading.cos() + noise(&mut seed, tol),
                pos.y + step * heading.sin() + noise(&mut seed, tol),
            );
            input.push(pos);
        }
        let segs = fit_arcs(&input, &params(tol)).unwrap();
        assert_continuous(&input, &segs);
        assert_sweeps_bounded(&segs);
        assert_within_tolerance(&input, &segs, tol);
        let bound = 2.0 * tol * (input.len() - 1) as f64;
        let diff = (total_len(&segs) - poly_len(&input)).abs();
        assert!(diff <= bound, "case {case}: diff {diff} > bound {bound}");
    }
}
