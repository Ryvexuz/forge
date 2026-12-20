use std::error::Error;

use brush_engine::stroke_spacing::{
    DabPlacement, MAX_DABS_PER_SEGMENT, MIN_EFFECTIVE_SPACING_PX, SpacingConfig, SpacingError,
    StrokePoint, StrokeSpacer,
};

const EPS: f64 = 1e-9;

fn pt(x: f64, y: f64, pressure: f64) -> StrokePoint {
    StrokePoint { x, y, pressure }
}

fn default_cfg() -> SpacingConfig {
    SpacingConfig {
        spacing_ratio: 0.5,
        min_spacing_px: 1.0,
        base_radius_px: 20.0,
    }
}

fn run_stroke(cfg: SpacingConfig, points: &[StrokePoint]) -> (Vec<DabPlacement>, f64) {
    let mut spacer = StrokeSpacer::new(cfg).expect("valid config");
    let mut dabs = Vec::new();
    for &p in points {
        dabs.extend(spacer.add_point(p).expect("valid point"));
    }
    dabs.extend(spacer.finish());
    (dabs, spacer.total_length())
}

#[test]
fn single_point_emits_one_dab_and_finish_is_empty() {
    let mut spacer = StrokeSpacer::new(default_cfg()).unwrap();
    let first = spacer.add_point(pt(12.5, -3.25, 0.7)).unwrap();
    assert_eq!(first.len(), 1);
    assert_eq!(
        first[0],
        DabPlacement {
            x: 12.5,
            y: -3.25,
            pressure: 0.7,
            distance_along: 0.0,
            index: 0,
        }
    );
    assert_eq!(spacer.total_length(), 0.0);
    assert!(spacer.finish().is_empty());
    assert!(spacer.finish().is_empty());
    assert_eq!(spacer.total_length(), 0.0);
}

#[test]
fn finish_on_empty_stroke_is_empty() {
    let mut spacer = StrokeSpacer::new(default_cfg()).unwrap();
    assert!(spacer.finish().is_empty());
    assert_eq!(spacer.total_length(), 0.0);
}

#[test]
fn straight_line_exact_dab_count() {
    // spacing = max(1.0, 0.5 * 20.0 * 1.0) = 10.0
    // Line length = 100.0 => dabs at 0, 10, 20, ..., 100 => 11 dabs.
    let (dabs, total) = run_stroke(default_cfg(), &[pt(0.0, 0.0, 1.0), pt(100.0, 0.0, 1.0)]);
    assert_eq!(dabs.len(), 11);
    assert!((total - 100.0).abs() < EPS);
    for (i, dab) in dabs.iter().enumerate() {
        let expected_x = i as f64 * 10.0;
        assert!((dab.x - expected_x).abs() < EPS);
        assert!((dab.y - 0.0).abs() < EPS);
        assert!((dab.distance_along - expected_x).abs() < EPS);
        assert_eq!(dab.index, i as u64);
    }
}

#[test]
fn no_tail_dab_when_segment_shorter_than_remainder() {
    // spacing = 10.0, length = 25.0 => dabs at 0, 10, 20 (no tail dab at 25).
    let (dabs, total) = run_stroke(default_cfg(), &[pt(0.0, 0.0, 1.0), pt(25.0, 0.0, 1.0)]);
    assert_eq!(dabs.len(), 3);
    assert!((dabs.last().unwrap().x - 20.0).abs() < EPS);
    assert!((total - 25.0).abs() < EPS);
}

#[test]
fn first_dab_at_distance_zero() {
    let (dabs, _) = run_stroke(default_cfg(), &[pt(42.0, 99.0, 0.5), pt(142.0, 99.0, 0.5)]);
    assert!(!dabs.is_empty());
    assert_eq!(dabs[0].distance_along, 0.0);
    assert_eq!(dabs[0].x, 42.0);
    assert_eq!(dabs[0].y, 99.0);
    assert_eq!(dabs[0].index, 0);
}

#[test]
fn collinear_subdivision_invariance_constant_pressure() {
    let cfg = SpacingConfig {
        spacing_ratio: 0.35,
        min_spacing_px: 0.5,
        base_radius_px: 18.0,
    };
    let start = pt(3.0, -7.0, 0.8);
    let end = pt(123.0, 83.0, 0.8);

    let (coarse, coarse_len) = run_stroke(cfg, &[start, end]);

    let mut fine_pts = Vec::new();
    let subdivisions = 37;
    for i in 0..=subdivisions {
        let t = i as f64 / subdivisions as f64;
        fine_pts.push(pt(
            start.x + (end.x - start.x) * t,
            start.y + (end.y - start.y) * t,
            0.8,
        ));
    }
    let (fine, fine_len) = run_stroke(cfg, &fine_pts);

    assert_eq!(coarse.len(), fine.len());
    assert!((coarse_len - fine_len).abs() < EPS);
    for (a, b) in coarse.iter().zip(fine.iter()) {
        assert!((a.x - b.x).abs() < EPS, "x mismatch: {} vs {}", a.x, b.x);
        assert!((a.y - b.y).abs() < EPS, "y mismatch: {} vs {}", a.y, b.y);
        assert!((a.pressure - b.pressure).abs() < EPS);
        assert!((a.distance_along - b.distance_along).abs() < EPS);
        assert_eq!(a.index, b.index);
    }
}

#[test]
fn collinear_subdivision_invariance_varying_pressure() {
    let cfg = SpacingConfig {
        spacing_ratio: 0.4,
        min_spacing_px: 0.25,
        base_radius_px: 15.0,
    };
    let start = pt(0.0, 0.0, 0.2);
    let end = pt(90.0, 120.0, 0.95);

    let (coarse, coarse_len) = run_stroke(cfg, &[start, end]);

    let mut fine_pts = Vec::new();
    let subdivisions = 29;
    for i in 0..=subdivisions {
        let t = i as f64 / subdivisions as f64;
        fine_pts.push(pt(
            start.x + (end.x - start.x) * t,
            start.y + (end.y - start.y) * t,
            start.pressure + (end.pressure - start.pressure) * t,
        ));
    }
    let (fine, fine_len) = run_stroke(cfg, &fine_pts);

    assert_eq!(coarse.len(), fine.len());
    assert!((coarse_len - fine_len).abs() < EPS);
    for (a, b) in coarse.iter().zip(fine.iter()) {
        assert!((a.x - b.x).abs() < EPS, "x mismatch: {} vs {}", a.x, b.x);
        assert!((a.y - b.y).abs() < EPS, "y mismatch: {} vs {}", a.y, b.y);
        assert!((a.pressure - b.pressure).abs() < EPS);
        assert!((a.distance_along - b.distance_along).abs() < EPS);
        assert_eq!(a.index, b.index);
    }
}

#[test]
fn l_shaped_corner_carries_distance_along_path() {
    // spacing = 10.0
    // (0,0) -> (15,0) -> (15,15) => total length 30.0
    // dabs at distance 0 -> (0,0), 10 -> (10,0), 20 -> (15,5), 30 -> (15,15)
    let (dabs, total) = run_stroke(
        default_cfg(),
        &[pt(0.0, 0.0, 1.0), pt(15.0, 0.0, 1.0), pt(15.0, 15.0, 1.0)],
    );
    assert_eq!(dabs.len(), 4);
    assert!((total - 30.0).abs() < EPS);

    let expected = [
        (0.0, 0.0, 0.0),
        (10.0, 0.0, 10.0),
        (15.0, 5.0, 20.0),
        (15.0, 15.0, 30.0),
    ];
    for (dab, (ex, ey, ed)) in dabs.iter().zip(expected) {
        assert!((dab.x - ex).abs() < EPS);
        assert!((dab.y - ey).abs() < EPS);
        assert!((dab.distance_along - ed).abs() < EPS);
    }
}

#[test]
fn zero_length_segments_absorbed() {
    let mut spacer = StrokeSpacer::new(default_cfg()).unwrap();
    let d0 = spacer.add_point(pt(0.0, 0.0, 1.0)).unwrap();
    assert_eq!(d0.len(), 1);

    // Duplicate start point (including different pressure) emits nothing.
    assert!(spacer.add_point(pt(0.0, 0.0, 1.0)).unwrap().is_empty());
    assert!(spacer.add_point(pt(0.0, 0.0, 0.2)).unwrap().is_empty());
    assert_eq!(spacer.total_length(), 0.0);

    let d1 = spacer.add_point(pt(15.0, 0.0, 1.0)).unwrap();
    assert_eq!(d1.len(), 1);
    assert!((d1[0].x - 10.0).abs() < EPS);

    // Duplicate mid-stroke point emits nothing and preserves carry-over remainder.
    assert!(spacer.add_point(pt(15.0, 0.0, 1.0)).unwrap().is_empty());
    assert!(spacer.add_point(pt(15.0, 0.0, 0.1)).unwrap().is_empty());
    assert!((spacer.total_length() - 15.0).abs() < EPS);

    let d2 = spacer.add_point(pt(30.0, 0.0, 1.0)).unwrap();
    assert_eq!(d2.len(), 2);
    assert!((d2[0].x - 20.0).abs() < EPS);
    assert!((d2[1].x - 30.0).abs() < EPS);
    assert!((spacer.total_length() - 30.0).abs() < EPS);
}

#[test]
fn constant_pressure_spacing() {
    // ratio 0.5 * radius 20.0 * pressure 0.4 = 4.0 px spacing.
    let (dabs, total) = run_stroke(default_cfg(), &[pt(0.0, 0.0, 0.4), pt(40.0, 0.0, 0.4)]);
    assert_eq!(dabs.len(), 11);
    assert!((total - 40.0).abs() < EPS);
    for w in dabs.windows(2) {
        let gap = w[1].distance_along - w[0].distance_along;
        assert!((gap - 4.0).abs() < EPS, "expected 4.0 gap, got {gap}");
        assert!((w[1].pressure - 0.4).abs() < EPS);
    }
}

#[test]
fn pressure_ramp_increases_spacing() {
    let cfg = SpacingConfig {
        spacing_ratio: 0.5,
        min_spacing_px: 1.0,
        base_radius_px: 20.0,
    };
    let (dabs, _) = run_stroke(cfg, &[pt(0.0, 0.0, 0.1), pt(100.0, 0.0, 1.0)]);
    assert!(dabs.len() >= 5);

    let gaps: Vec<f64> = dabs
        .windows(2)
        .map(|w| w[1].distance_along - w[0].distance_along)
        .collect();
    for pair in gaps.windows(2) {
        assert!(
            pair[1] > pair[0],
            "expected strictly increasing gaps along rising pressure ramp: {gaps:?}"
        );
    }
    for (dab, &gap) in dabs.iter().zip(gaps.iter()) {
        let expected_gap = (cfg.spacing_ratio * cfg.base_radius_px * dab.pressure)
            .max(cfg.min_spacing_px)
            .max(MIN_EFFECTIVE_SPACING_PX);
        assert!((gap - expected_gap).abs() < EPS);
    }
}

#[test]
fn pressure_zero_uses_min_spacing() {
    let cfg = SpacingConfig {
        spacing_ratio: 0.5,
        min_spacing_px: 2.5,
        base_radius_px: 20.0,
    };
    let (dabs, _) = run_stroke(cfg, &[pt(0.0, 0.0, 0.0), pt(10.0, 0.0, 0.0)]);
    assert_eq!(dabs.len(), 5);
    for (i, dab) in dabs.iter().enumerate() {
        assert!((dab.distance_along - i as f64 * 2.5).abs() < EPS);
        assert_eq!(dab.pressure, 0.0);
    }
}

#[test]
fn pressure_zero_and_min_zero_clamps_to_epsilon() {
    let cfg = SpacingConfig {
        spacing_ratio: 0.5,
        min_spacing_px: 0.0,
        base_radius_px: 20.0,
    };
    // Segment length = 1e-5 => 10 clamped steps of 1e-6 => 11 dabs (terminates cleanly).
    let len = 10.0 * MIN_EFFECTIVE_SPACING_PX;
    let (dabs, total) = run_stroke(cfg, &[pt(0.0, 0.0, 0.0), pt(len, 0.0, 0.0)]);
    assert!((total - len).abs() < 1e-15);
    assert!(
        (dabs.len() as isize - 11).abs() <= 1,
        "expected ~11 dabs with 1e-6 clamp, got {}",
        dabs.len()
    );
    for w in dabs.windows(2) {
        let gap = w[1].distance_along - w[0].distance_along;
        assert!((gap - MIN_EFFECTIVE_SPACING_PX).abs() < 1e-12);
    }
}

#[test]
fn distance_along_is_monotone() {
    let pts = [
        pt(0.0, 0.0, 0.2),
        pt(13.0, 7.0, 0.9),
        pt(13.0, 7.0, 0.9),
        pt(-5.0, 42.0, 0.0),
        pt(60.0, 42.0, 1.0),
        pt(80.0, -10.0, 0.35),
    ];
    let (dabs, total) = run_stroke(default_cfg(), &pts);
    assert!(dabs.len() > 10);
    assert_eq!(dabs[0].distance_along, 0.0);
    for w in dabs.windows(2) {
        assert!(w[1].distance_along >= w[0].distance_along);
    }
    assert!(dabs.last().unwrap().distance_along <= total + EPS);
}

#[test]
fn indices_are_strictly_increasing() {
    let pts = [
        pt(0.0, 0.0, 0.5),
        pt(25.0, 0.0, 0.8),
        pt(25.0, 30.0, 0.3),
        pt(5.0, 50.0, 1.0),
    ];
    let (dabs, _) = run_stroke(default_cfg(), &pts);
    assert!(dabs.len() > 5);
    assert_eq!(dabs[0].index, 0);
    for w in dabs.windows(2) {
        assert_eq!(w[1].index, w[0].index + 1);
    }
}

#[test]
fn reset_clears_state_and_preserves_config() {
    let cfg = default_cfg();
    let mut spacer = StrokeSpacer::new(cfg).unwrap();
    let mut stroke1 = spacer.add_point(pt(0.0, 0.0, 1.0)).unwrap();
    stroke1.extend(spacer.add_point(pt(55.0, 0.0, 1.0)).unwrap());
    stroke1.extend(spacer.finish());
    assert!((spacer.total_length() - 55.0).abs() < EPS);
    assert_eq!(stroke1.len(), 6);

    spacer.reset();
    assert_eq!(spacer.total_length(), 0.0);

    let mut stroke2 = spacer.add_point(pt(0.0, 0.0, 1.0)).unwrap();
    stroke2.extend(spacer.add_point(pt(55.0, 0.0, 1.0)).unwrap());
    stroke2.extend(spacer.finish());
    assert!((spacer.total_length() - 55.0).abs() < EPS);
    assert_eq!(stroke1, stroke2);
}

#[test]
fn error_non_finite_config_fields() {
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(
            StrokeSpacer::new(SpacingConfig {
                spacing_ratio: bad,
                ..default_cfg()
            })
            .unwrap_err(),
            SpacingError::NonFinite
        );
        assert_eq!(
            StrokeSpacer::new(SpacingConfig {
                min_spacing_px: bad,
                ..default_cfg()
            })
            .unwrap_err(),
            SpacingError::NonFinite
        );
        assert_eq!(
            StrokeSpacer::new(SpacingConfig {
                base_radius_px: bad,
                ..default_cfg()
            })
            .unwrap_err(),
            SpacingError::NonFinite
        );
    }
}

#[test]
fn error_pressure_out_of_range() {
    let mut spacer = StrokeSpacer::new(default_cfg()).unwrap();
    for bad_p in [-0.001, -1.0, 1.0001, 2.0] {
        assert_eq!(
            spacer.add_point(pt(0.0, 0.0, bad_p)).unwrap_err(),
            SpacingError::PressureOutOfRange
        );
    }
    assert_eq!(
        spacer.add_point(pt(0.0, 0.0, f64::NAN)).unwrap_err(),
        SpacingError::NonFinite
    );
    assert_eq!(
        spacer.add_point(pt(0.0, 0.0, f64::INFINITY)).unwrap_err(),
        SpacingError::NonFinite
    );
}

#[test]
fn error_non_positive_ratio() {
    for bad in [0.0, -0.0, -0.5] {
        assert_eq!(
            StrokeSpacer::new(SpacingConfig {
                spacing_ratio: bad,
                ..default_cfg()
            })
            .unwrap_err(),
            SpacingError::NonPositiveRatio
        );
    }
}

#[test]
fn error_non_positive_radius() {
    for bad in [0.0, -0.0, -10.0] {
        assert_eq!(
            StrokeSpacer::new(SpacingConfig {
                base_radius_px: bad,
                ..default_cfg()
            })
            .unwrap_err(),
            SpacingError::NonPositiveRadius
        );
    }
}

#[test]
fn error_negative_min() {
    for bad in [-1e-12, -1.0, -100.0] {
        assert_eq!(
            StrokeSpacer::new(SpacingConfig {
                min_spacing_px: bad,
                ..default_cfg()
            })
            .unwrap_err(),
            SpacingError::NegativeMin
        );
    }
}

#[test]
fn error_nan_coordinate_leaves_state_unchanged() {
    let mut spacer = StrokeSpacer::new(default_cfg()).unwrap();
    let d0 = spacer.add_point(pt(0.0, 0.0, 1.0)).unwrap();
    assert_eq!(d0.len(), 1);

    assert_eq!(
        spacer.add_point(pt(f64::NAN, 10.0, 1.0)).unwrap_err(),
        SpacingError::NonFinite
    );
    assert_eq!(
        spacer.add_point(pt(10.0, f64::NAN, 1.0)).unwrap_err(),
        SpacingError::NonFinite
    );
    assert_eq!(
        spacer.add_point(pt(f64::INFINITY, 0.0, 1.0)).unwrap_err(),
        SpacingError::NonFinite
    );
    assert_eq!(spacer.total_length(), 0.0);

    // State was preserved, so the next valid segment continues from (0, 0).
    let d1 = spacer.add_point(pt(20.0, 0.0, 1.0)).unwrap();
    assert_eq!(d1.len(), 2);
    assert!((d1[0].x - 10.0).abs() < EPS);
    assert!((d1[1].x - 20.0).abs() < EPS);
    assert_eq!(d1[0].index, 1);
    assert_eq!(d1[1].index, 2);
    assert!((spacer.total_length() - 20.0).abs() < EPS);
}

#[test]
fn error_non_finite_overflowing_segment_and_config_product() {
    assert_eq!(
        StrokeSpacer::new(SpacingConfig {
            spacing_ratio: 1e200,
            min_spacing_px: 0.0,
            base_radius_px: 1e200,
        })
        .unwrap_err(),
        SpacingError::NonFinite
    );

    let mut spacer = StrokeSpacer::new(default_cfg()).unwrap();
    spacer.add_point(pt(-f64::MAX, 0.0, 1.0)).unwrap();
    assert_eq!(
        spacer.add_point(pt(f64::MAX, 0.0, 1.0)).unwrap_err(),
        SpacingError::NonFinite
    );
    assert_eq!(spacer.total_length(), 0.0);
}

#[test]
fn long_stroke_count_matches_length_over_spacing() {
    let cfg = SpacingConfig {
        spacing_ratio: 0.25,
        min_spacing_px: 0.5,
        base_radius_px: 12.0,
    };
    let spacing = cfg.spacing_ratio * cfg.base_radius_px; // 3.0 px
    let mut pts = Vec::with_capacity(501);
    for i in 0..=500 {
        let x = i as f64 * 17.3;
        let y = (i as f64 * 0.13).sin() * 40.0;
        pts.push(pt(x, y, 1.0));
    }

    let (dabs, total) = run_stroke(cfg, &pts);
    let expected = (total / spacing) as isize + 1;
    let actual = dabs.len() as isize;
    assert!(
        (actual - expected).abs() <= 1,
        "expected dab count ~{expected} (len={total}, spacing={spacing}), got {actual}"
    );
}

#[test]
fn determinism_identical_runs_produce_bitwise_equal_output() {
    let cfg = SpacingConfig {
        spacing_ratio: 0.37,
        min_spacing_px: 0.75,
        base_radius_px: 16.5,
    };
    let mut pts = Vec::new();
    for i in 0..120 {
        let t = i as f64 * 0.25;
        let x = t * 11.0;
        let y = (t * 0.7).cos() * 25.0;
        let p = ((t * 0.4).sin() * 0.5 + 0.5).clamp(0.0, 1.0);
        pts.push(pt(x, y, p));
    }

    let (a, len_a) = run_stroke(cfg, &pts);
    let (b, len_b) = run_stroke(cfg, &pts);
    assert_eq!(len_a.to_bits(), len_b.to_bits());
    assert_eq!(a.len(), b.len());
    for (da, db) in a.iter().zip(b.iter()) {
        assert_eq!(da.x.to_bits(), db.x.to_bits());
        assert_eq!(da.y.to_bits(), db.y.to_bits());
        assert_eq!(da.pressure.to_bits(), db.pressure.to_bits());
        assert_eq!(da.distance_along.to_bits(), db.distance_along.to_bits());
        assert_eq!(da.index, db.index);
    }
}

#[test]
fn error_long_segment_zero_pressure_zero_min_leaves_state_unchanged() {
    let cfg = SpacingConfig {
        spacing_ratio: 0.5,
        min_spacing_px: 0.0,
        base_radius_px: 20.0,
    };
    let mut spacer = StrokeSpacer::new(cfg).unwrap();
    let d0 = spacer.add_point(pt(0.0, 0.0, 0.0)).unwrap();
    assert_eq!(d0.len(), 1);

    assert_eq!(
        spacer.add_point(pt(1000.0, 0.0, 0.0)).unwrap_err(),
        SpacingError::TooManyDabs
    );
    assert_eq!(spacer.total_length(), 0.0);

    // State was preserved, so a short segment still continues from (0, 0).
    let len = 5.0 * MIN_EFFECTIVE_SPACING_PX;
    let d1 = spacer.add_point(pt(len, 0.0, 0.0)).unwrap();
    assert_eq!(d1.len(), 5);
    assert_eq!(d1[0].index, 1);
    assert!((d1[0].distance_along - MIN_EFFECTIVE_SPACING_PX).abs() < 1e-12);
    assert!((spacer.total_length() - len).abs() < 1e-15);

    // Also rejects when only the endpoint drops to zero pressure.
    let mut ramp_spacer = StrokeSpacer::new(cfg).unwrap();
    ramp_spacer.add_point(pt(0.0, 0.0, 1.0)).unwrap();
    assert_eq!(
        ramp_spacer.add_point(pt(1000.0, 0.0, 0.0)).unwrap_err(),
        SpacingError::TooManyDabs
    );
    assert_eq!(ramp_spacer.total_length(), 0.0);
}

#[test]
fn error_huge_segment_1e18_leaves_state_unchanged() {
    let mut spacer = StrokeSpacer::new(default_cfg()).unwrap();
    let d0 = spacer.add_point(pt(0.0, 0.0, 1.0)).unwrap();
    assert_eq!(d0.len(), 1);

    assert_eq!(
        spacer.add_point(pt(1e18, 0.0, 1.0)).unwrap_err(),
        SpacingError::TooManyDabs
    );
    assert_eq!(spacer.total_length(), 0.0);

    // State was preserved, so the next valid segment continues from (0, 0).
    let d1 = spacer.add_point(pt(20.0, 0.0, 1.0)).unwrap();
    assert_eq!(d1.len(), 2);
    assert!((d1[0].x - 10.0).abs() < EPS);
    assert!((d1[1].x - 20.0).abs() < EPS);
    assert_eq!(d1[0].index, 1);
    assert_eq!(d1[1].index, 2);
    assert!((spacer.total_length() - 20.0).abs() < EPS);
}

#[test]
fn error_segment_just_over_max_dabs_and_large_remaining_stall() {
    let mut spacer = StrokeSpacer::new(default_cfg()).unwrap();
    spacer.add_point(pt(0.0, 0.0, 1.0)).unwrap();
    let spacing = 10.0;
    let over = (MAX_DABS_PER_SEGMENT as f64 + 1.0) * spacing;
    assert_eq!(
        spacer.add_point(pt(over, 0.0, 1.0)).unwrap_err(),
        SpacingError::TooManyDabs
    );
    assert_eq!(spacer.total_length(), 0.0);

    // When remaining equals a huge segment length and the endpoint drops to zero pressure,
    // remaining + MIN_EFFECTIVE_SPACING_PX would equal remaining in f64; must error cleanly.
    let huge_cfg = SpacingConfig {
        spacing_ratio: 1.0,
        min_spacing_px: 0.0,
        base_radius_px: 1e20,
    };
    let mut huge_spacer = StrokeSpacer::new(huge_cfg).unwrap();
    huge_spacer.add_point(pt(0.0, 0.0, 1.0)).unwrap();
    assert_eq!(
        huge_spacer.add_point(pt(1e20, 0.0, 0.0)).unwrap_err(),
        SpacingError::TooManyDabs
    );
    assert_eq!(huge_spacer.total_length(), 0.0);
}

#[test]
fn error_display_and_std_error_impl() {
    for err in [
        SpacingError::NonFinite,
        SpacingError::PressureOutOfRange,
        SpacingError::NonPositiveRatio,
        SpacingError::NonPositiveRadius,
        SpacingError::NegativeMin,
        SpacingError::TooManyDabs,
    ] {
        let msg = err.to_string();
        assert!(!msg.is_empty(), "empty Display for {err:?}");
        let _: &dyn Error = &err;
    }
}
