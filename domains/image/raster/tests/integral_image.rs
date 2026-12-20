use raster::integral_image::{IntegralError, IntegralImage};

/// Deterministic LCG (Numerical Recipes constants) for reproducible tests.
struct Lcg(u64);

impl Lcg {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u32(&mut self) -> u32 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 32) as u32
    }

    fn next_f32(&mut self) -> f32 {
        // Maps deterministically into [-50.0, 50.0).
        let u = (self.next_u32() as f64) / (u32::MAX as f64 + 1.0);
        (u * 100.0 - 50.0) as f32
    }

    fn next_range(&mut self, upper: usize) -> usize {
        (self.next_u32() as usize) % upper
    }
}

fn brute_rect_stats(
    width: usize,
    pixels: &[f32],
    x0: usize,
    y0: usize,
    x1: usize,
    y1: usize,
) -> (f64, f64, f64) {
    let mut sum = 0.0_f64;
    let mut count = 0usize;
    for y in y0..y1 {
        for x in x0..x1 {
            sum += f64::from(pixels[y * width + x]);
            count += 1;
        }
    }
    let mean = sum / (count as f64);
    let mut sq_diff = 0.0_f64;
    for y in y0..y1 {
        for x in x0..x1 {
            let d = f64::from(pixels[y * width + x]) - mean;
            sq_diff += d * d;
        }
    }
    let var = sq_diff / (count as f64);
    (sum, mean, var)
}

fn brute_box_blur(width: usize, height: usize, pixels: &[f32], radius: usize) -> Vec<f32> {
    let mut out = Vec::with_capacity(width * height);
    for y in 0..height {
        let y0 = y.saturating_sub(radius);
        let y1 = y.saturating_add(radius).saturating_add(1).min(height);
        for x in 0..width {
            let x0 = x.saturating_sub(radius);
            let x1 = x.saturating_add(radius).saturating_add(1).min(width);
            let (_, mean, _) = brute_rect_stats(width, pixels, x0, y0, x1, y1);
            out.push(mean as f32);
        }
    }
    out
}

#[test]
fn single_pixel_1x1_image() {
    let img = IntegralImage::new(1, 1, &[7.25]).expect("1x1 image");
    assert_eq!(img.width(), 1);
    assert_eq!(img.height(), 1);
    assert_eq!(img.rect_sum(0, 0, 1, 1), Ok(7.25));
    assert_eq!(img.rect_mean(0, 0, 1, 1), Ok(7.25));
    assert_eq!(img.rect_variance(0, 0, 1, 1), Ok(0.0));
    assert_eq!(img.box_blur(0), vec![7.25]);
    assert_eq!(img.box_blur(1), vec![7.25]);
    assert_eq!(img.box_blur(100), vec![7.25]);
}

#[test]
fn exhaustive_3x3_subrects_match_brute_force() {
    let pixels: [f32; 9] = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0];
    let img = IntegralImage::new(3, 3, &pixels).expect("3x3 image");

    let mut checked = 0usize;
    for y0 in 0..3 {
        for y1 in (y0 + 1)..=3 {
            for x0 in 0..3 {
                for x1 in (x0 + 1)..=3 {
                    let (expected_sum, expected_mean, expected_var) =
                        brute_rect_stats(3, &pixels, x0, y0, x1, y1);
                    let got_sum = img.rect_sum(x0, y0, x1, y1).expect("valid subrect");
                    let got_mean = img.rect_mean(x0, y0, x1, y1).expect("valid subrect");
                    let got_var = img.rect_variance(x0, y0, x1, y1).expect("valid subrect");

                    assert!(
                        (got_sum - expected_sum).abs() < 1e-12,
                        "sum mismatch on [{x0},{x1})x[{y0},{y1}): got {got_sum}, expected {expected_sum}"
                    );
                    assert!(
                        (got_mean - expected_mean).abs() < 1e-12,
                        "mean mismatch on [{x0},{x1})x[{y0},{y1}): got {got_mean}, expected {expected_mean}"
                    );
                    assert!(
                        (got_var - expected_var).abs() < 1e-12,
                        "var mismatch on [{x0},{x1})x[{y0},{y1}): got {got_var}, expected {expected_var}"
                    );
                    checked += 1;
                }
            }
        }
    }
    // 3x3 has C(4,2) * C(4,2) = 6 * 6 = 36 non-empty subrects.
    assert_eq!(checked, 36);
}

#[test]
fn full_image_sum() {
    let pixels: Vec<f32> = (1..=20).map(|v| v as f32 * 0.5).collect();
    let img = IntegralImage::new(5, 4, &pixels).expect("5x4 image");
    // 0.5 * (20 * 21 / 2) = 105.0
    assert_eq!(img.rect_sum(0, 0, 5, 4), Ok(105.0));
}

#[test]
fn constant_image_mean_and_zero_variance() {
    for c in [0.0_f32, 3.5_f32, -12.75_f32, 0.3_f32] {
        let pixels = vec![c; 6 * 5];
        let img = IntegralImage::new(6, 5, &pixels).expect("constant image");
        let mean = img.rect_mean(0, 0, 6, 5).expect("full mean");
        let var = img.rect_variance(0, 0, 6, 5).expect("full var");
        assert!((mean - f64::from(c)).abs() < 1e-12);
        assert!(var >= 0.0, "variance must be non-negative: {var}");
        assert!(var < 1e-12, "constant variance should be ~0, got {var}");

        let sub_mean = img.rect_mean(1, 2, 5, 4).expect("sub mean");
        let sub_var = img.rect_variance(1, 2, 5, 4).expect("sub var");
        assert!((sub_mean - f64::from(c)).abs() < 1e-12);
        assert!((0.0..1e-12).contains(&sub_var));
    }

    // Exact dyadic constant has literally 0.0 variance.
    let exact_pixels = vec![4.25_f32; 16];
    let exact_img = IntegralImage::new(4, 4, &exact_pixels).expect("exact constant");
    assert_eq!(exact_img.rect_mean(0, 0, 4, 4), Ok(4.25));
    assert_eq!(exact_img.rect_variance(0, 0, 4, 4), Ok(0.0));
}

#[test]
fn checkerboard_variance_is_quarter() {
    let w = 8;
    let h = 8;
    let mut pixels = Vec::with_capacity(w * h);
    for y in 0..h {
        for x in 0..w {
            pixels.push(if (x + y) % 2 == 0 { 0.0_f32 } else { 1.0_f32 });
        }
    }
    let img = IntegralImage::new(w, h, &pixels).expect("checkerboard");
    assert_eq!(img.rect_mean(0, 0, w, h), Ok(0.5));
    assert_eq!(img.rect_variance(0, 0, w, h), Ok(0.25));

    // Any even-sized subrect of the checkerboard also has variance 0.25.
    assert_eq!(img.rect_variance(1, 2, 5, 6), Ok(0.25));
}

#[test]
fn rect_mean_on_single_pixel() {
    let pixels: [f32; 12] = [
        -3.5, 0.0, 1.25, 9.75, 4.0, -8.5, 2.5, 6.125, 11.0, -0.5, 3.75, 15.5,
    ];
    let img = IntegralImage::new(4, 3, &pixels).expect("4x3 image");
    for y in 0..3 {
        for x in 0..4 {
            let expected = f64::from(pixels[y * 4 + x]);
            let got = img.rect_mean(x, y, x + 1, y + 1).expect("single pixel");
            assert_eq!(got, expected);
            assert_eq!(img.rect_variance(x, y, x + 1, y + 1), Ok(0.0));
        }
    }
}

#[test]
fn box_blur_radius_zero_is_identity() {
    let pixels: Vec<f32> = (0..35).map(|i| (i as f32) * 0.25 - 4.0).collect();
    let img = IntegralImage::new(7, 5, &pixels).expect("7x5 image");
    let blurred = img.box_blur(0);
    assert_eq!(blurred, pixels);
}

#[test]
fn box_blur_radius_one_on_3x3_golden() {
    let pixels: [f32; 9] = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0];
    let img = IntegralImage::new(3, 3, &pixels).expect("3x3 image");
    let blurred = img.box_blur(1);
    let golden: [f32; 9] = [3.0, 3.5, 4.0, 4.5, 5.0, 5.5, 6.0, 6.5, 7.0];
    assert_eq!(blurred, golden);
}

#[test]
fn box_blur_constant_image_stays_constant() {
    let c = 13.75_f32;
    let pixels = vec![c; 9 * 7];
    let img = IntegralImage::new(9, 7, &pixels).expect("constant 9x7");
    for radius in [0, 1, 2, 4, 9, 50] {
        let blurred = img.box_blur(radius);
        assert_eq!(blurred.len(), pixels.len());
        assert!(
            blurred.iter().all(|&v| v == c),
            "constant image drifted at radius {radius}"
        );
    }
}

#[test]
fn box_blur_corners_use_truncated_window() {
    // 5x4 image with a bright spike at (0, 0) and distinct values at every corner.
    let w = 5;
    let h = 4;
    let mut pixels = vec![0.0_f32; w * h];
    pixels[0] = 100.0; // (0, 0)
    pixels[w - 1] = 200.0; // (4, 0)
    pixels[(h - 1) * w] = 300.0; // (0, 3)
    pixels[h * w - 1] = 400.0; // (4, 3)

    let img = IntegralImage::new(w, h, &pixels).expect("5x4 corner test");

    // Radius 1: each corner window is 2x2 = 4 pixels.
    let b1 = img.box_blur(1);
    assert_eq!(b1[0], 100.0 / 4.0);
    assert_eq!(b1[w - 1], 200.0 / 4.0);
    assert_eq!(b1[(h - 1) * w], 300.0 / 4.0);
    assert_eq!(b1[h * w - 1], 400.0 / 4.0);

    // Radius 2: each corner window is 3x3 = 9 pixels.
    let b2 = img.box_blur(2);
    assert!((b2[0] - 100.0 / 9.0).abs() < 1e-6);
    assert!((b2[w - 1] - 200.0 / 9.0).abs() < 1e-6);
    assert!((b2[(h - 1) * w] - 300.0 / 9.0).abs() < 1e-6);
    assert!((b2[h * w - 1] - 400.0 / 9.0).abs() < 1e-6);
}

#[test]
fn box_blur_large_radius_gives_global_mean_everywhere() {
    let mut rng = Lcg::new(0x1234_5678_9abc_def0);
    let w = 11;
    let h = 9;
    let pixels: Vec<f32> = (0..w * h).map(|_| rng.next_f32()).collect();
    let img = IntegralImage::new(w, h, &pixels).expect("11x9 image");
    let global_mean = img.rect_mean(0, 0, w, h).expect("global mean") as f32;

    for radius in [11, 50, 10_000, usize::MAX] {
        let blurred = img.box_blur(radius);
        assert_eq!(blurred.len(), w * h);
        for (idx, &v) in blurred.iter().enumerate() {
            assert_eq!(
                v, global_mean,
                "pixel {idx} differed from global mean at radius {radius}"
            );
        }
    }
}

#[test]
fn random_17x13_rect_sum_vs_brute_force_200_lcg_rects() {
    let w = 17;
    let h = 13;
    let mut rng = Lcg::new(0xdead_beef_cafe_babe);
    let pixels: Vec<f32> = (0..w * h).map(|_| rng.next_f32()).collect();
    let img = IntegralImage::new(w, h, &pixels).expect("17x13 image");

    for trial in 0..200 {
        let a = rng.next_range(w);
        let b = rng.next_range(w);
        let (x0, x1) = if a <= b { (a, b + 1) } else { (b, a + 1) };

        let c = rng.next_range(h);
        let d = rng.next_range(h);
        let (y0, y1) = if c <= d { (c, d + 1) } else { (d, c + 1) };

        let (expected_sum, expected_mean, expected_var) =
            brute_rect_stats(w, &pixels, x0, y0, x1, y1);
        let got_sum = img.rect_sum(x0, y0, x1, y1).expect("valid LCG rect");
        let got_mean = img.rect_mean(x0, y0, x1, y1).expect("valid LCG rect");
        let got_var = img.rect_variance(x0, y0, x1, y1).expect("valid LCG rect");

        assert!(
            (got_sum - expected_sum).abs() < 1e-9,
            "trial {trial}: sum diff on [{x0},{x1})x[{y0},{y1}): got {got_sum}, expected {expected_sum}"
        );
        assert!(
            (got_mean - expected_mean).abs() < 1e-9,
            "trial {trial}: mean diff on [{x0},{x1})x[{y0},{y1}): got {got_mean}, expected {expected_mean}"
        );
        assert!(
            (got_var - expected_var).abs() < 1e-7,
            "trial {trial}: var diff on [{x0},{x1})x[{y0},{y1}): got {got_var}, expected {expected_var}"
        );
    }
}

#[test]
fn error_size_mismatch() {
    assert_eq!(
        IntegralImage::new(3, 4, &[1.0; 11]),
        Err(IntegralError::SizeMismatch {
            expected: 12,
            got: 11,
        })
    );
    assert_eq!(
        IntegralImage::new(3, 4, &[1.0; 13]),
        Err(IntegralError::SizeMismatch {
            expected: 12,
            got: 13,
        })
    );
    assert_eq!(
        IntegralImage::new(2, 2, &[]),
        Err(IntegralError::SizeMismatch {
            expected: 4,
            got: 0,
        })
    );
}

#[test]
fn error_empty_dims() {
    assert_eq!(
        IntegralImage::new(0, 0, &[]),
        Err(IntegralError::EmptyImage)
    );
    assert_eq!(
        IntegralImage::new(0, 5, &[]),
        Err(IntegralError::EmptyImage)
    );
    assert_eq!(
        IntegralImage::new(5, 0, &[]),
        Err(IntegralError::EmptyImage)
    );
    assert_eq!(
        IntegralImage::new(0, 3, &[1.0, 2.0]),
        Err(IntegralError::EmptyImage)
    );
}

#[test]
fn error_nan_pixel() {
    let pixels = [1.0_f32, 2.0, f32::NAN, 4.0, f32::NAN, 6.0];
    assert_eq!(
        IntegralImage::new(3, 2, &pixels),
        Err(IntegralError::NonFinite { index: 2 })
    );

    let first_nan = [f32::NAN];
    assert_eq!(
        IntegralImage::new(1, 1, &first_nan),
        Err(IntegralError::NonFinite { index: 0 })
    );
}

#[test]
fn error_inf_pixel() {
    let pos_inf = [0.0_f32, 1.0, 2.0, f32::INFINITY];
    assert_eq!(
        IntegralImage::new(2, 2, &pos_inf),
        Err(IntegralError::NonFinite { index: 3 })
    );

    let neg_inf = [0.0_f32, f32::NEG_INFINITY, f32::INFINITY, 3.0];
    assert_eq!(
        IntegralImage::new(2, 2, &neg_inf),
        Err(IntegralError::NonFinite { index: 1 })
    );
}

#[test]
fn error_empty_rect() {
    let img = IntegralImage::new(4, 3, &[1.0; 12]).expect("4x3 image");

    let empty_cases = [
        (0, 0, 0, 1), // x0 == x1 == 0
        (2, 0, 2, 3), // x0 == x1 interior
        (4, 0, 4, 1), // x0 == x1 == width
        (0, 0, 2, 0), // y0 == y1 == 0
        (0, 2, 4, 2), // y0 == y1 interior
        (0, 3, 2, 3), // y0 == y1 == height
        (2, 2, 2, 2), // both equal
        (3, 0, 1, 2), // inverted x
        (0, 2, 2, 1), // inverted y
    ];

    for (x0, y0, x1, y1) in empty_cases {
        assert_eq!(
            img.rect_sum(x0, y0, x1, y1),
            Err(IntegralError::EmptyRect),
            "rect_sum({x0}, {y0}, {x1}, {y1})"
        );
        assert_eq!(
            img.rect_mean(x0, y0, x1, y1),
            Err(IntegralError::EmptyRect),
            "rect_mean({x0}, {y0}, {x1}, {y1})"
        );
        assert_eq!(
            img.rect_variance(x0, y0, x1, y1),
            Err(IntegralError::EmptyRect),
            "rect_variance({x0}, {y0}, {x1}, {y1})"
        );
    }
}

#[test]
fn error_rect_out_of_bounds() {
    let img = IntegralImage::new(4, 3, &[1.0; 12]).expect("4x3 image");

    let oob_cases = [
        (0, 0, 5, 3),          // x1 > width
        (0, 0, 4, 4),          // y1 > height
        (5, 0, 5, 1),          // x0, x1 > width
        (0, 4, 1, 4),          // y0, y1 > height
        (5, 0, 2, 2),          // x0 > width
        (0, 4, 2, 1),          // y0 > height
        (0, 0, usize::MAX, 1), // extreme x1
        (0, 0, 1, usize::MAX), // extreme y1
    ];

    for (x0, y0, x1, y1) in oob_cases {
        assert_eq!(
            img.rect_sum(x0, y0, x1, y1),
            Err(IntegralError::RectOutOfBounds),
            "rect_sum({x0}, {y0}, {x1}, {y1})"
        );
        assert_eq!(
            img.rect_mean(x0, y0, x1, y1),
            Err(IntegralError::RectOutOfBounds),
            "rect_mean({x0}, {y0}, {x1}, {y1})"
        );
        assert_eq!(
            img.rect_variance(x0, y0, x1, y1),
            Err(IntegralError::RectOutOfBounds),
            "rect_variance({x0}, {y0}, {x1}, {y1})"
        );
    }
}

#[test]
fn error_overflow_dims() {
    assert_eq!(
        IntegralImage::new(usize::MAX, 2, &[]),
        Err(IntegralError::Overflow)
    );
    assert_eq!(
        IntegralImage::new(2, usize::MAX, &[]),
        Err(IntegralError::Overflow)
    );
    assert_eq!(
        IntegralImage::new(usize::MAX, 1, &[]),
        Err(IntegralError::Overflow)
    );
    assert_eq!(
        IntegralImage::new(1, usize::MAX, &[]),
        Err(IntegralError::Overflow)
    );
}

#[test]
fn determinism_across_repeated_runs() {
    let mut rng = Lcg::new(0x0102_0304_0506_0708);
    let w = 13;
    let h = 11;
    let pixels: Vec<f32> = (0..w * h).map(|_| rng.next_f32()).collect();

    let a = IntegralImage::new(w, h, &pixels).expect("first build");
    let b = IntegralImage::new(w, h, &pixels).expect("second build");
    assert_eq!(a, b);

    for (x0, y0, x1, y1) in [(0, 0, w, h), (2, 1, 9, 8), (5, 4, 13, 11), (0, 3, 7, 10)] {
        assert_eq!(
            a.rect_sum(x0, y0, x1, y1).unwrap().to_bits(),
            b.rect_sum(x0, y0, x1, y1).unwrap().to_bits()
        );
        assert_eq!(
            a.rect_mean(x0, y0, x1, y1).unwrap().to_bits(),
            b.rect_mean(x0, y0, x1, y1).unwrap().to_bits()
        );
        assert_eq!(
            a.rect_variance(x0, y0, x1, y1).unwrap().to_bits(),
            b.rect_variance(x0, y0, x1, y1).unwrap().to_bits()
        );
    }

    for radius in [0, 1, 3, 20] {
        let ba: Vec<u32> = a.box_blur(radius).into_iter().map(f32::to_bits).collect();
        let bb: Vec<u32> = b.box_blur(radius).into_iter().map(f32::to_bits).collect();
        assert_eq!(ba, bb);
    }
}

#[test]
fn box_blur_matches_brute_force_17x13() {
    let w = 17;
    let h = 13;
    let mut rng = Lcg::new(0xfeed_face_0000_0042);
    let pixels: Vec<f32> = (0..w * h).map(|_| rng.next_f32()).collect();
    let img = IntegralImage::new(w, h, &pixels).expect("17x13 image");

    for radius in [0, 1, 2, 3, 7, 20] {
        let got = img.box_blur(radius);
        let expected = brute_box_blur(w, h, &pixels, radius);
        assert_eq!(got.len(), expected.len());
        for (idx, (&g, &e)) in got.iter().zip(expected.iter()).enumerate() {
            assert!(
                (g - e).abs() < 1e-5,
                "radius {radius}, pixel {idx}: got {g}, expected {e}"
            );
        }
    }
}

#[test]
fn negative_and_mixed_sign_values() {
    // Symmetric [-2, -1, 1, 2] has sum 0, mean 0, variance (4+1+1+4)/4 = 2.5.
    let pixels = [-2.0_f32, -1.0, 1.0, 2.0];
    let img = IntegralImage::new(2, 2, &pixels).expect("mixed sign");
    assert_eq!(img.rect_sum(0, 0, 2, 2), Ok(0.0));
    assert_eq!(img.rect_mean(0, 0, 2, 2), Ok(0.0));
    assert_eq!(img.rect_variance(0, 0, 2, 2), Ok(2.5));
}

#[test]
fn error_display_and_std_error_impl() {
    let errors: [IntegralError; 6] = [
        IntegralError::EmptyImage,
        IntegralError::SizeMismatch {
            expected: 9,
            got: 4,
        },
        IntegralError::NonFinite { index: 5 },
        IntegralError::RectOutOfBounds,
        IntegralError::EmptyRect,
        IntegralError::Overflow,
    ];
    for err in errors {
        let msg = err.to_string();
        assert!(!msg.is_empty(), "Display for {err:?} should be non-empty");
        let _: &dyn std::error::Error = &err;
    }
}
