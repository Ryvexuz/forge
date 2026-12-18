use vector2d::geom::{Point, Polyline};
use vector2d::path::FillRule;
use vector2d::raster::fill;
use vector2d::stroke::{
    DashPattern, LineCap, LineJoin, StrokeError, StrokeStyle, dash_polyline, stroke,
    stroke_dashed_polyline,
};

fn supersampled_area(polys: &[Polyline], w: u32, h: u32, scale: u32) -> f64 {
    let scaled: Vec<Polyline> = polys
        .iter()
        .map(|p| {
            Polyline::new(
                p.points
                    .iter()
                    .map(|pt| Point::new(pt.x * (scale as f32), pt.y * (scale as f32)))
                    .collect(),
                p.closed,
            )
        })
        .collect();
    let mask = fill(&scaled, FillRule::NonZero, w * scale, h * scale);
    let sum: f64 = mask.coverage.iter().map(|&c| c as f64).sum();
    sum / ((scale as f64) * (scale as f64))
}

#[test]
fn stroke_area_joins_caps() {
    let w = 10.0_f32;
    let len = 40.0_f32;
    let line = [Polyline::new(
        vec![Point::new(20.0, 30.0), Point::new(20.0 + len, 30.0)],
        false,
    )];

    // Butt cap: area = w * L
    let butt = stroke(
        &line,
        StrokeStyle {
            width: w,
            cap: LineCap::Butt,
            join: LineJoin::Miter,
            miter_limit: 4.0,
        },
    )
    .unwrap();
    let area_butt = supersampled_area(&butt, 100, 60, 8);
    let exp_butt = (w * len) as f64;
    assert!(
        ((area_butt - exp_butt).abs() / exp_butt) < 0.005,
        "butt area {area_butt} vs {exp_butt}"
    );

    // Square cap: area = w * L + w * w
    let square = stroke(
        &line,
        StrokeStyle {
            width: w,
            cap: LineCap::Square,
            join: LineJoin::Miter,
            miter_limit: 4.0,
        },
    )
    .unwrap();
    let area_sq = supersampled_area(&square, 100, 60, 8);
    let exp_sq = (w * len + w * w) as f64;
    assert!(
        ((area_sq - exp_sq).abs() / exp_sq) < 0.005,
        "square area {area_sq} vs {exp_sq}"
    );

    // Round cap: area = w * L + pi * w * w / 4
    let round = stroke(
        &line,
        StrokeStyle {
            width: w,
            cap: LineCap::Round,
            join: LineJoin::Miter,
            miter_limit: 4.0,
        },
    )
    .unwrap();
    let area_rd = supersampled_area(&round, 100, 60, 8);
    let exp_rd = (w * len) as f64 + std::f64::consts::PI * (w as f64) * (w as f64) / 4.0;
    assert!(
        ((area_rd - exp_rd).abs() / exp_rd) < 0.005,
        "round area {area_rd} vs {exp_rd}"
    );

    // Right-angle corner joins: L1 = 30, L2 = 30, w = 10 -> half_w = 5
    // Overlap square at corner has area r^2 = 25.
    // Miter: 2*w*L - r^2 + r^2 = 2*300 = 600
    // Bevel: 2*w*L - r^2 + 0.5*r^2 = 600 - 12.5 = 587.5
    // Round: 2*w*L - r^2 + (pi/4)*r^2 = 575 + 19.635 = 594.635
    let corner = [Polyline::new(
        vec![
            Point::new(20.0, 20.0),
            Point::new(50.0, 20.0),
            Point::new(50.0, 50.0),
        ],
        false,
    )];
    let miter_c = stroke(
        &corner,
        StrokeStyle {
            width: w,
            cap: LineCap::Butt,
            join: LineJoin::Miter,
            miter_limit: 4.0,
        },
    )
    .unwrap();
    let area_miter = supersampled_area(&miter_c, 80, 80, 8);
    assert!(((area_miter - 600.0).abs() / 600.0) < 0.005, "miter {area_miter}");

    let bevel_c = stroke(
        &corner,
        StrokeStyle {
            width: w,
            cap: LineCap::Butt,
            join: LineJoin::Bevel,
            miter_limit: 4.0,
        },
    )
    .unwrap();
    let area_bevel = supersampled_area(&bevel_c, 80, 80, 8);
    assert!(((area_bevel - 587.5).abs() / 587.5) < 0.005, "bevel {area_bevel}");

    // Miter limit < sqrt(2) turns right-angle miter into bevel!
    let miter_limited = stroke(
        &corner,
        StrokeStyle {
            width: w,
            cap: LineCap::Butt,
            join: LineJoin::Miter,
            miter_limit: 1.2,
        },
    )
    .unwrap();
    let area_limited = supersampled_area(&miter_limited, 80, 80, 8);
    assert!(
        ((area_limited - 587.5).abs() / 587.5) < 0.005,
        "miter_limit fallback {area_limited}"
    );

    let round_c = stroke(
        &corner,
        StrokeStyle {
            width: w,
            cap: LineCap::Butt,
            join: LineJoin::Round,
            miter_limit: 4.0,
        },
    )
    .unwrap();
    let area_round_c = supersampled_area(&round_c, 80, 80, 8);
    let exp_round_c = 575.0 + std::f64::consts::FRAC_PI_4 * 25.0;
    assert!(
        ((area_round_c - exp_round_c).abs() / exp_round_c) < 0.005,
        "round join {area_round_c} vs {exp_round_c}"
    );

    // Zero-length segment: butt = empty, round = disk
    let pt = [Polyline::new(vec![Point::new(15.0, 15.0)], false)];
    assert!(
        stroke(
            &pt,
            StrokeStyle {
                width: 6.0,
                cap: LineCap::Butt,
                join: LineJoin::Miter,
                miter_limit: 4.0,
            },
        )
        .unwrap()
        .is_empty()
    );
    let dot = stroke(
        &pt,
        StrokeStyle {
            width: 6.0,
            cap: LineCap::Round,
            join: LineJoin::Miter,
            miter_limit: 4.0,
        },
    )
    .unwrap();
    assert!(!dot.is_empty());

    // Error cases: width <= 0, non-finite width/coords
    assert!(stroke(&line, StrokeStyle { width: 0.0, ..Default::default() }).is_err());
    assert!(stroke(&line, StrokeStyle { width: -2.0, ..Default::default() }).is_err());
    assert!(stroke(&line, StrokeStyle { width: f32::NAN, ..Default::default() }).is_err());
}

fn assert_point_close(actual: Point, expected: Point, eps: f32) {
    assert!(
        (actual.x - expected.x).abs() <= eps && (actual.y - expected.y).abs() <= eps,
        "point mismatch: actual={actual:?} expected={expected:?} (eps={eps})"
    );
}

fn assert_polylines_close(actual: &[Polyline], expected: &[Polyline], eps: f32) {
    assert_eq!(
        actual.len(),
        expected.len(),
        "polyline count mismatch: actual={} expected={}",
        actual.len(),
        expected.len()
    );
    for (i, (a, e)) in actual.iter().zip(expected.iter()).enumerate() {
        assert_eq!(a.closed, e.closed, "closed mismatch at dash {i}");
        assert_eq!(
            a.points.len(),
            e.points.len(),
            "point count mismatch at dash {i}: actual={:?} expected={:?}",
            a.points,
            e.points
        );
        for (j, (&pa, &pe)) in a.points.iter().zip(e.points.iter()).enumerate() {
            assert!(
                (pa.x - pe.x).abs() <= eps && (pa.y - pe.y).abs() <= eps,
                "dash {i} point {j} mismatch: actual={pa:?} expected={pe:?}"
            );
        }
    }
}

#[test]
fn dash_odd_length_doubles_per_svg_spec() {
    let line = Polyline::new(vec![Point::new(0.0, 0.0), Point::new(50.0, 0.0)], false);

    let single = dash_polyline(
        &line,
        &DashPattern {
            array: vec![10.0],
            offset: 0.0,
        },
    )
    .unwrap();
    let doubled_single = dash_polyline(
        &line,
        &DashPattern {
            array: vec![10.0, 10.0],
            offset: 0.0,
        },
    )
    .unwrap();
    assert_polylines_close(&single, &doubled_single, 1e-4);
    assert_eq!(single.len(), 3);
    assert!(single.iter().all(|p| !p.closed));

    let triple = dash_polyline(
        &line,
        &DashPattern {
            array: vec![5.0, 2.0, 3.0],
            offset: 2.0,
        },
    )
    .unwrap();
    let doubled_triple = dash_polyline(
        &line,
        &DashPattern {
            array: vec![5.0, 2.0, 3.0, 5.0, 2.0, 3.0],
            offset: 2.0,
        },
    )
    .unwrap();
    assert_polylines_close(&triple, &doubled_triple, 1e-4);
}

#[test]
fn dash_offset_wraps_positive_and_negative() {
    let line = Polyline::new(vec![Point::new(0.0, 0.0), Point::new(60.0, 0.0)], false);
    let array = vec![8.0, 4.0, 3.0, 5.0];
    let cycle: f32 = array.iter().sum();

    let base = dash_polyline(
        &line,
        &DashPattern {
            array: array.clone(),
            offset: 3.0,
        },
    )
    .unwrap();
    let pos_wrapped = dash_polyline(
        &line,
        &DashPattern {
            array: array.clone(),
            offset: cycle + 3.0,
        },
    )
    .unwrap();
    let neg_wrapped = dash_polyline(
        &line,
        &DashPattern {
            array: array.clone(),
            offset: -cycle + 3.0,
        },
    )
    .unwrap();
    let multi_neg = dash_polyline(
        &line,
        &DashPattern {
            array,
            offset: -3.0 * cycle + 3.0,
        },
    )
    .unwrap();

    assert_polylines_close(&pos_wrapped, &base, 1e-4);
    assert_polylines_close(&neg_wrapped, &base, 1e-4);
    assert_polylines_close(&multi_neg, &base, 1e-4);
}

#[test]
fn dash_preserves_corners_and_closed_closing_segment() {
    // L-shaped open polyline: dash of 10 crosses corner at (6, 0) -> (6, 4).
    let corner = Polyline::new(
        vec![
            Point::new(0.0, 0.0),
            Point::new(6.0, 0.0),
            Point::new(6.0, 20.0),
        ],
        false,
    );
    let dashes = dash_polyline(
        &corner,
        &DashPattern {
            array: vec![10.0, 6.0],
            offset: 0.0,
        },
    )
    .unwrap();
    assert_eq!(dashes.len(), 2);
    assert!(!dashes[0].closed);
    assert_eq!(dashes[0].points.len(), 3);
    assert_point_close(dashes[0].points[0], Point::new(0.0, 0.0), 1e-4);
    assert_point_close(dashes[0].points[1], Point::new(6.0, 0.0), 1e-4);
    assert_point_close(dashes[0].points[2], Point::new(6.0, 4.0), 1e-4);
    assert_eq!(dashes[1].points.len(), 2);
    assert_point_close(dashes[1].points[0], Point::new(6.0, 10.0), 1e-4);
    assert_point_close(dashes[1].points[1], Point::new(6.0, 20.0), 1e-4);

    // Closed square of side 10 (perimeter 40). Dash 15, gap 10 -> runs [0..15] and [25..40].
    // Second run traverses (10,10)->(5,10)->(0,10)->(0,0), covering closing segment.
    let square = Polyline::new(
        vec![
            Point::new(0.0, 0.0),
            Point::new(10.0, 0.0),
            Point::new(10.0, 10.0),
            Point::new(0.0, 10.0),
        ],
        true,
    );
    let sq_dashes = dash_polyline(
        &square,
        &DashPattern {
            array: vec![15.0, 10.0],
            offset: 0.0,
        },
    )
    .unwrap();
    assert_eq!(sq_dashes.len(), 2);
    assert!(sq_dashes.iter().all(|d| !d.closed));
    assert_eq!(sq_dashes[0].points.len(), 3);
    assert_point_close(sq_dashes[0].points[0], Point::new(0.0, 0.0), 1e-4);
    assert_point_close(sq_dashes[0].points[1], Point::new(10.0, 0.0), 1e-4);
    assert_point_close(sq_dashes[0].points[2], Point::new(10.0, 5.0), 1e-4);
    assert_eq!(sq_dashes[1].points.len(), 3);
    assert_point_close(sq_dashes[1].points[0], Point::new(5.0, 10.0), 1e-4);
    assert_point_close(sq_dashes[1].points[1], Point::new(0.0, 10.0), 1e-4);
    assert_point_close(sq_dashes[1].points[2], Point::new(0.0, 0.0), 1e-4);
}

#[test]
fn dash_validation_and_zero_length_entries() {
    let line = Polyline::new(vec![Point::new(0.0, 0.0), Point::new(20.0, 0.0)], false);

    // Invalid dash patterns
    let bad_patterns = [
        DashPattern {
            array: vec![],
            offset: 0.0,
        },
        DashPattern {
            array: vec![0.0],
            offset: 0.0,
        },
        DashPattern {
            array: vec![0.0, 0.0],
            offset: 0.0,
        },
        DashPattern {
            array: vec![5.0, -1.0],
            offset: 0.0,
        },
        DashPattern {
            array: vec![f32::NAN, 5.0],
            offset: 0.0,
        },
        DashPattern {
            array: vec![f32::INFINITY, 5.0],
            offset: 0.0,
        },
        DashPattern {
            array: vec![5.0, 5.0],
            offset: f32::NAN,
        },
        DashPattern {
            array: vec![5.0, 5.0],
            offset: f32::NEG_INFINITY,
        },
    ];
    for pattern in &bad_patterns {
        assert_eq!(
            dash_polyline(&line, pattern),
            Err(StrokeError::InvalidDashPattern),
            "expected InvalidDashPattern for {pattern:?}"
        );
    }

    // Non-finite polyline coordinates
    let bad_line = Polyline::new(vec![Point::new(0.0, 0.0), Point::new(f32::NAN, 0.0)], false);
    assert_eq!(
        dash_polyline(
            &bad_line,
            &DashPattern {
                array: vec![5.0, 5.0],
                offset: 0.0,
            }
        ),
        Err(StrokeError::NonFiniteCoordinate)
    );

    // Zero-length entries inside valid non-zero-sum array do not infinite-loop.
    let zero_entries = dash_polyline(
        &line,
        &DashPattern {
            array: vec![0.0, 5.0, 5.0, 0.0],
            offset: 0.0,
        },
    )
    .unwrap();
    assert_eq!(zero_entries.len(), 2);
    assert_point_close(zero_entries[0].points[0], Point::new(5.0, 0.0), 1e-4);
    assert_point_close(zero_entries[0].points[1], Point::new(10.0, 0.0), 1e-4);
    assert_point_close(zero_entries[1].points[0], Point::new(15.0, 0.0), 1e-4);
    assert_point_close(zero_entries[1].points[1], Point::new(20.0, 0.0), 1e-4);

    // Zero-length gap yields continuous dash across full line without breaking.
    let solid_zero_gap = dash_polyline(
        &line,
        &DashPattern {
            array: vec![5.0, 0.0],
            offset: 0.0,
        },
    )
    .unwrap();
    assert_eq!(solid_zero_gap.len(), 1);
    assert_point_close(solid_zero_gap[0].points[0], Point::new(0.0, 0.0), 1e-4);
    assert_point_close(solid_zero_gap[0].points[1], Point::new(20.0, 0.0), 1e-4);

    // Degenerate polylines (empty, single-point, duplicate zero-length segments)
    assert!(
        dash_polyline(
            &Polyline::new(vec![], false),
            &DashPattern {
                array: vec![5.0, 5.0],
                offset: 0.0,
            }
        )
        .unwrap()
        .is_empty()
    );
    assert!(
        dash_polyline(
            &Polyline::new(vec![Point::new(1.0, 2.0), Point::new(1.0, 2.0)], false),
            &DashPattern {
                array: vec![5.0, 5.0],
                offset: 0.0,
            }
        )
        .unwrap()
        .is_empty()
    );
}

#[test]
fn dash_tiny_period_clamps_bounded_and_fast() {
    let long_line = Polyline::new(
        vec![Point::new(0.0, 0.0), Point::new(1_000_000.0, 0.0)],
        false,
    );
    let tiny = DashPattern {
        array: vec![0.001, 0.001],
        offset: 0.0,
    };

    let start = std::time::Instant::now();
    let dashes = dash_polyline(&long_line, &tiny).unwrap();
    let elapsed = start.elapsed();

    assert!(!dashes.is_empty());
    assert!(
        dashes.len() <= 16_384,
        "expected bounded dash count, got {}",
        dashes.len()
    );
    assert!(
        elapsed < std::time::Duration::from_secs(2),
        "dash_polyline took too long on tiny cycle: {elapsed:?}"
    );
}

#[test]
fn stroke_dashed_polyline_ribbons_and_error_propagation() {
    let line = Polyline::new(vec![Point::new(10.0, 20.0), Point::new(60.0, 20.0)], false);
    let pattern = DashPattern {
        array: vec![10.0, 10.0],
        offset: 0.0,
    };
    let style = StrokeStyle {
        width: 4.0,
        cap: LineCap::Butt,
        join: LineJoin::Miter,
        miter_limit: 4.0,
    };

    let ribbons = stroke_dashed_polyline(&line, style, &pattern).unwrap();
    assert_eq!(ribbons.len(), 3);
    assert!(ribbons.iter().all(|r| r.closed));
    // Expected area = 3 dashes * length 10 * width 4 = 120
    let area = supersampled_area(&ribbons, 80, 40, 4);
    assert!(
        ((area - 120.0).abs() / 120.0) < 0.02,
        "dashed stroke area {area} vs 120.0"
    );

    // Propagates style validation errors
    assert_eq!(
        stroke_dashed_polyline(
            &line,
            StrokeStyle {
                width: 0.0,
                ..style
            },
            &pattern
        ),
        Err(StrokeError::InvalidWidth)
    );
    assert_eq!(
        stroke_dashed_polyline(
            &line,
            StrokeStyle {
                miter_limit: -1.0,
                ..style
            },
            &pattern
        ),
        Err(StrokeError::InvalidMiterLimit)
    );
    assert_eq!(
        stroke_dashed_polyline(
            &line,
            style,
            &DashPattern {
                array: vec![0.0],
                offset: 0.0
            }
        ),
        Err(StrokeError::InvalidDashPattern)
    );
}
