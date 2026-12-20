use std::error::Error;

use compositor::image::{ImageError, ImageRgba};
use compositor::lens::{LensError, LensModel, apply_distortion, apply_vignette, remove_distortion};

fn identity_lens(cx: f64, cy: f64, focal_px: f64) -> LensModel {
    LensModel {
        k1: 0.0,
        k2: 0.0,
        k3: 0.0,
        p1: 0.0,
        p2: 0.0,
        cx,
        cy,
        focal_px,
    }
}

fn make_pattern_image(width: usize, height: usize) -> ImageRgba {
    let mut pixels = Vec::with_capacity(width * height);
    for y in 0..height {
        for x in 0..width {
            let r = (x as f32 + 0.5) / width as f32;
            let g = (y as f32 + 0.5) / height as f32;
            let b = (((x ^ y) & 7) as f32) / 7.0;
            pixels.push([r, g, b, 1.0]);
        }
    }
    ImageRgba::from_pixels(width, height, width.max(height), pixels).expect("valid pattern image")
}

fn make_smooth_gradient(width: usize, height: usize) -> ImageRgba {
    let mut pixels = Vec::with_capacity(width * height);
    for y in 0..height {
        for x in 0..width {
            let u = x as f32 / (width - 1) as f32;
            let v = y as f32 / (height - 1) as f32;
            pixels.push([u, v, 0.25 + 0.5 * u * v, 1.0]);
        }
    }
    ImageRgba::from_pixels(width, height, width.max(height), pixels).expect("valid gradient image")
}

#[test]
fn zero_coefficients_pointwise_identity() {
    let lens = identity_lens(320.0, 240.0, 500.0);
    assert_eq!(lens.validate(), Ok(()));

    for gy in 0..=10 {
        for gx in 0..=10 {
            let pt = [gx as f64 * 64.0, gy as f64 * 48.0];
            assert_eq!(lens.distort_point(pt), pt);
            assert_eq!(lens.undistort_point(pt), Ok(pt));
        }
    }
}

#[test]
fn zero_coefficients_pixelwise_apply_and_remove_identity() {
    let img = make_pattern_image(21, 17);
    let lens = identity_lens(10.0, 8.0, 25.0);

    let distorted = apply_distortion(&img, &lens, 64).expect("apply identity distortion");
    let undistorted = remove_distortion(&img, &lens, 64).expect("remove identity distortion");

    assert_eq!(distorted, img);
    assert_eq!(undistorted, img);
}

#[test]
fn distort_undistort_round_trip_grid_radial_and_tangential() {
    let lens = LensModel {
        k1: -0.18,
        k2: 0.04,
        k3: -0.008,
        p1: 0.003,
        p2: -0.0025,
        cx: 100.0,
        cy: 80.0,
        focal_px: 220.0,
    };
    assert_eq!(lens.validate(), Ok(()));

    for gy in -5..=5 {
        for gx in -5..=5 {
            let pt = [lens.cx + gx as f64 * 18.0, lens.cy + gy as f64 * 15.0];
            let distorted = lens.distort_point(pt);
            let recovered = lens
                .undistort_point(distorted)
                .expect("round-trip undistort must converge");
            assert!(
                (recovered[0] - pt[0]).abs() < 1e-8 && (recovered[1] - pt[1]).abs() < 1e-8,
                "pt={pt:?}, distorted={distorted:?}, recovered={recovered:?}"
            );

            let undist = lens
                .undistort_point(pt)
                .expect("direct undistort must converge");
            let re_dist = lens.distort_point(undist);
            assert!(
                (re_dist[0] - pt[0]).abs() < 1e-8 && (re_dist[1] - pt[1]).abs() < 1e-8,
                "pt={pt:?}, undist={undist:?}, re_dist={re_dist:?}"
            );
        }
    }
}

#[test]
fn distort_undistort_round_trip_pincushion_grid() {
    let lens = LensModel {
        k1: 0.22,
        k2: 0.05,
        k3: 0.01,
        p1: -0.0015,
        p2: 0.002,
        cx: 64.0,
        cy: 64.0,
        focal_px: 150.0,
    };

    for gy in -4..=4 {
        for gx in -4..=4 {
            let pt = [lens.cx + gx as f64 * 14.0, lens.cy + gy as f64 * 14.0];
            let d = lens.distort_point(pt);
            let u = lens.undistort_point(d).expect("pincushion undistort");
            assert!((u[0] - pt[0]).abs() < 1e-8);
            assert!((u[1] - pt[1]).abs() < 1e-8);
        }
    }
}

#[test]
fn distort_undistort_round_trip_large_focal_length() {
    let lens = LensModel {
        k1: -0.12,
        k2: 0.03,
        k3: -0.004,
        p1: 0.001,
        p2: -0.001,
        cx: 1920.0,
        cy: 1080.0,
        focal_px: 3800.0,
    };

    for gy in -4..=4 {
        for gx in -4..=4 {
            let pt = [lens.cx + gx as f64 * 400.0, lens.cy + gy as f64 * 250.0];
            let d = lens.distort_point(pt);
            let u = lens.undistort_point(d).expect("4K scale undistort");
            assert!(
                (u[0] - pt[0]).abs() < 1e-8 && (u[1] - pt[1]).abs() < 1e-8,
                "dx={}, dy={}",
                (u[0] - pt[0]).abs(),
                (u[1] - pt[1]).abs()
            );
        }
    }
}

#[test]
fn barrel_distortion_pulls_points_inward() {
    let barrel = LensModel {
        k1: -0.25,
        ..identity_lens(50.0, 50.0, 100.0)
    };

    for pt in [[80.0, 50.0], [50.0, 90.0], [90.0, 90.0], [10.0, 20.0]] {
        let r_in = (pt[0] - barrel.cx).hypot(pt[1] - barrel.cy);
        let d = barrel.distort_point(pt);
        let r_d = (d[0] - barrel.cx).hypot(d[1] - barrel.cy);
        assert!(
            r_d < r_in,
            "barrel must pull inward: r_d={r_d}, r_in={r_in}"
        );

        let u = barrel.undistort_point(pt).expect("barrel undistort");
        let r_u = (u[0] - barrel.cx).hypot(u[1] - barrel.cy);
        assert!(
            r_u > r_in,
            "barrel undistort must push outward: r_u={r_u}, r_in={r_in}"
        );
    }
}

#[test]
fn pincushion_distortion_pushes_points_outward() {
    let pincushion = LensModel {
        k1: 0.25,
        ..identity_lens(50.0, 50.0, 100.0)
    };

    for pt in [[80.0, 50.0], [50.0, 90.0], [90.0, 90.0], [10.0, 20.0]] {
        let r_in = (pt[0] - pincushion.cx).hypot(pt[1] - pincushion.cy);
        let d = pincushion.distort_point(pt);
        let r_d = (d[0] - pincushion.cx).hypot(d[1] - pincushion.cy);
        assert!(
            r_d > r_in,
            "pincushion must push outward: r_d={r_d}, r_in={r_in}"
        );

        let u = pincushion
            .undistort_point(pt)
            .expect("pincushion undistort");
        let r_u = (u[0] - pincushion.cx).hypot(u[1] - pincushion.cy);
        assert!(
            r_u < r_in,
            "pincushion undistort must pull inward: r_u={r_u}, r_in={r_in}"
        );
    }
}

#[test]
fn barrel_vs_pincushion_image_feature_shift() {
    // Bright Gaussian blob centered at (48, 32) on a 65x65 image with optical center (32, 32).
    let w = 65usize;
    let h = 65usize;
    let cx = 32.0;
    let cy = 32.0;
    let dot_x = 48.0;
    let dot_y = 32.0;
    let mut pixels = Vec::with_capacity(w * h);
    for y in 0..h {
        for x in 0..w {
            let d2 = (x as f64 - dot_x).powi(2) + (y as f64 - dot_y).powi(2);
            let v = (-d2 / 6.0).exp() as f32;
            pixels.push([v, v, v, 1.0]);
        }
    }
    let img = ImageRgba::from_pixels(w, h, 128, pixels).expect("valid dot image");

    let centroid_x = |im: &ImageRgba| -> f64 {
        let mut sum_w = 0.0;
        let mut sum_x = 0.0;
        for y in 0..im.height {
            for x in 0..im.width {
                let l = f64::from(im.get(x, y)[0]);
                sum_w += l;
                sum_x += l * x as f64;
            }
        }
        sum_x / sum_w
    };

    let barrel = LensModel {
        k1: -0.35,
        ..identity_lens(cx, cy, 40.0)
    };
    let pincushion = LensModel {
        k1: 0.35,
        ..identity_lens(cx, cy, 40.0)
    };

    let barrel_img = apply_distortion(&img, &barrel, 128).expect("apply barrel");
    let pincushion_img = apply_distortion(&img, &pincushion, 128).expect("apply pincushion");

    let x_orig = centroid_x(&img);
    let x_barrel = centroid_x(&barrel_img);
    let x_pincushion = centroid_x(&pincushion_img);

    assert!(
        x_barrel < x_orig - 0.5,
        "barrel should pull feature inward: x_barrel={x_barrel}, x_orig={x_orig}"
    );
    assert!(
        x_pincushion > x_orig + 0.5,
        "pincushion should push feature outward: x_pincushion={x_pincushion}, x_orig={x_orig}"
    );

    // Removing distortion restores the centroid close to original.
    let barrel_restored = remove_distortion(&barrel_img, &barrel, 128).expect("remove barrel");
    let x_restored = centroid_x(&barrel_restored);
    assert!(
        (x_restored - x_orig).abs() < 0.25,
        "remove_distortion should restore centroid: x_restored={x_restored}, x_orig={x_orig}"
    );
}

#[test]
fn center_pixel_unchanged_pointwise_and_imagewise() {
    let img = make_pattern_image(33, 25);
    let lens = LensModel {
        k1: -0.22,
        k2: 0.08,
        k3: -0.02,
        p1: 0.01,
        p2: -0.015,
        cx: 16.0,
        cy: 12.0,
        focal_px: 45.0,
    };

    assert_eq!(lens.distort_point([16.0, 12.0]), [16.0, 12.0]);
    assert_eq!(lens.undistort_point([16.0, 12.0]), Ok([16.0, 12.0]));

    let distorted = apply_distortion(&img, &lens, 64).expect("apply distortion");
    let undistorted = remove_distortion(&img, &lens, 64).expect("remove distortion");

    assert_eq!(distorted.get(16, 12), img.get(16, 12));
    assert_eq!(undistorted.get(16, 12), img.get(16, 12));
}

#[test]
fn tangential_distortion_exact_formula() {
    let lens = LensModel {
        k1: 0.0,
        k2: 0.0,
        k3: 0.0,
        p1: 0.02,
        p2: -0.03,
        cx: 100.0,
        cy: 200.0,
        focal_px: 50.0,
    };

    // Normalized x = 0.5, y = -0.4 -> r^2 = 0.41
    let pt = [125.0, 180.0];
    let x = 0.5_f64;
    let y = -0.4_f64;
    let r2 = x * x + y * y;
    let xd = x + 2.0 * lens.p1 * x * y + lens.p2 * (r2 + 2.0 * x * x);
    let yd = y + lens.p1 * (r2 + 2.0 * y * y) + 2.0 * lens.p2 * x * y;
    let expected = [xd * lens.focal_px + lens.cx, yd * lens.focal_px + lens.cy];

    let actual = lens.distort_point(pt);
    assert!((actual[0] - expected[0]).abs() < 1e-12);
    assert!((actual[1] - expected[1]).abs() < 1e-12);
}

#[test]
fn higher_order_radial_k2_and_k3_terms_exact() {
    let lens = LensModel {
        k1: 0.1,
        k2: -0.05,
        k3: 0.02,
        p1: 0.0,
        p2: 0.0,
        cx: 10.0,
        cy: 20.0,
        focal_px: 100.0,
    };
    let pt = [70.0, 100.0]; // x = 0.6, y = 0.8 -> r = 1.0, r2 = 1.0
    let radial = 1.0 + 0.1 - 0.05 + 0.02;
    let expected = [10.0 + 60.0 * radial, 20.0 + 80.0 * radial];
    let actual = lens.distort_point(pt);
    assert!((actual[0] - expected[0]).abs() < 1e-12);
    assert!((actual[1] - expected[1]).abs() < 1e-12);
}

#[test]
fn apply_then_remove_distortion_preserves_smooth_image_interior() {
    let img = make_smooth_gradient(41, 41);
    let lens = LensModel {
        k1: -0.15,
        k2: 0.02,
        k3: 0.0,
        p1: 0.002,
        p2: -0.001,
        cx: 20.0,
        cy: 20.0,
        focal_px: 50.0,
    };

    let distorted = apply_distortion(&img, &lens, 64).expect("apply distortion");
    let recovered = remove_distortion(&distorted, &lens, 64).expect("remove distortion");

    for y in 6..35 {
        for x in 6..35 {
            let orig = img.get(x, y);
            let rec = recovered.get(x, y);
            for c in 0..4 {
                assert!(
                    (orig[c] - rec[c]).abs() < 0.02,
                    "mismatch at ({x},{y}) ch {c}: orig={}, rec={}",
                    orig[c],
                    rec[c]
                );
            }
        }
    }
}

#[test]
fn remove_distortion_out_of_bounds_samples_transparent_black() {
    let img = ImageRgba::filled(31, 31, 64, [0.8, 0.5, 0.2, 1.0]).expect("valid filled image");
    let pincushion = LensModel {
        k1: 0.8,
        ..identity_lens(15.0, 15.0, 20.0)
    };

    let out = remove_distortion(&img, &pincushion, 64).expect("remove pincushion");
    // Corner (0, 0) maps far outside the 31x31 source bounds under strong pincushion.
    assert_eq!(out.get(0, 0), [0.0, 0.0, 0.0, 0.0]);
    assert_eq!(out.get(30, 30), [0.0, 0.0, 0.0, 0.0]);
    // Center remains intact.
    assert_eq!(out.get(15, 15), [0.8, 0.5, 0.2, 1.0]);
}

#[test]
fn vignette_center_is_one_and_corners_darken_monotonically() {
    let img = ImageRgba::filled(21, 21, 64, [1.0, 1.0, 1.0, 1.0]).expect("valid white image");
    let strength = 0.6;
    let falloff = 2.0;

    let out = apply_vignette(&img, strength, falloff).expect("apply vignette");

    // Exact center pixel (10, 10) has gain 1.0.
    let center = out.get(10, 10);
    assert_eq!(center, [1.0, 1.0, 1.0, 1.0]);

    // Walk along diagonal from center (10, 10) to corner (20, 20): RGB must strictly decrease.
    let mut prev = center[0];
    for step in 1..=10 {
        let p = out.get(10 + step, 10 + step);
        assert!(
            p[0] < prev,
            "expected strict monotonic darkening at step {step}: {} vs {prev}",
            p[0]
        );
        assert!((p[0] - p[1]).abs() < 1e-6 && (p[0] - p[2]).abs() < 1e-6);
        assert_eq!(p[3], 1.0);
        prev = p[0];
    }

    // All four corners match 1.0 - strength.
    let expected_corner = (1.0 - strength) as f32;
    for (cx, cy) in [(0, 0), (20, 0), (0, 20), (20, 20)] {
        let corner = out.get(cx, cy);
        assert!((corner[0] - expected_corner).abs() < 1e-6);
        assert!((corner[1] - expected_corner).abs() < 1e-6);
        assert!((corner[2] - expected_corner).abs() < 1e-6);
        assert_eq!(corner[3], 1.0);
    }
}

#[test]
fn vignette_leaves_alpha_unchanged_across_varying_alphas() {
    let alphas = [0.0_f32, 0.25, 0.5, 0.75, 1.0];
    let w = 15usize;
    let h = 15usize;
    let mut pixels = Vec::with_capacity(w * h);
    for y in 0..h {
        for x in 0..w {
            let a = alphas[(x + y) % alphas.len()];
            pixels.push([0.9, 0.6, 0.3, a]);
        }
    }
    let img = ImageRgba::from_pixels(w, h, 32, pixels).expect("valid alpha image");
    let out = apply_vignette(&img, 0.75, 2.5).expect("apply vignette");

    for y in 0..h {
        for x in 0..w {
            assert_eq!(out.get(x, y)[3], img.get(x, y)[3]);
        }
    }
    // Corner RGB was darkened even while alpha was preserved.
    assert!(out.get(0, 0)[0] < img.get(0, 0)[0]);
}

#[test]
fn vignette_zero_strength_is_exact_identity() {
    let img = make_pattern_image(16, 12);
    let out = apply_vignette(&img, 0.0, 2.0).expect("zero strength vignette");
    assert_eq!(out, img);
}

#[test]
fn vignette_full_strength_zeros_corners_and_keeps_center() {
    let img = ImageRgba::filled(11, 11, 32, [0.8, 0.4, 0.2, 0.65]).expect("valid image");
    let out = apply_vignette(&img, 1.0, 2.0).expect("full strength vignette");

    assert_eq!(out.get(5, 5), [0.8, 0.4, 0.2, 0.65]);
    for (x, y) in [(0, 0), (10, 0), (0, 10), (10, 10)] {
        let p = out.get(x, y);
        assert_eq!(p[0], 0.0);
        assert_eq!(p[1], 0.0);
        assert_eq!(p[2], 0.0);
        assert_eq!(p[3], 0.65);
    }
}

#[test]
fn vignette_higher_falloff_keeps_midfield_brighter() {
    let img = ImageRgba::filled(21, 21, 32, [1.0, 1.0, 1.0, 1.0]).expect("valid image");
    let low_falloff = apply_vignette(&img, 0.8, 1.0).expect("falloff 1.0");
    let mid_falloff = apply_vignette(&img, 0.8, 2.0).expect("falloff 2.0");
    let high_falloff = apply_vignette(&img, 0.8, 4.0).expect("falloff 4.0");

    // At mid-radius (15, 10), 0 < r_norm < 1, so higher exponent yields smaller r^falloff -> brighter.
    let v_low = low_falloff.get(15, 10)[0];
    let v_mid = mid_falloff.get(15, 10)[0];
    let v_high = high_falloff.get(15, 10)[0];
    assert!(v_low < v_mid && v_mid < v_high);

    // Center and corners are equal across falloffs.
    assert_eq!(low_falloff.get(10, 10)[0], high_falloff.get(10, 10)[0]);
    assert!((low_falloff.get(0, 0)[0] - high_falloff.get(0, 0)[0]).abs() < 1e-6);
}

#[test]
fn vignette_preserves_hdr_rgb_values() {
    let img = ImageRgba::filled(9, 9, 16, [4.0, 2.5, 1.5, 0.8]).expect("valid HDR image");
    let out = apply_vignette(&img, 0.5, 2.0).expect("HDR vignette");

    assert_eq!(out.get(4, 4), [4.0, 2.5, 1.5, 0.8]);
    let corner = out.get(0, 0);
    assert!((corner[0] - 2.0).abs() < 1e-6);
    assert!((corner[1] - 1.25).abs() < 1e-6);
    assert!((corner[2] - 0.75).abs() < 1e-6);
    assert_eq!(corner[3], 0.8);
}

#[test]
fn vignette_single_pixel_image_is_identity() {
    let img = ImageRgba::filled(1, 1, 16, [0.7, 0.5, 0.3, 0.9]).expect("1x1 image");
    let out = apply_vignette(&img, 0.9, 2.0).expect("1x1 vignette");
    assert_eq!(out, img);
}

#[test]
fn validate_rejects_non_finite_fields() {
    let base = identity_lens(50.0, 50.0, 100.0);

    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(
            LensModel { k1: bad, ..base }.validate(),
            Err(LensError::NonFinite("k1"))
        );
        assert_eq!(
            LensModel { k2: bad, ..base }.validate(),
            Err(LensError::NonFinite("k2"))
        );
        assert_eq!(
            LensModel { k3: bad, ..base }.validate(),
            Err(LensError::NonFinite("k3"))
        );
        assert_eq!(
            LensModel { p1: bad, ..base }.validate(),
            Err(LensError::NonFinite("p1"))
        );
        assert_eq!(
            LensModel { p2: bad, ..base }.validate(),
            Err(LensError::NonFinite("p2"))
        );
        assert_eq!(
            LensModel { cx: bad, ..base }.validate(),
            Err(LensError::NonFinite("cx"))
        );
        assert_eq!(
            LensModel { cy: bad, ..base }.validate(),
            Err(LensError::NonFinite("cy"))
        );
        assert_eq!(
            LensModel {
                focal_px: bad,
                ..base
            }
            .validate(),
            Err(LensError::NonFinite("focal_px"))
        );
    }
}

#[test]
fn validate_rejects_zero_and_negative_focal_px() {
    let base = identity_lens(50.0, 50.0, 100.0);
    assert_eq!(
        LensModel {
            focal_px: 0.0,
            ..base
        }
        .validate(),
        Err(LensError::BadFocal(0.0))
    );
    assert_eq!(
        LensModel {
            focal_px: -120.0,
            ..base
        }
        .validate(),
        Err(LensError::BadFocal(-120.0))
    );
}

#[test]
fn undistort_point_rejects_non_finite_input_coordinates() {
    let lens = identity_lens(50.0, 50.0, 100.0);
    assert_eq!(
        lens.undistort_point([f64::NAN, 10.0]),
        Err(LensError::NonFinite("x"))
    );
    assert_eq!(
        lens.undistort_point([10.0, f64::INFINITY]),
        Err(LensError::NonFinite("y"))
    );
}

#[test]
fn undistort_point_returns_no_convergence_on_fold_cycle_and_inverted_sheet() {
    // For f(x) = x(1 - x^2), f'(x) = 1 - 3x^2 vanishes at x = 1/sqrt(3) (singular Jacobian),
    // starting at xd = 0.5 enters a non-convergent 3-cycle, and xd = 2.0 only has an
    // inverted-sheet root (x < 0) where the Jacobian is negative-definite.
    let fold_lens = LensModel {
        k1: -1.0,
        ..identity_lens(0.0, 0.0, 1.0)
    };

    assert_eq!(
        fold_lens.undistort_point([1.0 / 3.0_f64.sqrt(), 0.0]),
        Err(LensError::NoConvergence)
    );
    assert_eq!(
        fold_lens.undistort_point([0.5, 0.0]),
        Err(LensError::NoConvergence)
    );
    assert_eq!(
        fold_lens.undistort_point([2.0, 0.0]),
        Err(LensError::NoConvergence)
    );
}

#[test]
fn apply_and_remove_distortion_propagate_errors() {
    let img = make_pattern_image(16, 16);
    let good_lens = identity_lens(8.0, 8.0, 20.0);
    let bad_focal = LensModel {
        focal_px: 0.0,
        ..good_lens
    };
    let non_finite = LensModel {
        k1: f64::NAN,
        ..good_lens
    };

    // max_dim exceeded
    assert_eq!(
        apply_distortion(&img, &good_lens, 8),
        Err(LensError::Image(ImageError::InvalidDimensions))
    );
    assert_eq!(
        remove_distortion(&img, &good_lens, 8),
        Err(LensError::Image(ImageError::InvalidDimensions))
    );

    // Invalid lens parameters
    assert_eq!(
        apply_distortion(&img, &bad_focal, 32),
        Err(LensError::BadFocal(0.0))
    );
    assert_eq!(
        remove_distortion(&img, &non_finite, 32),
        Err(LensError::NonFinite("k1"))
    );

    // Invalid input image
    let corrupt_img = ImageRgba {
        width: 4,
        height: 4,
        pixels: vec![[0.0; 4]; 3],
    };
    assert_eq!(
        apply_distortion(&corrupt_img, &good_lens, 32),
        Err(LensError::Image(ImageError::InvalidDimensions))
    );
    assert_eq!(
        remove_distortion(&corrupt_img, &good_lens, 32),
        Err(LensError::Image(ImageError::InvalidDimensions))
    );
}

#[test]
fn apply_vignette_rejects_invalid_params_and_image() {
    let img = ImageRgba::filled(8, 8, 16, [1.0, 1.0, 1.0, 1.0]).expect("valid image");

    assert_eq!(
        apply_vignette(&img, f64::NAN, 2.0),
        Err(LensError::NonFinite("strength"))
    );
    assert_eq!(
        apply_vignette(&img, 0.5, f64::INFINITY),
        Err(LensError::NonFinite("falloff"))
    );
    assert_eq!(
        apply_vignette(&img, -0.1, 2.0),
        Err(LensError::Image(ImageError::InvalidValue))
    );
    assert_eq!(
        apply_vignette(&img, 1.2, 2.0),
        Err(LensError::Image(ImageError::InvalidValue))
    );
    assert_eq!(
        apply_vignette(&img, 0.5, 0.0),
        Err(LensError::Image(ImageError::InvalidValue))
    );
    assert_eq!(
        apply_vignette(&img, 0.5, -1.5),
        Err(LensError::Image(ImageError::InvalidValue))
    );

    let corrupt_img = ImageRgba {
        width: 2,
        height: 2,
        pixels: vec![[f32::NAN, 0.0, 0.0, 1.0]; 4],
    };
    assert_eq!(
        apply_vignette(&corrupt_img, 0.5, 2.0),
        Err(LensError::Image(ImageError::InvalidValue))
    );
}

#[test]
fn lens_error_display_and_source() {
    let e_non_finite = LensError::NonFinite("k1");
    assert!(e_non_finite.to_string().contains("k1"));
    assert!(e_non_finite.source().is_none());

    let e_focal = LensError::BadFocal(-5.0);
    assert!(e_focal.to_string().contains("-5"));
    assert!(e_focal.source().is_none());

    let e_no_conv = LensError::NoConvergence;
    assert!(e_no_conv.to_string().contains("converge"));
    assert!(e_no_conv.source().is_none());

    let e_img = LensError::from(ImageError::InvalidDimensions);
    assert!(e_img.to_string().contains("dimensions"));
    assert!(e_img.source().is_some());
}
