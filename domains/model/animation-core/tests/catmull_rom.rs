use animation_core::catmull_rom::{CatmullRom, Parameterization, SplineError};

const ALL: [Parameterization; 3] = [
    Parameterization::Uniform,
    Parameterization::Centripetal,
    Parameterization::Chordal,
];

/// Irregularly spaced 3D control points.
fn wiggly() -> Vec<[f64; 3]> {
    vec![
        [0.0, 0.0, 0.0],
        [1.0, 2.0, 0.5],
        [3.0, 3.0, -1.0],
        [4.5, 0.5, 0.0],
        [7.0, 1.0, 2.0],
        [8.0, 4.0, 1.0],
        [6.0, 6.0, 0.0],
    ]
}

fn assert_close(a: [f64; 3], b: [f64; 3], tol: f64) {
    for i in 0..3 {
        assert!(
            (a[i] - b[i]).abs() <= tol,
            "vectors differ: {a:?} vs {b:?} (tol {tol})"
        );
    }
}

fn build(points: Vec<[f64; 3]>, p: Parameterization, closed: bool) -> CatmullRom {
    CatmullRom::new(points, p, closed).expect("valid spline")
}

fn scaled(v: [f64; 3], s: f64) -> [f64; 3] {
    [v[0] * s, v[1] * s, v[2] * s]
}

// ---------------------------------------------------------------- interpolation

fn check_endpoints(p: Parameterization) {
    let pts = wiggly();
    let s = build(pts.clone(), p, false);
    assert_eq!(s.segment_count(), pts.len() - 3);
    for i in 0..s.segment_count() {
        assert_close(s.eval(i, 0.0).unwrap(), pts[i + 1], 1e-12);
        assert_close(s.eval(i, 1.0).unwrap(), pts[i + 2], 1e-12);
    }
}

#[test]
fn uniform_interpolates_control_points() {
    check_endpoints(Parameterization::Uniform);
}

#[test]
fn centripetal_interpolates_control_points() {
    check_endpoints(Parameterization::Centripetal);
}

#[test]
fn chordal_interpolates_control_points() {
    check_endpoints(Parameterization::Chordal);
}

#[test]
fn alpha_values() {
    assert_eq!(Parameterization::Uniform.alpha(), 0.0);
    assert_eq!(Parameterization::Centripetal.alpha(), 0.5);
    assert_eq!(Parameterization::Chordal.alpha(), 1.0);
}

#[test]
fn knots_follow_chord_length_power() {
    let pts = vec![
        [0.0, 0.0, 0.0],
        [3.0, 4.0, 0.0],
        [3.0, 4.0, 9.0],
        [3.0, 8.0, 9.0],
    ];
    let c = build(pts.clone(), Parameterization::Centripetal, false);
    let expect = [0.0, 5f64.sqrt(), 5f64.sqrt() + 3.0, 5f64.sqrt() + 5.0];
    for (k, e) in c.knots().iter().zip(expect) {
        assert!((k - e).abs() < 1e-12, "{k} vs {e}");
    }
    let d = build(pts.clone(), Parameterization::Chordal, false);
    assert_eq!(d.knots(), &[0.0, 5.0, 14.0, 18.0]);
    let u = build(pts, Parameterization::Uniform, false);
    assert_eq!(u.knots(), &[0.0, 1.0, 2.0, 3.0]);
}

// ---------------------------------------------------------------- continuity

#[test]
fn c1_continuity_across_segments() {
    for p in ALL {
        let s = build(wiggly(), p, false);
        for i in 0..s.segment_count() - 1 {
            let left = scaled(s.tangent(i, 1.0).unwrap(), 1.0 / s.knot_span(i).unwrap());
            let right = scaled(
                s.tangent(i + 1, 0.0).unwrap(),
                1.0 / s.knot_span(i + 1).unwrap(),
            );
            assert_close(left, right, 1e-9);
            assert_close(s.eval(i, 1.0).unwrap(), s.eval(i + 1, 0.0).unwrap(), 1e-12);
        }
    }
}

#[test]
fn uniform_tangents_match_directly_across_segments() {
    let s = build(wiggly(), Parameterization::Uniform, false);
    for i in 0..s.segment_count() - 1 {
        assert_close(
            s.tangent(i, 1.0).unwrap(),
            s.tangent(i + 1, 0.0).unwrap(),
            1e-9,
        );
    }
}

#[test]
fn closed_c1_continuity_including_wrap() {
    for p in ALL {
        let s = build(wiggly(), p, true);
        let n = s.segment_count();
        for i in 0..n {
            let j = (i + 1) % n;
            let left = scaled(s.tangent(i, 1.0).unwrap(), 1.0 / s.knot_span(i).unwrap());
            let right = scaled(s.tangent(j, 0.0).unwrap(), 1.0 / s.knot_span(j).unwrap());
            assert_close(left, right, 1e-9);
            assert_close(s.eval(i, 1.0).unwrap(), s.eval(j, 0.0).unwrap(), 1e-12);
        }
    }
}

// ---------------------------------------------------------------- shape

#[test]
fn collinear_equally_spaced_points_reproduce_line() {
    let dir = [0.3, -1.2, 2.0];
    let base = [1.0, 2.0, -3.0];
    let pts: Vec<[f64; 3]> = (0..6)
        .map(|k| {
            let k = f64::from(k);
            [
                base[0] + k * dir[0],
                base[1] + k * dir[1],
                base[2] + k * dir[2],
            ]
        })
        .collect();
    for p in ALL {
        let s = build(pts.clone(), p, false);
        for i in 0..s.segment_count() {
            for k in 0..=20 {
                let u = f64::from(k) / 20.0;
                let expect = [
                    pts[i + 1][0] + u * dir[0],
                    pts[i + 1][1] + u * dir[1],
                    pts[i + 1][2] + u * dir[2],
                ];
                assert_close(s.eval(i, u).unwrap(), expect, 1e-12);
                assert_close(s.tangent(i, u).unwrap(), dir, 1e-12);
            }
        }
    }
}

#[test]
fn uniform_matches_classic_matrix_form() {
    let pts = wiggly();
    let s = build(pts.clone(), Parameterization::Uniform, false);
    for i in 0..s.segment_count() {
        for k in 0..=16 {
            let u = f64::from(k) / 16.0;
            let (u2, u3) = (u * u, u * u * u);
            let w = [
                0.5 * (-u3 + 2.0 * u2 - u),
                0.5 * (3.0 * u3 - 5.0 * u2 + 2.0),
                0.5 * (-3.0 * u3 + 4.0 * u2 + u),
                0.5 * (u3 - u2),
            ];
            let mut expect = [0.0; 3];
            for (j, wj) in w.iter().enumerate() {
                for c in 0..3 {
                    expect[c] += wj * pts[i + j][c];
                }
            }
            assert_close(s.eval(i, u).unwrap(), expect, 1e-12);
        }
    }
}

fn cross2(o: [f64; 3], a: [f64; 3], b: [f64; 3]) -> f64 {
    (a[0] - o[0]) * (b[1] - o[1]) - (a[1] - o[1]) * (b[0] - o[0])
}

fn segments_cross(a: [f64; 3], b: [f64; 3], c: [f64; 3], d: [f64; 3]) -> bool {
    cross2(a, b, c) * cross2(a, b, d) < 0.0 && cross2(c, d, a) * cross2(c, d, b) < 0.0
}

fn polyline_self_intersects(pts: &[[f64; 3]]) -> bool {
    for i in 0..pts.len() - 1 {
        for j in i + 2..pts.len() - 1 {
            if segments_cross(pts[i], pts[i + 1], pts[j], pts[j + 1]) {
                return true;
            }
        }
    }
    false
}

/// Counter-clockwise 2D convex hull (Andrew's monotone chain).
fn hull_2d(points: &[[f64; 3]]) -> Vec<[f64; 3]> {
    let mut p = points.to_vec();
    p.sort_by(|a, b| a[0].total_cmp(&b[0]).then(a[1].total_cmp(&b[1])));
    let mut lower: Vec<[f64; 3]> = Vec::new();
    for &q in &p {
        while lower.len() >= 2 && cross2(lower[lower.len() - 2], lower[lower.len() - 1], q) <= 0.0 {
            lower.pop();
        }
        lower.push(q);
    }
    let mut upper: Vec<[f64; 3]> = Vec::new();
    for &q in p.iter().rev() {
        while upper.len() >= 2 && cross2(upper[upper.len() - 2], upper[upper.len() - 1], q) <= 0.0 {
            upper.pop();
        }
        upper.push(q);
    }
    lower.pop();
    upper.pop();
    lower.extend(upper);
    lower
}

fn inside_hull(hull: &[[f64; 3]], q: [f64; 3]) -> bool {
    (0..hull.len()).all(|i| cross2(hull[i], hull[(i + 1) % hull.len()], q) >= -1e-12)
}

/// Yuksel et al. 2011 cusp configuration: the inner points are close
/// together while the outer points cross over them. Uniform Catmull-Rom loops
/// back on itself; centripetal does not.
#[test]
fn centripetal_avoids_self_intersection_on_cusp_case() {
    let pts = vec![
        [4.0, -2.0, 0.0],
        [0.0, 0.0, 0.0],
        [1.0, 0.0, 0.0],
        [-5.0, 1.0, 0.0],
    ];
    let hull = hull_2d(&pts);

    let uniform = build(pts.clone(), Parameterization::Uniform, false)
        .sample(200)
        .unwrap();
    assert!(
        polyline_self_intersects(&uniform),
        "test configuration must make uniform Catmull-Rom loop"
    );

    let centripetal = build(pts, Parameterization::Centripetal, false)
        .sample(200)
        .unwrap();
    assert!(!polyline_self_intersects(&centripetal));
    for q in centripetal {
        assert!(inside_hull(&hull, q), "{q:?} leaves the control hull");
        assert_eq!(q[2], 0.0);
    }
}

// ---------------------------------------------------------------- tangents

#[test]
fn tangent_matches_finite_difference() {
    let h = 1e-6;
    for p in ALL {
        for closed in [false, true] {
            let s = build(wiggly(), p, closed);
            for i in 0..s.segment_count() {
                for u in [0.1, 0.25, 0.5, 0.75, 0.9] {
                    let a = s.eval(i, u + h).unwrap();
                    let b = s.eval(i, u - h).unwrap();
                    let fd = [
                        (a[0] - b[0]) / (2.0 * h),
                        (a[1] - b[1]) / (2.0 * h),
                        (a[2] - b[2]) / (2.0 * h),
                    ];
                    assert_close(s.tangent(i, u).unwrap(), fd, 1e-6);
                }
            }
        }
    }
}

#[test]
fn one_sided_finite_difference_at_segment_ends() {
    let h = 1e-7;
    let s = build(wiggly(), Parameterization::Centripetal, false);
    for i in 0..s.segment_count() {
        let p0 = s.eval(i, 0.0).unwrap();
        let p1 = s.eval(i, h).unwrap();
        let fd = scaled([p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2]], 1.0 / h);
        assert_close(s.tangent(i, 0.0).unwrap(), fd, 1e-5);
    }
}

// ---------------------------------------------------------------- closed

#[test]
fn closed_loop_wraps_to_first_point() {
    let pts = wiggly();
    for p in ALL {
        let s = build(pts.clone(), p, true);
        let n = pts.len();
        assert_eq!(s.segment_count(), n);
        assert!(s.is_closed());
        for i in 0..n {
            assert_close(s.eval(i, 0.0).unwrap(), pts[i], 1e-12);
            assert_close(s.eval(i, 1.0).unwrap(), pts[(i + 1) % n], 1e-12);
        }
        assert_close(s.eval(n - 1, 1.0).unwrap(), pts[0], 1e-12);
        #[allow(clippy::cast_precision_loss)]
        let end = s.eval_global(n as f64).unwrap();
        assert_close(end, s.eval_global(0.0).unwrap(), 1e-12);
    }
}

#[test]
fn closed_triangle_is_accepted() {
    let pts = vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
    let s = build(pts.clone(), Parameterization::Centripetal, true);
    assert_eq!(s.segment_count(), 3);
    assert_close(s.eval(2, 1.0).unwrap(), pts[0], 1e-12);
}

// ---------------------------------------------------------------- global / sample

#[test]
fn eval_global_maps_to_segments() {
    let s = build(wiggly(), Parameterization::Centripetal, false);
    assert_eq!(s.eval_global(1.25).unwrap(), s.eval(1, 0.25).unwrap());
    assert_eq!(s.eval_global(0.0).unwrap(), s.eval(0, 0.0).unwrap());
    let last = s.segment_count() - 1;
    #[allow(clippy::cast_precision_loss)]
    let end = s.eval_global(s.segment_count() as f64).unwrap();
    assert_eq!(end, s.eval(last, 1.0).unwrap());
}

#[test]
fn sample_count_and_contents() {
    for closed in [false, true] {
        let s = build(wiggly(), Parameterization::Chordal, closed);
        let n = 7;
        let out = s.sample(n).unwrap();
        assert_eq!(out.len(), s.segment_count() * n + 1);
        assert_eq!(out[0], s.eval(0, 0.0).unwrap());
        assert_eq!(out[n], s.eval(1, 0.0).unwrap());
        assert_eq!(
            *out.last().unwrap(),
            s.eval(s.segment_count() - 1, 1.0).unwrap()
        );
    }
    let s = build(wiggly(), Parameterization::Chordal, false);
    assert!(s.sample(0).unwrap().is_empty());
    assert_eq!(s.sample(1).unwrap().len(), s.segment_count() + 1);
}

// ---------------------------------------------------------------- errors

#[test]
fn too_few_points_rejected() {
    let three = vec![[0.0; 3], [1.0, 0.0, 0.0], [2.0, 0.0, 0.0]];
    for p in ALL {
        assert_eq!(
            CatmullRom::new(three.clone(), p, false),
            Err(SplineError::TooFewPoints)
        );
        assert_eq!(
            CatmullRom::new(three[..2].to_vec(), p, true),
            Err(SplineError::TooFewPoints)
        );
        assert_eq!(
            CatmullRom::new(Vec::new(), p, true),
            Err(SplineError::TooFewPoints)
        );
    }
}

#[test]
fn non_finite_point_reports_index() {
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let mut pts = wiggly();
        pts[3][1] = bad;
        for p in ALL {
            for closed in [false, true] {
                assert_eq!(
                    CatmullRom::new(pts.clone(), p, closed),
                    Err(SplineError::NonFinite { index: 3 })
                );
            }
        }
    }
}

#[test]
fn overflowing_chord_is_non_finite() {
    let pts = vec![
        [0.0, 0.0, 0.0],
        [f64::MAX, 0.0, 0.0],
        [-f64::MAX, 0.0, 0.0],
        [0.0, 1.0, 0.0],
    ];
    assert_eq!(
        CatmullRom::new(pts, Parameterization::Chordal, false),
        Err(SplineError::NonFinite { index: 1 })
    );
}

#[test]
fn coincident_points_rejected_for_centripetal_and_chordal() {
    let mut pts = wiggly();
    pts[3] = pts[2];
    for p in [Parameterization::Centripetal, Parameterization::Chordal] {
        assert_eq!(
            CatmullRom::new(pts.clone(), p, false),
            Err(SplineError::CoincidentPoints { index: 2 })
        );
    }
    // Uniform spacing has no zero interval, so it stays valid.
    assert!(CatmullRom::new(pts, Parameterization::Uniform, false).is_ok());
}

#[test]
fn closed_wrap_coincidence_rejected() {
    let mut pts = wiggly();
    let last = pts.len() - 1;
    pts[last] = pts[0];
    assert!(CatmullRom::new(pts.clone(), Parameterization::Centripetal, false).is_ok());
    assert_eq!(
        CatmullRom::new(pts, Parameterization::Centripetal, true),
        Err(SplineError::CoincidentPoints { index: last })
    );
}

#[test]
fn out_of_range_parameters_rejected() {
    let s = build(wiggly(), Parameterization::Centripetal, false);
    let n = s.segment_count();
    for u in [-1e-12, 1.0 + 1e-12, f64::NAN, f64::INFINITY] {
        assert_eq!(s.eval(0, u), Err(SplineError::ParamOutOfRange));
        assert_eq!(s.tangent(0, u), Err(SplineError::ParamOutOfRange));
    }
    assert_eq!(s.eval(n, 0.5), Err(SplineError::ParamOutOfRange));
    assert_eq!(
        s.tangent(usize::MAX, 0.5),
        Err(SplineError::ParamOutOfRange)
    );
    assert_eq!(s.knot_span(n), Err(SplineError::ParamOutOfRange));
    #[allow(clippy::cast_precision_loss)]
    let over = n as f64 + 1e-9;
    for bad in [-0.1, over, f64::NAN, f64::NEG_INFINITY] {
        assert_eq!(s.eval_global(bad), Err(SplineError::ParamOutOfRange));
    }
}

#[test]
fn errors_display() {
    assert_eq!(
        SplineError::NonFinite { index: 4 }.to_string(),
        "non-finite control point at index 4"
    );
    assert!(!SplineError::TooFewPoints.to_string().is_empty());
    assert!(
        SplineError::CoincidentPoints { index: 1 }
            .to_string()
            .contains('1')
    );
    assert!(!SplineError::ParamOutOfRange.to_string().is_empty());
}

// ---------------------------------------------------------------- invariance

#[test]
fn deterministic_repeat_evaluation() {
    for p in ALL {
        let a = build(wiggly(), p, true);
        let b = build(wiggly(), p, true);
        assert_eq!(a, b);
        let sa = a.sample(13).unwrap();
        let sb = b.sample(13).unwrap();
        assert_eq!(sa.len(), sb.len());
        for (x, y) in sa.iter().zip(&sb) {
            for c in 0..3 {
                assert_eq!(x[c].to_bits(), y[c].to_bits());
            }
        }
    }
}

#[test]
fn translation_equivariance() {
    let offset = [10.5, -3.25, 7.0];
    for p in ALL {
        for closed in [false, true] {
            let pts = wiggly();
            let moved: Vec<[f64; 3]> = pts
                .iter()
                .map(|q| [q[0] + offset[0], q[1] + offset[1], q[2] + offset[2]])
                .collect();
            let a = build(pts, p, closed);
            let b = build(moved, p, closed);
            for i in 0..a.segment_count() {
                for u in [0.0, 0.3, 0.6, 1.0] {
                    let pa = a.eval(i, u).unwrap();
                    let expect = [pa[0] + offset[0], pa[1] + offset[1], pa[2] + offset[2]];
                    assert_close(b.eval(i, u).unwrap(), expect, 1e-11);
                    assert_close(b.tangent(i, u).unwrap(), a.tangent(i, u).unwrap(), 1e-10);
                }
            }
        }
    }
}

#[test]
fn accessors_return_inputs() {
    let pts = wiggly();
    let s = build(pts.clone(), Parameterization::Uniform, false);
    assert_eq!(s.points(), pts.as_slice());
    assert!(!s.is_closed());
    assert_eq!(s.knots().len(), pts.len());
    let c = build(pts.clone(), Parameterization::Uniform, true);
    assert_eq!(c.knots().len(), pts.len() + 3);
}

// ---------------------------------------------------------------- HR-G2807 regressions

#[test]
fn mixed_scale_points_with_collapsing_knots_rejected() {
    // Each chord is finite and positive, but the unit chords round away when
    // added to the huge first knot, so t1 == t2 == t3 in f64.
    let chordal = vec![
        [0.0, 0.0, 0.0],
        [1e20, 0.0, 0.0],
        [1e20, 1.0, 0.0],
        [1e20, 2.0, 0.0],
    ];
    let centripetal = vec![
        [0.0, 0.0, 0.0],
        [1e35, 0.0, 0.0],
        [1e35, 1.0, 0.0],
        [1e35, 2.0, 0.0],
    ];
    for closed in [false, true] {
        assert_eq!(
            CatmullRom::new(chordal.clone(), Parameterization::Chordal, closed),
            Err(SplineError::DegenerateKnots { index: 1 })
        );
        assert_eq!(
            CatmullRom::new(centripetal.clone(), Parameterization::Centripetal, closed),
            Err(SplineError::DegenerateKnots { index: 1 })
        );
    }
    // Uniform knots are small integers and never collapse here.
    let s = build(chordal, Parameterization::Uniform, false);
    for c in s.eval(0, 0.5).unwrap() {
        assert!(c.is_finite());
    }
}

#[test]
fn accepted_splines_have_strictly_increasing_knots() {
    for p in ALL {
        for closed in [false, true] {
            let s = build(wiggly(), p, closed);
            assert!(s.knots().windows(2).all(|w| w[1] > w[0]));
            for seg in 0..s.segment_count() {
                assert!(s.knot_span(seg).unwrap() > 0.0);
            }
        }
    }
}

#[test]
fn overflowing_knot_sum_is_non_finite() {
    // Each chord is finite, but their running sum overflows to infinity.
    let pts = vec![
        [0.0, 0.0, 0.0],
        [1e308, 0.0, 0.0],
        [0.0, 0.0, 0.0],
        [1e308, 0.0, 0.0],
    ];
    assert_eq!(
        CatmullRom::new(pts, Parameterization::Chordal, false),
        Err(SplineError::NonFinite { index: 1 })
    );
}

#[test]
fn sample_count_overflow_fails_closed() {
    let s = build(wiggly(), Parameterization::Centripetal, false);
    // segment_count * n overflows usize.
    assert_eq!(s.sample(usize::MAX), Err(SplineError::ParamOutOfRange));
    // The count fits in usize but the byte size cannot be allocated.
    assert_eq!(s.sample(usize::MAX / 8), Err(SplineError::ParamOutOfRange));
    // A one-segment spline overflows on the trailing `+ 1`.
    let one = build(wiggly()[..4].to_vec(), Parameterization::Chordal, false);
    assert_eq!(one.segment_count(), 1);
    assert_eq!(one.sample(usize::MAX), Err(SplineError::ParamOutOfRange));
}

#[test]
fn subnormal_chords_give_finite_tangents() {
    let pts = vec![
        [0.0, 0.0, 0.0],
        [1e-310, 0.0, 0.0],
        [2e-310, 0.0, 0.0],
        [3e-310, 0.0, 0.0],
    ];
    // Premise: the knot-interval reciprocal itself overflows.
    assert!((1.0 / std::hint::black_box(1e-310_f64)).is_infinite());
    for p in [Parameterization::Chordal, Parameterization::Centripetal] {
        let s = build(pts.clone(), p, false);
        let span = s.knot_span(0).unwrap();
        for u in [0.0, 0.25, 0.5, 1.0] {
            let pos = s.eval(0, u).unwrap();
            let tan = s.tangent(0, u).unwrap();
            for c in pos.iter().chain(&tan) {
                assert!(c.is_finite(), "{p:?} u={u}: {pos:?} {tan:?}");
            }
            assert_eq!(tan[1], 0.0);
            assert_eq!(tan[2], 0.0);
            assert!(tan[0] > 0.0, "{p:?} u={u}: {tan:?}");
        }
        // Equally spaced collinear points: the chordal curve is linear, so
        // its tangent equals the chord P2 - P1.
        if p == Parameterization::Chordal {
            let tan = s.tangent(0, 0.5).unwrap();
            assert!((tan[0] / 1e-310 - 1.0).abs() < 1e-6, "{tan:?} span {span}");
        }
    }
}

#[test]
fn degenerate_knots_display() {
    assert!(
        SplineError::DegenerateKnots { index: 7 }
            .to_string()
            .contains('7')
    );
}

fn assert_finite_segment(s: &CatmullRom, label: &str) {
    for seg in 0..s.segment_count() {
        for u in [0.0, 0.1, 0.25, 0.5, 0.75, 0.9, 1.0] {
            let pos = s.eval(seg, u).unwrap();
            let tan = s.tangent(seg, u).unwrap();
            for c in pos.iter().chain(&tan) {
                assert!(c.is_finite(), "{label} seg {seg} u={u}: {pos:?} {tan:?}");
            }
        }
    }
    for q in s.sample(16).unwrap() {
        assert!(q.iter().all(|c| c.is_finite()), "{label}: sample {q:?}");
    }
}

/// HR-G2807-R2 blocker 1: a tiny knot interval before a huge one made the
/// extrapolation weight `(t - t0) / (t1 - t0)` overflow and `a1` turn NaN.
#[test]
fn small_then_huge_knot_intervals_stay_finite() {
    let cases = [
        (
            Parameterization::Chordal,
            vec![
                [0.0, 0.0, 0.0],
                [1e-150, 0.0, 0.0],
                [1e160, 0.0, 0.0],
                [2e160, 0.0, 0.0],
            ],
        ),
        (
            Parameterization::Chordal,
            vec![
                [1.0, 0.0, 0.0],
                [1.0 + 1e-15, 0.0, 0.0],
                [1e300, 0.0, 0.0],
                [2e300, 0.0, 0.0],
            ],
        ),
        (
            Parameterization::Centripetal,
            vec![
                [0.0, 0.0, 0.0],
                [1e-323, 0.0, 0.0],
                [1e307, 0.0, 0.0],
                [2e307, 0.0, 0.0],
            ],
        ),
    ];
    // The mirror image (huge interval, then tiny) cannot reach `a3`: the tiny
    // interval rounds away in the knot sum and `new` rejects it.
    for (param, pts) in cases {
        let s = build(pts.clone(), param, false);
        let k = s.knots();
        // Premise: the old weight `(t - t0) / (t1 - t0)` at `u = 1` overflows.
        let ratio = (k[2] - k[0]) / (k[1] - k[0]);
        assert!(ratio.is_infinite(), "{param:?}: premise {k:?}");
        assert_finite_segment(&s, &format!("{param:?} {pts:?}"));
        // Endpoints interpolate exactly where it matters most.
        assert_close(
            s.eval(0, 0.0).unwrap(),
            pts[1],
            1e-12 * pts[1][0].abs().max(1e-300),
        );
        let end = s.eval(0, 1.0).unwrap();
        assert!(
            (end[0] - pts[2][0]).abs() <= 1e-12 * pts[2][0].abs(),
            "{param:?}: end {end:?} vs {:?}",
            pts[2]
        );
        assert_close(s.eval_global(0.5).unwrap(), s.eval(0, 0.5).unwrap(), 0.0);
    }
}

/// HR-G2807-R2 blocker 2: control points near `f64::MAX` overflowed the
/// Barry-Goldman intermediates (`2 * 1e308`) and `0 * inf` became NaN.
#[test]
fn coordinates_near_f64_max_stay_finite() {
    let square = vec![
        [1e308, 0.0, 0.0],
        [1e308, 1e308, 0.0],
        [0.0, 1e308, 0.0],
        [0.0, 0.0, 0.0],
    ];
    for param in [Parameterization::Uniform, Parameterization::Centripetal] {
        let s = build(square.clone(), param, false);
        assert_finite_segment(&s, &format!("{param:?} square"));
        assert_close(s.eval(0, 0.0).unwrap(), square[1], 1e308 * 1e-15);
        assert_close(s.eval(0, 1.0).unwrap(), square[2], 1e308 * 1e-15);
        // Scaling is exact, so the huge square is the unit square scaled up.
        let unit = build(
            square.iter().map(|p| scaled(*p, 1e-308)).collect(),
            param,
            false,
        );
        for u in [0.0, 0.1, 0.5, 0.9, 1.0] {
            let big = s.eval(0, u).unwrap();
            let small = scaled(unit.eval(0, u).unwrap(), 1e308);
            assert_close(big, small, 1e308 * 1e-12);
            let tb = s.tangent(0, u).unwrap();
            let ts = scaled(unit.tangent(0, u).unwrap(), 1e308);
            assert_close(tb, ts, 1e308 * 1e-12);
        }
    }
    // Uniform tangent at an endpoint is (P2 - P0) / 2.
    let s = build(square.clone(), Parameterization::Uniform, false);
    assert_close(
        s.tangent(0, 0.0).unwrap(),
        [-5e307, 5e307, 0.0],
        1e308 * 1e-15,
    );
}

/// A result whose true value lies beyond `f64::MAX` fails closed instead of
/// returning infinity.
#[test]
fn unrepresentable_tangent_reports_overflow() {
    let m = 0.9 * f64::MAX;
    let pts = vec![
        [0.0, 0.0, 0.0],
        [m, 0.0, 0.0],
        [0.0, 0.0, 0.0],
        [m, 0.0, 0.0],
    ];
    let s = build(pts, Parameterization::Uniform, false);
    // Classic uniform form: tangent(0.5) = 1.5 (P2 - P1) - 0.25 (P3 - P0)
    // = -1.5 m, beyond f64::MAX.
    assert_eq!(s.tangent(0, 0.5), Err(SplineError::Overflow));
    // Endpoint tangents (P2 - P0) / 2 and positions stay representable.
    assert_close(s.tangent(0, 0.0).unwrap(), [0.0, 0.0, 0.0], 0.0);
    for u in [0.0, 0.5, 1.0] {
        assert!(s.eval(0, u).unwrap()[0].is_finite());
    }
    assert!(SplineError::Overflow.to_string().contains("f64"));
}

/// Exact endpoints interpolate their control points even when a coordinate is
/// `f64::MAX`; blending two equal points must not round past them.
#[test]
fn max_coordinate_square_interpolates_exact_endpoints() {
    let m = f64::MAX;
    let sq = vec![[m, 0.0, 0.0], [m, m, 0.0], [0.0, m, 0.0], [0.0, 0.0, 0.0]];
    let open = build(sq.clone(), Parameterization::Centripetal, false);
    assert_eq!(open.eval(0, 0.0), Ok(sq[1]));
    assert_eq!(open.eval(0, 1.0), Ok(sq[2]));
    assert_eq!(open.eval_global(1.0), Ok(sq[2]));
    // The midpoint genuinely exceeds f64::MAX.
    assert_eq!(open.eval(0, 0.5), Err(SplineError::Overflow));
    assert_eq!(open.sample(1), Ok(vec![sq[1], sq[2]]));

    let closed = build(sq.clone(), Parameterization::Centripetal, true);
    for seg in 0..closed.segment_count() {
        let n = sq.len();
        assert_eq!(
            closed.eval(seg, 0.0),
            Ok(sq[seg % n]),
            "segment {seg} start"
        );
        assert_eq!(
            closed.eval(seg, 1.0),
            Ok(sq[(seg + 1) % n]),
            "segment {seg} end"
        );
    }
    let mut ring = sq.clone();
    ring.push(sq[0]);
    assert_eq!(closed.sample(1), Ok(ring));
}
