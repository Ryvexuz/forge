use std::f64::consts::{FRAC_PI_2, FRAC_PI_4, PI, TAU};

use brush_engine::dab::RoundDab;
use brush_engine::symmetry::{
    MAX_RADIAL_SEGMENTS, MIN_RADIAL_SEGMENTS, Symmetry, SymmetryError, SymmetryMode,
};

const EPS: f64 = 1e-10;

fn assert_point_close(actual: [f64; 2], expected: [f64; 2]) {
    let dist = (actual[0] - expected[0]).hypot(actual[1] - expected[1]);
    assert!(
        dist < EPS,
        "point mismatch: actual={actual:?}, expected={expected:?}, dist={dist}"
    );
}

fn assert_dir_close(actual_angle: f64, expected_angle: f64) {
    let (as_, ac) = actual_angle.sin_cos();
    let (es, ec) = expected_angle.sin_cos();
    let dist = (as_ - es).hypot(ac - ec);
    assert!(
        dist < EPS,
        "angle mismatch: actual={actual_angle}, expected={expected_angle}, dir_dist={dist}"
    );
}

#[test]
fn copy_counts_for_all_modes() {
    let cases = [
        (SymmetryMode::None, 1),
        (SymmetryMode::MirrorX, 2),
        (SymmetryMode::MirrorY, 2),
        (SymmetryMode::MirrorXY, 4),
        (SymmetryMode::Radial { segments: 2 }, 2),
        (SymmetryMode::Radial { segments: 6 }, 6),
        (SymmetryMode::Radial { segments: 64 }, 64),
        (SymmetryMode::RadialMirror { segments: 2 }, 4),
        (SymmetryMode::RadialMirror { segments: 5 }, 10),
        (SymmetryMode::RadialMirror { segments: 64 }, 128),
    ];
    for (mode, expected) in cases {
        let sym = Symmetry::new(mode, [10.0, -5.0], 0.3).unwrap();
        assert_eq!(sym.copy_count(), expected, "mode={mode:?}");
        assert_eq!(sym.instances([13.0, 2.0]).len(), expected, "mode={mode:?}");
        assert_eq!(
            sym.instances_with_angle([13.0, 2.0], 0.7).len(),
            expected,
            "mode={mode:?}"
        );
    }
}

#[test]
fn none_mode_returns_exact_original() {
    let sym = Symmetry::new(SymmetryMode::None, [100.0, 200.0], 1.2).unwrap();
    let p = [3.5, -7.25];
    assert_eq!(sym.instances(p), vec![p]);
    assert_eq!(sym.instances_with_angle(p, 0.42), vec![(p, 0.42)]);
}

#[test]
fn mirror_x_positions_with_shifted_center() {
    let sym = Symmetry::new(SymmetryMode::MirrorX, [10.0, 20.0], 0.0).unwrap();
    let p = [14.0, 25.0];
    let pts = sym.instances(p);
    assert_eq!(pts.len(), 2);
    assert_eq!(pts[0], p);
    assert_point_close(pts[1], [6.0, 25.0]);
}

#[test]
fn mirror_y_positions_with_shifted_center() {
    let sym = Symmetry::new(SymmetryMode::MirrorY, [10.0, 20.0], 0.0).unwrap();
    let p = [14.0, 25.0];
    let pts = sym.instances(p);
    assert_eq!(pts.len(), 2);
    assert_eq!(pts[0], p);
    assert_point_close(pts[1], [14.0, 15.0]);
}

#[test]
fn mirror_xy_positions_all_four_quadrants() {
    let sym = Symmetry::new(SymmetryMode::MirrorXY, [5.0, -3.0], 0.0).unwrap();
    let p = [8.0, 1.0];
    let pts = sym.instances(p);
    assert_eq!(pts.len(), 4);
    assert_eq!(pts[0], p);
    assert_point_close(pts[1], [2.0, 1.0]);
    assert_point_close(pts[2], [8.0, -7.0]);
    assert_point_close(pts[3], [2.0, -7.0]);
}

#[test]
fn mirror_x_with_rotated_axis() {
    // Rotating the frame by +pi/4 puts the local Y axis along y = -x.
    // Reflecting (3, 0) across y = -x yields (0, -3).
    let sym = Symmetry::new(SymmetryMode::MirrorX, [0.0, 0.0], FRAC_PI_4).unwrap();
    let pts = sym.instances([3.0, 0.0]);
    assert_point_close(pts[0], [3.0, 0.0]);
    assert_point_close(pts[1], [0.0, -3.0]);
}

#[test]
fn mirror_y_with_rotated_axis() {
    // Rotating the frame by +pi/4 puts the local X axis along y = x.
    // Reflecting (3, 0) across y = x yields (0, 3).
    let sym = Symmetry::new(SymmetryMode::MirrorY, [0.0, 0.0], FRAC_PI_4).unwrap();
    let pts = sym.instances([3.0, 0.0]);
    assert_point_close(pts[0], [3.0, 0.0]);
    assert_point_close(pts[1], [0.0, 3.0]);
}

#[test]
fn mirror_xy_with_rotated_axis_and_center() {
    let center = [2.0, -1.0];
    let sym = Symmetry::new(SymmetryMode::MirrorXY, center, FRAC_PI_4).unwrap();
    let p = [5.0, -1.0]; // offset (3, 0)
    let pts = sym.instances(p);
    assert_point_close(pts[0], [5.0, -1.0]);
    assert_point_close(pts[1], [2.0, -4.0]); // across y-1 = -(x-2)
    assert_point_close(pts[2], [2.0, 2.0]); // across y-1 = x-2
    assert_point_close(pts[3], [-1.0, -1.0]); // 180 deg
}

#[test]
fn mirror_reflection_is_an_involution() {
    for mode in [SymmetryMode::MirrorX, SymmetryMode::MirrorY] {
        let sym = Symmetry::new(mode, [-4.5, 7.25], 0.83).unwrap();
        let p = [1.2, -3.4];
        let angle = 0.61;
        let first = sym.instances_with_angle(p, angle);
        let second = sym.instances_with_angle(first[1].0, first[1].1);
        assert_point_close(second[1].0, p);
        assert_dir_close(second[1].1, angle);
    }
}

#[test]
fn radial_instances_lie_on_circle_at_equal_angles() {
    let center = [12.0, -8.0];
    let segments = 7;
    let sym = Symmetry::new(SymmetryMode::Radial { segments }, center, 0.0).unwrap();
    let p = [17.0, -5.0];
    let radius = (p[0] - center[0]).hypot(p[1] - center[1]);
    let base_angle = (p[1] - center[1]).atan2(p[0] - center[0]);

    let pts = sym.instances(p);
    assert_eq!(pts.len(), segments as usize);
    assert_eq!(pts[0], p);

    for (k, pt) in pts.iter().enumerate() {
        let dx = pt[0] - center[0];
        let dy = pt[1] - center[1];
        assert!((dx.hypot(dy) - radius).abs() < EPS, "k={k} off circle");
        let expected_angle = base_angle + TAU * (k as f64) / f64::from(segments);
        assert_dir_close(dy.atan2(dx), expected_angle);
    }
}

#[test]
fn radial_is_independent_of_axis_angle() {
    let center = [3.0, 4.0];
    let p = [8.0, 1.0];
    let a = Symmetry::new(SymmetryMode::Radial { segments: 5 }, center, 0.0).unwrap();
    let b = Symmetry::new(SymmetryMode::Radial { segments: 5 }, center, 1.1).unwrap();
    for ((pa, aa), (pb, ab)) in a
        .instances_with_angle(p, 0.25)
        .into_iter()
        .zip(b.instances_with_angle(p, 0.25))
    {
        assert_point_close(pa, pb);
        assert_dir_close(aa, ab);
    }
}

#[test]
fn radial_mirror_emits_2n_copies_on_circle_with_radial_prefix() {
    let center = [-5.0, 6.0];
    let segments = 6;
    let radial = Symmetry::new(SymmetryMode::Radial { segments }, center, 0.4).unwrap();
    let radial_mirror =
        Symmetry::new(SymmetryMode::RadialMirror { segments }, center, 0.4).unwrap();
    let p = [1.5, 9.2];
    let radius = (p[0] - center[0]).hypot(p[1] - center[1]);

    let r_out = radial.instances_with_angle(p, 0.3);
    let rm_out = radial_mirror.instances_with_angle(p, 0.3);
    assert_eq!(rm_out.len(), 2 * segments as usize);
    assert_eq!(rm_out[0], (p, 0.3));

    for (a, b) in r_out.iter().zip(rm_out.iter()) {
        assert_point_close(a.0, b.0);
        assert_dir_close(a.1, b.1);
    }
    for (pt, _) in &rm_out {
        let dist = (pt[0] - center[0]).hypot(pt[1] - center[1]);
        assert!((dist - radius).abs() < EPS);
    }
}

#[test]
fn radial_mirror_two_segments_matches_mirror_xy_set() {
    let center = [2.0, -3.0];
    let axis = 0.37;
    let p = [6.0, 2.0];
    let dab_angle = 0.9;

    let xy = Symmetry::new(SymmetryMode::MirrorXY, center, axis)
        .unwrap()
        .instances_with_angle(p, dab_angle);
    let rm = Symmetry::new(SymmetryMode::RadialMirror { segments: 2 }, center, axis)
        .unwrap()
        .instances_with_angle(p, dab_angle);

    assert_eq!(xy.len(), 4);
    assert_eq!(rm.len(), 4);
    for (ep, ea) in &xy {
        let found = rm.iter().any(|(ap, aa)| {
            (ap[0] - ep[0]).hypot(ap[1] - ep[1]) < EPS
                && (aa.sin() - ea.sin()).hypot(aa.cos() - ea.cos()) < EPS
        });
        assert!(
            found,
            "missing pair ({ep:?}, {ea}) in RadialMirror(2): {rm:?}"
        );
    }
}

#[test]
fn radial_mirror_rotated_axis_reflects_each_sector() {
    let sym = Symmetry::new(
        SymmetryMode::RadialMirror { segments: 3 },
        [0.0, 0.0],
        FRAC_PI_4,
    )
    .unwrap();
    let p = [2.0, 0.0];
    let out = sym.instances_with_angle(p, 0.0);
    assert_eq!(out.len(), 6);
    // First mirrored copy (k = 0) reflects (2, 0) across line y = x to (0, 2),
    // and reflects angle 0 to pi/2.
    assert_point_close(out[3].0, [0.0, 2.0]);
    assert_dir_close(out[3].1, FRAC_PI_2);
}

#[test]
fn point_at_center_collapses_all_positions_to_center() {
    let center = [42.0, -17.5];
    for mode in [
        SymmetryMode::None,
        SymmetryMode::MirrorX,
        SymmetryMode::MirrorY,
        SymmetryMode::MirrorXY,
        SymmetryMode::Radial { segments: 8 },
        SymmetryMode::RadialMirror { segments: 8 },
    ] {
        let sym = Symmetry::new(mode, center, 0.55).unwrap();
        let pts = sym.instances(center);
        assert_eq!(pts.len(), sym.copy_count());
        for pt in pts {
            assert_point_close(pt, center);
        }
    }
}

#[test]
fn mirror_angles_without_rotation() {
    let dab_angle = 0.6;
    let mx = Symmetry::new(SymmetryMode::MirrorX, [0.0, 0.0], 0.0)
        .unwrap()
        .instances_with_angle([1.0, 2.0], dab_angle);
    assert_eq!(mx[0].1, dab_angle);
    assert_dir_close(mx[1].1, PI - dab_angle);

    let my = Symmetry::new(SymmetryMode::MirrorY, [0.0, 0.0], 0.0)
        .unwrap()
        .instances_with_angle([1.0, 2.0], dab_angle);
    assert_eq!(my[0].1, dab_angle);
    assert_dir_close(my[1].1, -dab_angle);

    let mxy = Symmetry::new(SymmetryMode::MirrorXY, [0.0, 0.0], 0.0)
        .unwrap()
        .instances_with_angle([1.0, 2.0], dab_angle);
    assert_eq!(mxy[0].1, dab_angle);
    assert_dir_close(mxy[1].1, PI - dab_angle);
    assert_dir_close(mxy[2].1, -dab_angle);
    assert_dir_close(mxy[3].1, dab_angle + PI);
}

#[test]
fn mirror_angles_with_rotated_axis() {
    let axis = FRAC_PI_4;
    let dab_angle = 0.2;
    let mxy = Symmetry::new(SymmetryMode::MirrorXY, [0.0, 0.0], axis)
        .unwrap()
        .instances_with_angle([2.0, 1.0], dab_angle);
    assert_eq!(mxy[0].1, dab_angle);
    assert_dir_close(mxy[1].1, 2.0 * axis + PI - dab_angle);
    assert_dir_close(mxy[2].1, 2.0 * axis - dab_angle);
    assert_dir_close(mxy[3].1, dab_angle + PI);
}

#[test]
fn radial_angles_advance_by_step() {
    let segments = 5;
    let dab_angle = -0.35;
    let sym = Symmetry::new(SymmetryMode::Radial { segments }, [0.0, 0.0], 0.0).unwrap();
    let out = sym.instances_with_angle([4.0, 0.0], dab_angle);
    for (k, (_, angle)) in out.iter().enumerate() {
        assert_dir_close(*angle, dab_angle + TAU * (k as f64) / f64::from(segments));
    }
}

#[test]
fn instances_matches_positions_from_instances_with_angle() {
    let p = [7.25, -4.5];
    for mode in [
        SymmetryMode::None,
        SymmetryMode::MirrorX,
        SymmetryMode::MirrorY,
        SymmetryMode::MirrorXY,
        SymmetryMode::Radial { segments: 9 },
        SymmetryMode::RadialMirror { segments: 6 },
    ] {
        let sym = Symmetry::new(mode, [1.5, 2.5], -0.4).unwrap();
        let pts = sym.instances(p);
        let with_angle = sym.instances_with_angle(p, 1.23);
        let extracted: Vec<[f64; 2]> = with_angle.into_iter().map(|(pt, _)| pt).collect();
        assert_eq!(pts, extracted, "mode={mode:?}");
    }
}

#[test]
fn non_finite_center_or_angle_rejected() {
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(
            Symmetry::new(SymmetryMode::None, [bad, 0.0], 0.0),
            Err(SymmetryError::NonFinite)
        );
        assert_eq!(
            Symmetry::new(SymmetryMode::None, [0.0, bad], 0.0),
            Err(SymmetryError::NonFinite)
        );
        assert_eq!(
            Symmetry::new(SymmetryMode::MirrorX, [0.0, 0.0], bad),
            Err(SymmetryError::NonFinite)
        );
    }
}

#[test]
fn bad_radial_segment_counts_rejected() {
    for bad in [0, 1, 65, 100, u32::MAX] {
        assert_eq!(
            Symmetry::new(SymmetryMode::Radial { segments: bad }, [0.0, 0.0], 0.0),
            Err(SymmetryError::BadSegments(bad))
        );
        assert_eq!(
            Symmetry::new(
                SymmetryMode::RadialMirror { segments: bad },
                [0.0, 0.0],
                0.0
            ),
            Err(SymmetryError::BadSegments(bad))
        );
    }
    assert!(
        Symmetry::new(
            SymmetryMode::Radial {
                segments: MIN_RADIAL_SEGMENTS
            },
            [0.0, 0.0],
            0.0
        )
        .is_ok()
    );
    assert!(
        Symmetry::new(
            SymmetryMode::RadialMirror {
                segments: MAX_RADIAL_SEGMENTS
            },
            [0.0, 0.0],
            0.0
        )
        .is_ok()
    );
}

#[test]
fn symmetry_error_formats_and_implements_std_error() {
    let non_finite: &dyn std::error::Error = &SymmetryError::NonFinite;
    assert!(!non_finite.to_string().is_empty());

    let bad_seg: &dyn std::error::Error = &SymmetryError::BadSegments(1);
    let msg = bad_seg.to_string();
    assert!(msg.contains("1"));
    assert!(msg.contains("2"));
    assert!(msg.contains("64"));
}

#[test]
fn deterministic_across_repeated_calls() {
    let sym = Symmetry::new(
        SymmetryMode::RadialMirror { segments: 11 },
        [3.0, -2.0],
        0.7,
    )
    .unwrap();
    let p = [9.0, 4.0];
    let first = sym.instances_with_angle(p, 0.5);
    let second = sym.instances_with_angle(p, 0.5);
    assert_eq!(first, second);
}

#[test]
fn stamped_mirror_xy_dabs_are_symmetric_in_pixels() {
    let size = 33usize;
    let center = (size / 2) as f64;
    let sym = Symmetry::new(SymmetryMode::MirrorXY, [center, center], 0.0).unwrap();
    let dab = RoundDab::new(5.0, 1.0, 0.5, 1.0).unwrap();
    let mut pixels = vec![0u8; size * size * 4];
    for pt in sym.instances([center + 6.0, center + 4.0]) {
        dab.stamp(&mut pixels, size, size, pt, [255, 100, 40])
            .unwrap();
    }
    let alpha_at = |x: usize, y: usize| pixels[(y * size + x) * 4 + 3];
    for y in 0..size {
        for x in 0..size {
            let a = alpha_at(x, y);
            assert_eq!(a, alpha_at(size - 1 - x, y));
            assert_eq!(a, alpha_at(x, size - 1 - y));
            assert_eq!(a, alpha_at(size - 1 - x, size - 1 - y));
        }
    }
    assert!(alpha_at(16 + 6, 16 + 4) > 0);
}
