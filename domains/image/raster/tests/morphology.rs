use raster::morphology::{
    Border, GrayImage, MAX_RADIUS, MorphError, StructuringElement, black_hat, close, dilate, erode,
    morphological_gradient, open, top_hat,
};

/// Deterministic SplitMix64 PRNG so tests never depend on external crates or OS entropy.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn next_f32_signed(&mut self) -> f32 {
        // Uniform in [-10.0, 10.0] with exact binary-fraction steps.
        let bits = (self.next_u64() >> 40) as i32; // 24-bit integer
        ((bits as f32) / ((1u32 << 23) as f32) - 1.0) * 10.0
    }
}

fn random_image(width: u32, height: u32, seed: u64) -> GrayImage {
    let mut rng = Rng::new(seed);
    let len = (width as usize) * (height as usize);
    let mut data = Vec::with_capacity(len);
    for _ in 0..len {
        data.push(rng.next_f32_signed());
    }
    GrayImage::new(width, height, data).expect("valid random image")
}

fn negate_image(image: &GrayImage) -> GrayImage {
    GrayImage {
        width: image.width,
        height: image.height,
        data: image.data.iter().map(|&v| -v).collect(),
    }
}

fn assert_bit_exact(actual: &GrayImage, expected: &GrayImage, context: &str) {
    assert_eq!(actual.width, expected.width, "{context}: width mismatch");
    assert_eq!(actual.height, expected.height, "{context}: height mismatch");
    assert_eq!(
        actual.data.len(),
        expected.data.len(),
        "{context}: length mismatch"
    );
    for (idx, (&a, &b)) in actual.data.iter().zip(expected.data.iter()).enumerate() {
        assert_eq!(
            a.to_bits(),
            b.to_bits(),
            "{context}: mismatch at index {idx} (actual={a} [0x{:08x}], expected={b} [0x{:08x}])",
            a.to_bits(),
            b.to_bits()
        );
    }
}

fn total_min(a: f32, b: f32) -> f32 {
    if a < b || (a == b && a.is_sign_negative()) {
        a
    } else {
        b
    }
}

fn total_max(a: f32, b: f32) -> f32 {
    if a > b || (a == b && a.is_sign_positive()) {
        a
    } else {
        b
    }
}

/// Independent naive 2D brute-force reference for all structuring elements and border modes.
fn naive_morph(
    image: &GrayImage,
    se: &StructuringElement,
    border: Border,
    is_dilate: bool,
) -> GrayImage {
    let w = image.width as isize;
    let h = image.height as isize;

    let mut offsets: Vec<(isize, isize)> = Vec::new();
    match se {
        StructuringElement::Rect { rx, ry } => {
            for dy in -(*ry as isize)..=(*ry as isize) {
                for dx in -(*rx as isize)..=(*rx as isize) {
                    offsets.push((dx, dy));
                }
            }
        }
        StructuringElement::Disk { r } => {
            let r_i = i64::from(*r);
            let r2 = r_i * r_i;
            for dy in -r_i..=r_i {
                for dx in -r_i..=r_i {
                    if dx * dx + dy * dy <= r2 {
                        offsets.push((dx as isize, dy as isize));
                    }
                }
            }
        }
        StructuringElement::Custom {
            w: kw,
            h: kh,
            mask,
            anchor: (ax, ay),
        } => {
            for my in 0..*kh {
                for mx in 0..*kw {
                    if mask[(my as usize) * (*kw as usize) + (mx as usize)] {
                        let dx = mx as isize - *ax as isize;
                        let dy = my as isize - *ay as isize;
                        if is_dilate {
                            offsets.push((-dx, -dy));
                        } else {
                            offsets.push((dx, dy));
                        }
                    }
                }
            }
        }
    }

    let mut out = vec![0.0; image.data.len()];
    for y in 0..h {
        for x in 0..w {
            let mut acc = if is_dilate {
                f32::NEG_INFINITY
            } else {
                f32::INFINITY
            };
            let mut any_hit = false;

            for &(dx, dy) in &offsets {
                let nx = x + dx;
                let ny = y + dy;
                let sample = match border {
                    Border::Replicate => {
                        let cx = nx.clamp(0, w - 1) as usize;
                        let cy = ny.clamp(0, h - 1) as usize;
                        Some(image.data[cy * (w as usize) + cx])
                    }
                    Border::Constant(c) => {
                        if nx >= 0 && nx < w && ny >= 0 && ny < h {
                            Some(image.data[(ny as usize) * (w as usize) + (nx as usize)])
                        } else {
                            Some(c)
                        }
                    }
                    Border::Ignore => {
                        if nx >= 0 && nx < w && ny >= 0 && ny < h {
                            Some(image.data[(ny as usize) * (w as usize) + (nx as usize)])
                        } else {
                            None
                        }
                    }
                };
                if let Some(v) = sample {
                    acc = if is_dilate {
                        total_max(acc, v)
                    } else {
                        total_min(acc, v)
                    };
                    any_hit = true;
                }
            }

            let idx = (y as usize) * (w as usize) + (x as usize);
            out[idx] = if any_hit { acc } else { image.data[idx] };
        }
    }

    GrayImage {
        width: image.width,
        height: image.height,
        data: out,
    }
}

#[test]
fn single_bright_pixel_dilation_rect_footprint() {
    let mut img = GrayImage::filled(11, 9, 0.0).unwrap();
    let cx = 5u32;
    let cy = 4u32;
    img.data[(cy * img.width + cx) as usize] = 1.0;

    let se = StructuringElement::Rect { rx: 2, ry: 1 };
    let out = dilate(&img, &se, Border::Constant(0.0)).unwrap();

    for y in 0..img.height {
        for x in 0..img.width {
            let expected = if x.abs_diff(cx) <= 2 && y.abs_diff(cy) <= 1 {
                1.0
            } else {
                0.0
            };
            assert_eq!(out.get(x, y), Some(expected), "at ({x}, {y})");
        }
    }
}

#[test]
fn single_bright_pixel_dilation_disk_footprint() {
    for r in 0..=4u32 {
        let size = 13u32;
        let c = 6u32;
        let mut img = GrayImage::filled(size, size, 0.0).unwrap();
        img.data[(c * size + c) as usize] = 1.0;

        let out = dilate(&img, &StructuringElement::Disk { r }, Border::Constant(0.0)).unwrap();
        let r2 = i64::from(r) * i64::from(r);
        let mut count = 0usize;
        for y in 0..size {
            for x in 0..size {
                let dx = i64::from(x) - i64::from(c);
                let dy = i64::from(y) - i64::from(c);
                let expected = if dx * dx + dy * dy <= r2 {
                    count += 1;
                    1.0
                } else {
                    0.0
                };
                assert_eq!(out.get(x, y), Some(expected), "r={r} at ({x}, {y})");
            }
        }
        let expected_counts = [1, 5, 13, 29, 49];
        assert_eq!(count, expected_counts[r as usize], "disk area for r={r}");
    }
}

#[test]
fn single_bright_pixel_dilation_custom_asymmetric_footprint() {
    // L-shaped mask with off-center anchor (1, 0):
    // row 0: [false, true, true]  -> offsets (0, 0), (1, 0)
    // row 1: [false, true, false] -> offset  (0, 1)
    // row 2: [true,  true, false] -> offsets (-1, 2), (0, 2)
    let mask = vec![
        false, true, true, //
        false, true, false, //
        true, true, false, //
    ];
    let se = StructuringElement::Custom {
        w: 3,
        h: 3,
        mask: mask.clone(),
        anchor: (1, 0),
    };

    let mut img = GrayImage::filled(9, 9, 0.0).unwrap();
    let cx = 4usize;
    let cy = 3usize;
    img.data[cy * 9 + cx] = 7.5;

    let out = dilate(&img, &se, Border::Constant(0.0)).unwrap();
    let mut expected = GrayImage::filled(9, 9, 0.0).unwrap();
    for my in 0..3usize {
        for mx in 0..3usize {
            if mask[my * 3 + mx] {
                let px = (cx as isize + mx as isize - 1) as usize;
                let py = (cy as isize + my as isize) as usize;
                expected.data[py * 9 + px] = 7.5;
            }
        }
    }
    assert_bit_exact(&out, &expected, "asymmetric custom dilation footprint");
}

#[test]
fn zero_radius_identity_all_ops_and_borders() {
    let img = random_image(13, 11, 0x1234_5678);
    let zero_img = GrayImage::filled(13, 11, 0.0).unwrap();
    let ses = [
        StructuringElement::Rect { rx: 0, ry: 0 },
        StructuringElement::Disk { r: 0 },
        StructuringElement::Custom {
            w: 1,
            h: 1,
            mask: vec![true],
            anchor: (0, 0),
        },
    ];
    let borders = [
        Border::Replicate,
        Border::Constant(-99.0),
        Border::Constant(99.0),
        Border::Ignore,
    ];

    for se in &ses {
        for &border in &borders {
            let ctx = format!("se={se:?}, border={border:?}");
            assert_bit_exact(
                &erode(&img, se, border).unwrap(),
                &img,
                &format!("erode {ctx}"),
            );
            assert_bit_exact(
                &dilate(&img, se, border).unwrap(),
                &img,
                &format!("dilate {ctx}"),
            );
            assert_bit_exact(
                &open(&img, se, border).unwrap(),
                &img,
                &format!("open {ctx}"),
            );
            assert_bit_exact(
                &close(&img, se, border).unwrap(),
                &img,
                &format!("close {ctx}"),
            );
            assert_bit_exact(
                &morphological_gradient(&img, se, border).unwrap(),
                &zero_img,
                &format!("grad {ctx}"),
            );
            assert_bit_exact(
                &top_hat(&img, se, border).unwrap(),
                &zero_img,
                &format!("top_hat {ctx}"),
            );
            assert_bit_exact(
                &black_hat(&img, se, border).unwrap(),
                &zero_img,
                &format!("black_hat {ctx}"),
            );
        }
    }
}

#[test]
fn vhgw_matches_brute_force_bit_exact_many_radii_replicate() {
    let dims = [(19, 17), (32, 24), (7, 13), (2, 2), (3, 5)];
    let radii = [
        (0, 1),
        (1, 0),
        (1, 1),
        (2, 3),
        (3, 2),
        (4, 4),
        (5, 7),
        (8, 1),
        (13, 9),
        (16, 16),
        (25, 31),
    ];

    for (idx, &(w, h)) in dims.iter().enumerate() {
        let img = random_image(w, h, 0xA100 + idx as u64);
        for &(rx, ry) in &radii {
            let se = StructuringElement::Rect { rx, ry };
            let got_e = erode(&img, &se, Border::Replicate).unwrap();
            let ref_e = naive_morph(&img, &se, Border::Replicate, false);
            assert_bit_exact(
                &got_e,
                &ref_e,
                &format!("erode replicate {w}x{h} r=({rx},{ry})"),
            );

            let got_d = dilate(&img, &se, Border::Replicate).unwrap();
            let ref_d = naive_morph(&img, &se, Border::Replicate, true);
            assert_bit_exact(
                &got_d,
                &ref_d,
                &format!("dilate replicate {w}x{h} r=({rx},{ry})"),
            );
        }
    }
}

#[test]
fn vhgw_matches_brute_force_bit_exact_many_radii_constant() {
    let img = random_image(23, 19, 0xB200);
    let constants = [-100.0_f32, -2.5, 0.0, 3.25, 100.0];
    let radii = [
        (0, 2),
        (2, 0),
        (1, 1),
        (3, 4),
        (7, 5),
        (11, 9),
        (22, 18),
        (30, 25),
    ];

    for &c in &constants {
        let border = Border::Constant(c);
        for &(rx, ry) in &radii {
            let se = StructuringElement::Rect { rx, ry };
            let got_e = erode(&img, &se, border).unwrap();
            let ref_e = naive_morph(&img, &se, border, false);
            assert_bit_exact(&got_e, &ref_e, &format!("erode const({c}) r=({rx},{ry})"));

            let got_d = dilate(&img, &se, border).unwrap();
            let ref_d = naive_morph(&img, &se, border, true);
            assert_bit_exact(&got_d, &ref_d, &format!("dilate const({c}) r=({rx},{ry})"));
        }
    }
}

#[test]
fn vhgw_matches_brute_force_bit_exact_many_radii_ignore() {
    let img = random_image(21, 16, 0xC300);
    let radii = [
        (0, 3),
        (3, 0),
        (1, 1),
        (2, 5),
        (6, 4),
        (10, 8),
        (15, 15),
        (25, 20),
    ];

    for &(rx, ry) in &radii {
        let se = StructuringElement::Rect { rx, ry };
        let got_e = erode(&img, &se, Border::Ignore).unwrap();
        let ref_e = naive_morph(&img, &se, Border::Ignore, false);
        assert_bit_exact(&got_e, &ref_e, &format!("erode ignore r=({rx},{ry})"));

        let got_d = dilate(&img, &se, Border::Ignore).unwrap();
        let ref_d = naive_morph(&img, &se, Border::Ignore, true);
        assert_bit_exact(&got_d, &ref_d, &format!("dilate ignore r=({rx},{ry})"));
    }
}

#[test]
fn vhgw_bit_exact_with_signed_zeros() {
    // Mix -0.0 and +0.0 across a grid so different reduction orders would diverge
    // under non-total f32::min / f32::max.
    let w = 15u32;
    let h = 11u32;
    let mut data = Vec::with_capacity((w * h) as usize);
    for i in 0..(w * h) {
        let val = match i % 5 {
            0 => -0.0_f32,
            1 => 0.0_f32,
            2 => -0.0_f32,
            3 => 1.0_f32,
            _ => -1.0_f32,
        };
        data.push(val);
    }
    let img = GrayImage::new(w, h, data).unwrap();
    let neg = negate_image(&img);

    for &(rx, ry) in &[(1, 1), (2, 3), (4, 2), (7, 5)] {
        let se = StructuringElement::Rect { rx, ry };
        for border in [Border::Replicate, Border::Ignore, Border::Constant(-0.0)] {
            let got_e = erode(&img, &se, border).unwrap();
            let ref_e = naive_morph(&img, &se, border, false);
            assert_bit_exact(
                &got_e,
                &ref_e,
                &format!("signed-zero erode ({rx},{ry}) {border:?}"),
            );

            let got_d = dilate(&img, &se, border).unwrap();
            let ref_d = naive_morph(&img, &se, border, true);
            assert_bit_exact(
                &got_d,
                &ref_d,
                &format!("signed-zero dilate ({rx},{ry}) {border:?}"),
            );

            let dual_border = match border {
                Border::Constant(c) => Border::Constant(-c),
                other => other,
            };
            let dual_e = negate_image(&dilate(&neg, &se, dual_border).unwrap());
            assert_bit_exact(
                &got_e,
                &dual_e,
                &format!("signed-zero duality ({rx},{ry}) {border:?}"),
            );
        }
    }
}

#[test]
fn disk_matches_brute_force_bit_exact_all_borders() {
    let img = random_image(17, 15, 0xD400);
    let borders = [
        Border::Replicate,
        Border::Constant(-5.0),
        Border::Constant(5.0),
        Border::Ignore,
    ];

    for r in 0..=6u32 {
        let se = StructuringElement::Disk { r };
        for &border in &borders {
            let got_e = erode(&img, &se, border).unwrap();
            let ref_e = naive_morph(&img, &se, border, false);
            assert_bit_exact(&got_e, &ref_e, &format!("disk erode r={r} {border:?}"));

            let got_d = dilate(&img, &se, border).unwrap();
            let ref_d = naive_morph(&img, &se, border, true);
            assert_bit_exact(&got_d, &ref_d, &format!("disk dilate r={r} {border:?}"));
        }
    }
}

#[test]
fn custom_matches_brute_force_bit_exact_all_borders() {
    let img = random_image(14, 12, 0xE500);
    let masks = [
        // Disconnected checkerboard with off-center anchor
        StructuringElement::Custom {
            w: 4,
            h: 3,
            mask: vec![
                true, false, true, false, //
                false, true, false, true, //
                true, true, false, true, //
            ],
            anchor: (1, 1),
        },
        // Hollow ring (anchor is false)
        StructuringElement::Custom {
            w: 3,
            h: 3,
            mask: vec![
                true, true, true, //
                true, false, true, //
                true, true, true, //
            ],
            anchor: (1, 1),
        },
        // Purely shifted single tap (anchor is false; triggers all-OOB Ignore fallback at edge)
        StructuringElement::Custom {
            w: 3,
            h: 2,
            mask: vec![
                false, false, false, //
                false, false, true, //
            ],
            anchor: (0, 0),
        },
    ];
    let borders = [
        Border::Replicate,
        Border::Constant(-3.5),
        Border::Constant(8.25),
        Border::Ignore,
    ];

    for (mi, se) in masks.iter().enumerate() {
        for &border in &borders {
            let got_e = erode(&img, se, border).unwrap();
            let ref_e = naive_morph(&img, se, border, false);
            assert_bit_exact(&got_e, &ref_e, &format!("custom[{mi}] erode {border:?}"));

            let got_d = dilate(&img, se, border).unwrap();
            let ref_d = naive_morph(&img, se, border, true);
            assert_bit_exact(&got_d, &ref_d, &format!("custom[{mi}] dilate {border:?}"));
        }
    }
}

#[test]
fn duality_erode_equals_neg_dilate_neg_symmetric_ses() {
    let img = random_image(19, 13, 0xF600);
    let neg = negate_image(&img);

    let symmetric_ses = [
        StructuringElement::Rect { rx: 0, ry: 0 },
        StructuringElement::Rect { rx: 3, ry: 1 },
        StructuringElement::Rect { rx: 4, ry: 5 },
        StructuringElement::Disk { r: 2 },
        StructuringElement::Disk { r: 4 },
        StructuringElement::Custom {
            w: 3,
            h: 3,
            mask: vec![
                false, true, false, //
                true, true, true, //
                false, true, false, //
            ],
            anchor: (1, 1),
        },
    ];

    let border_pairs = [
        (Border::Replicate, Border::Replicate),
        (Border::Ignore, Border::Ignore),
        (Border::Constant(2.75), Border::Constant(-2.75)),
        (Border::Constant(-4.5), Border::Constant(4.5)),
    ];

    for se in &symmetric_ses {
        for &(b_erode, b_dilate) in &border_pairs {
            let e = erode(&img, se, b_erode).unwrap();
            let dual = negate_image(&dilate(&neg, se, b_dilate).unwrap());
            assert_bit_exact(&e, &dual, &format!("duality se={se:?} border={b_erode:?}"));
        }
    }
}

#[test]
fn duality_open_close_and_hats_symmetric_ses() {
    let img = random_image(18, 14, 0x1070);
    let neg = negate_image(&img);
    let ses = [
        StructuringElement::Rect { rx: 2, ry: 3 },
        StructuringElement::Disk { r: 3 },
    ];

    for se in &ses {
        for border in [Border::Replicate, Border::Ignore] {
            let opened = open(&img, se, border).unwrap();
            let neg_closed = negate_image(&close(&neg, se, border).unwrap());
            assert_bit_exact(
                &opened,
                &neg_closed,
                &format!("open/close duality {se:?} {border:?}"),
            );

            let th = top_hat(&img, se, border).unwrap();
            let bh_neg = black_hat(&neg, se, border).unwrap();
            for (i, (&t, &b)) in th.data.iter().zip(bh_neg.data.iter()).enumerate() {
                assert!(
                    (t - b).abs() <= 1e-5,
                    "top_hat(f) vs black_hat(-f) at {i}: {t} vs {b}"
                );
            }
        }
    }
}

#[test]
fn open_and_close_idempotence_rect_disk_custom() {
    let img = random_image(20, 16, 0x2080);
    let symmetric_ses = [
        StructuringElement::Rect { rx: 2, ry: 1 },
        StructuringElement::Rect { rx: 5, ry: 4 },
        StructuringElement::Disk { r: 2 },
        StructuringElement::Disk { r: 4 },
    ];

    for se in &symmetric_ses {
        for border in [Border::Replicate, Border::Ignore] {
            let o1 = open(&img, se, border).unwrap();
            let o2 = open(&o1, se, border).unwrap();
            assert_bit_exact(&o2, &o1, &format!("open idempotence {se:?} {border:?}"));

            let c1 = close(&img, se, border).unwrap();
            let c2 = close(&c1, se, border).unwrap();
            assert_bit_exact(&c2, &c1, &format!("close idempotence {se:?} {border:?}"));
        }
    }

    // Even an asymmetric Custom SE forms an exact adjunction under Border::Ignore.
    let asym = StructuringElement::Custom {
        w: 3,
        h: 2,
        mask: vec![
            true, true, false, //
            false, true, true, //
        ],
        anchor: (0, 0),
    };
    let o1 = open(&img, &asym, Border::Ignore).unwrap();
    let o2 = open(&o1, &asym, Border::Ignore).unwrap();
    assert_bit_exact(&o2, &o1, "asymmetric custom open idempotence (Ignore)");

    let c1 = close(&img, &asym, Border::Ignore).unwrap();
    let c2 = close(&c1, &asym, Border::Ignore).unwrap();
    assert_bit_exact(&c2, &c1, "asymmetric custom close idempotence (Ignore)");
}

#[test]
fn ordering_invariants_erode_open_f_close_dilate() {
    let img = random_image(16, 14, 0x3090);
    let ses = [
        StructuringElement::Rect { rx: 2, ry: 2 },
        StructuringElement::Disk { r: 2 },
        StructuringElement::Custom {
            w: 3,
            h: 3,
            mask: vec![
                true, false, false, //
                true, true, false, //
                false, true, true, //
            ],
            anchor: (1, 1),
        },
    ];

    for se in &ses {
        for border in [Border::Replicate, Border::Ignore] {
            let e = erode(&img, se, border).unwrap();
            let o = open(&img, se, border).unwrap();
            let c = close(&img, se, border).unwrap();
            let d = dilate(&img, se, border).unwrap();
            let grad = morphological_gradient(&img, se, border).unwrap();
            let th = top_hat(&img, se, border).unwrap();
            let bh = black_hat(&img, se, border).unwrap();

            for i in 0..img.data.len() {
                assert!(e.data[i] <= img.data[i], "erode <= f at {i}");
                assert!(img.data[i] <= d.data[i], "f <= dilate at {i}");
                assert!(e.data[i] <= o.data[i], "erode <= open at {i}");
                assert!(c.data[i] <= d.data[i], "close <= dilate at {i}");
                assert!(grad.data[i] >= 0.0, "gradient >= 0 at {i}");
                // For Rect/Disk under Replicate/Ignore, and Custom under Ignore,
                // opening is anti-extensive and closing is extensive.
                if matches!(border, Border::Ignore)
                    || !matches!(se, StructuringElement::Custom { .. })
                {
                    assert!(o.data[i] <= img.data[i], "open <= f at {i}");
                    assert!(img.data[i] <= c.data[i], "f <= close at {i}");
                    assert!(th.data[i] >= 0.0, "top_hat >= 0 at {i}");
                    assert!(bh.data[i] >= 0.0, "black_hat >= 0 at {i}");
                }
            }
        }
    }

    // Anti-extensivity / extensivity of erode and dilate also holds for Constant(c)
    // whenever the structuring element contains the origin.
    for se in &ses {
        for c in [-100.0_f32, 0.0, 100.0] {
            let e = erode(&img, se, Border::Constant(c)).unwrap();
            let d = dilate(&img, se, Border::Constant(c)).unwrap();
            for i in 0..img.data.len() {
                assert!(e.data[i] <= img.data[i], "const({c}) erode <= f at {i}");
                assert!(img.data[i] <= d.data[i], "const({c}) f <= dilate at {i}");
            }
        }
    }
}

#[test]
fn monotonicity_increasing_property() {
    let f = random_image(15, 13, 0x40A0);
    let mut rng = Rng::new(0x40A1);
    let g_data: Vec<f32> = f
        .data
        .iter()
        .map(|&v| v + (rng.next_f32_signed().abs()))
        .collect();
    let g = GrayImage::new(f.width, f.height, g_data).unwrap();

    let se = StructuringElement::Rect { rx: 2, ry: 3 };
    for border in [Border::Replicate, Border::Constant(0.0), Border::Ignore] {
        for (op_name, res_f, res_g) in [
            (
                "erode",
                erode(&f, &se, border).unwrap(),
                erode(&g, &se, border).unwrap(),
            ),
            (
                "dilate",
                dilate(&f, &se, border).unwrap(),
                dilate(&g, &se, border).unwrap(),
            ),
            (
                "open",
                open(&f, &se, border).unwrap(),
                open(&g, &se, border).unwrap(),
            ),
            (
                "close",
                close(&f, &se, border).unwrap(),
                close(&g, &se, border).unwrap(),
            ),
        ] {
            for i in 0..f.data.len() {
                assert!(
                    res_f.data[i] <= res_g.data[i],
                    "monotonicity failed for {op_name} ({border:?}) at {i}"
                );
            }
        }
    }
}

#[test]
fn border_modes_distinct_behavior_at_edges() {
    // 1D row [2, 5, 8, 5, 2] with Rect { rx: 1, ry: 0 }:
    let img = GrayImage::new(5, 1, vec![2.0, 5.0, 8.0, 5.0, 2.0]).unwrap();
    let rect = StructuringElement::Rect { rx: 1, ry: 0 };

    let e_rep = erode(&img, &rect, Border::Replicate).unwrap();
    let e_ign = erode(&img, &rect, Border::Ignore).unwrap();
    let e_low = erode(&img, &rect, Border::Constant(-10.0)).unwrap();
    let e_high = erode(&img, &rect, Border::Constant(20.0)).unwrap();

    assert_eq!(e_rep.data, vec![2.0, 2.0, 5.0, 2.0, 2.0]);
    assert_eq!(e_ign.data, vec![2.0, 2.0, 5.0, 2.0, 2.0]);
    assert_eq!(e_low.data, vec![-10.0, 2.0, 5.0, 2.0, -10.0]);
    assert_eq!(e_high.data, vec![2.0, 2.0, 5.0, 2.0, 2.0]);

    let d_high = dilate(&img, &rect, Border::Constant(20.0)).unwrap();
    assert_eq!(d_high.data, vec![20.0, 8.0, 8.0, 8.0, 20.0]);

    // Non-star-shaped Custom mask (shifted tap at dx = -1 only) distinguishes Replicate from Ignore!
    // mask = [true, false], anchor = (1, 0) => erosion offset dx = -1.
    let shifted = StructuringElement::Custom {
        w: 2,
        h: 1,
        mask: vec![true, false],
        anchor: (1, 0),
    };
    let ramp = GrayImage::new(4, 1, vec![1.0, 4.0, 9.0, 16.0]).unwrap();
    // At x=0, dx=-1 is OOB: Replicate reads x=0 (1.0); Constant(99) reads 99.0; Ignore falls back to x=0 (1.0).
    // Now add a second tap at dx=+1 so Ignore has an in-bounds tap while Replicate also pulls in x=0!
    // mask = [true, false, true], anchor = (1, 0) => offsets dx = -1 and dx = +1.
    let split = StructuringElement::Custom {
        w: 3,
        h: 1,
        mask: vec![true, false, true],
        anchor: (1, 0),
    };
    let e_split_rep = erode(&ramp, &split, Border::Replicate).unwrap();
    let e_split_ign = erode(&ramp, &split, Border::Ignore).unwrap();
    let e_split_const = erode(&ramp, &split, Border::Constant(-5.0)).unwrap();

    // At x=0: Replicate samples {ramp[0]=1, ramp[1]=4} -> min 1; Ignore samples {ramp[1]=4} -> min 4!
    assert_eq!(e_split_rep.data[0], 1.0);
    assert_eq!(e_split_ign.data[0], 4.0);
    assert_eq!(e_split_const.data[0], -5.0);
    assert_eq!(
        erode(&ramp, &shifted, Border::Constant(99.0)).unwrap().data,
        vec![99.0, 1.0, 4.0, 9.0]
    );
}

#[test]
fn top_hat_isolates_small_bright_peaks_on_sloped_background() {
    let w = 25u32;
    let h = 25u32;
    let mut data = vec![0.0_f32; (w * h) as usize];

    // Constant background (10.0) + large 9x9 plateau (+5.0) + isolated 1x1 bright spike (+8.0).
    for y in 0..h {
        for x in 0..w {
            let mut v = 10.0;
            if (2..=10).contains(&x) && (2..=10).contains(&y) {
                v += 5.0;
            }
            data[(y * w + x) as usize] = v;
        }
    }
    let peak_x = 18u32;
    let peak_y = 17u32;
    data[(peak_y * w + peak_x) as usize] += 8.0;

    let img = GrayImage::new(w, h, data).unwrap();
    let se = StructuringElement::Rect { rx: 2, ry: 2 }; // 5x5 fits inside 9x9 plateau, removes 1x1 peak
    let th = top_hat(&img, &se, Border::Replicate).unwrap();

    for y in 0..h {
        for x in 0..w {
            let v = th.get(x, y).unwrap();
            if x == peak_x && y == peak_y {
                assert_eq!(v, 8.0, "peak should be fully recovered");
            } else {
                assert_eq!(
                    v, 0.0,
                    "background and large plateau should be suppressed at ({x},{y})"
                );
            }
        }
    }
}

#[test]
fn black_hat_isolates_small_dark_pits() {
    let w = 21u32;
    let h = 21u32;
    let mut img = GrayImage::filled(w, h, 20.0).unwrap();

    // Large 9x9 dark valley (-6.0)
    for y in 2..=10 {
        for x in 2..=10 {
            img.data[(y * w + x) as usize] = 14.0;
        }
    }
    // Small single-pixel dark pit (-9.0)
    let pit_x = 16u32;
    let pit_y = 15u32;
    img.data[(pit_y * w + pit_x) as usize] = 11.0;

    let se = StructuringElement::Disk { r: 2 };
    let bh = black_hat(&img, &se, Border::Replicate).unwrap();

    assert_eq!(bh.get(pit_x, pit_y), Some(9.0));
    // Interior of large dark valley and flat background should be 0.
    assert_eq!(bh.get(6, 6), Some(0.0));
    assert_eq!(bh.get(19, 19), Some(0.0));
}

#[test]
fn morphological_gradient_highlights_step_edge() {
    let w = 11u32;
    let h = 5u32;
    let mut data = Vec::with_capacity((w * h) as usize);
    for _y in 0..h {
        for x in 0..w {
            data.push(if x < 5 { 2.0 } else { 9.0 });
        }
    }
    let img = GrayImage::new(w, h, data).unwrap();
    let se = StructuringElement::Rect { rx: 1, ry: 1 };
    let grad = morphological_gradient(&img, &se, Border::Replicate).unwrap();

    for y in 0..h {
        for x in 0..w {
            let expected = if x == 4 || x == 5 { 7.0 } else { 0.0 };
            assert_eq!(grad.get(x, y), Some(expected), "grad at ({x},{y})");
        }
    }
}

#[test]
fn one_by_n_and_n_by_one_and_one_by_one_images() {
    let shapes = [(1, 1), (1, 17), (17, 1), (1, 2), (2, 1)];
    let ses = [
        StructuringElement::Rect { rx: 0, ry: 0 },
        StructuringElement::Rect { rx: 1, ry: 1 },
        StructuringElement::Rect { rx: 5, ry: 3 },
        StructuringElement::Rect { rx: 25, ry: 25 },
        StructuringElement::Disk { r: 3 },
    ];
    let borders = [Border::Replicate, Border::Constant(0.0), Border::Ignore];

    for (idx, &(w, h)) in shapes.iter().enumerate() {
        let img = random_image(w, h, 0x50B0 + idx as u64);
        for se in &ses {
            for &border in &borders {
                let got_e = erode(&img, se, border).unwrap();
                let ref_e = naive_morph(&img, se, border, false);
                assert_bit_exact(&got_e, &ref_e, &format!("{w}x{h} erode {se:?} {border:?}"));

                let got_d = dilate(&img, se, border).unwrap();
                let ref_d = naive_morph(&img, se, border, true);
                assert_bit_exact(&got_d, &ref_d, &format!("{w}x{h} dilate {se:?} {border:?}"));
            }
        }
    }
}

#[test]
fn large_radius_vhgw_exact_and_fast() {
    // Exercise MAX_RADIUS = 4096 in 1D (N > 2*r so full vHGW block path runs)
    // and large 2D radius (256x128).
    let n = 9000u32;
    let mut data = vec![0.0_f32; n as usize];
    data[4500] = 42.0;
    let line = GrayImage::new(n, 1, data).unwrap();
    let max_se = StructuringElement::Rect {
        rx: MAX_RADIUS,
        ry: 0,
    };
    let dilated = dilate(&line, &max_se, Border::Replicate).unwrap();
    for x in 0..n {
        let expected = if x.abs_diff(4500) <= MAX_RADIUS {
            42.0
        } else {
            0.0
        };
        assert_eq!(dilated.data[x as usize], expected, "1D max radius at x={x}");
    }

    // 2D image with a single dark pixel eroded by Rect { rx: 128, ry: 64 }
    let mut grid = GrayImage::filled(300, 200, 10.0).unwrap();
    grid.data[100 * 300 + 150] = -3.0;
    let se_2d = StructuringElement::Rect { rx: 128, ry: 64 };
    let eroded = erode(&grid, &se_2d, Border::Replicate).unwrap();
    for y in 0..200u32 {
        for x in 0..300u32 {
            let expected = if x.abs_diff(150) <= 128 && y.abs_diff(100) <= 64 {
                -3.0
            } else {
                10.0
            };
            assert_eq!(
                eroded.get(x, y),
                Some(expected),
                "2D large rect at ({x},{y})"
            );
        }
    }
}

#[test]
fn validation_rejects_zero_dimensions_length_mismatch_and_overflow() {
    let se = StructuringElement::Rect { rx: 1, ry: 1 };

    for (w, h, len) in [(0, 5, 0), (5, 0, 0), (0, 0, 0)] {
        let img = GrayImage {
            width: w,
            height: h,
            data: vec![0.0; len],
        };
        assert_eq!(
            erode(&img, &se, Border::Replicate),
            Err(MorphError::ZeroDimension {
                width: w,
                height: h
            })
        );
        assert_eq!(
            GrayImage::from_slice(w, h, &[]),
            Err(MorphError::ZeroDimension {
                width: w,
                height: h
            })
        );
    }

    let short = GrayImage {
        width: 4,
        height: 4,
        data: vec![0.0; 15],
    };
    assert_eq!(
        dilate(&short, &se, Border::Replicate),
        Err(MorphError::DataLengthMismatch {
            expected: 16,
            actual: 15
        })
    );

    let long = GrayImage {
        width: 4,
        height: 4,
        data: vec![0.0; 17],
    };
    assert_eq!(
        open(&long, &se, Border::Replicate),
        Err(MorphError::DataLengthMismatch {
            expected: 16,
            actual: 17
        })
    );

    // On 64-bit platforms u32::MAX * u32::MAX fits in usize (just triggers DataLengthMismatch);
    // on 32-bit platforms it triggers DimensionOverflow. Either way it must fail closed without panic.
    let huge = GrayImage {
        width: u32::MAX,
        height: u32::MAX,
        data: Vec::new(),
    };
    assert!(matches!(
        erode(&huge, &se, Border::Replicate),
        Err(MorphError::DimensionOverflow | MorphError::DataLengthMismatch { .. })
    ));
}

#[test]
fn validation_rejects_non_finite_samples_and_border() {
    let se = StructuringElement::Rect { rx: 1, ry: 1 };
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let img = GrayImage {
            width: 2,
            height: 2,
            data: vec![1.0, 2.0, bad, 4.0],
        };
        assert_eq!(
            erode(&img, &se, Border::Replicate),
            Err(MorphError::NonFiniteSample {
                index: 2,
                value_bits: bad.to_bits()
            })
        );
        assert_eq!(
            GrayImage::filled(2, 2, bad),
            Err(MorphError::NonFiniteSample {
                index: 0,
                value_bits: bad.to_bits()
            })
        );

        let valid = GrayImage::filled(2, 2, 1.0).unwrap();
        assert_eq!(
            dilate(&valid, &se, Border::Constant(bad)),
            Err(MorphError::NonFiniteBorderValue {
                value_bits: bad.to_bits()
            })
        );
        assert_eq!(
            top_hat(&valid, &se, Border::Constant(bad)),
            Err(MorphError::NonFiniteBorderValue {
                value_bits: bad.to_bits()
            })
        );
    }
}

#[test]
fn validation_rejects_radius_above_limit() {
    let img = GrayImage::filled(4, 4, 1.0).unwrap();
    let over = MAX_RADIUS + 1;

    assert_eq!(
        erode(
            &img,
            &StructuringElement::Rect { rx: over, ry: 0 },
            Border::Replicate
        ),
        Err(MorphError::RadiusTooLarge {
            radius: over,
            max: MAX_RADIUS
        })
    );
    assert_eq!(
        dilate(
            &img,
            &StructuringElement::Rect { rx: 0, ry: over },
            Border::Replicate
        ),
        Err(MorphError::RadiusTooLarge {
            radius: over,
            max: MAX_RADIUS
        })
    );
    assert_eq!(
        open(
            &img,
            &StructuringElement::Disk { r: over },
            Border::Replicate
        ),
        Err(MorphError::RadiusTooLarge {
            radius: over,
            max: MAX_RADIUS
        })
    );
    let wide_custom = StructuringElement::Custom {
        w: over + 1,
        h: 1,
        mask: vec![true; (over + 1) as usize],
        anchor: (0, 0),
    };
    assert_eq!(
        close(&img, &wide_custom, Border::Replicate),
        Err(MorphError::RadiusTooLarge {
            radius: over,
            max: MAX_RADIUS
        })
    );
}

#[test]
fn validation_rejects_invalid_custom_masks() {
    let img = GrayImage::filled(5, 5, 1.0).unwrap();

    assert_eq!(
        erode(
            &img,
            &StructuringElement::Custom {
                w: 0,
                h: 3,
                mask: vec![],
                anchor: (0, 0),
            },
            Border::Replicate
        ),
        Err(MorphError::ZeroKernelDimension {
            width: 0,
            height: 3
        })
    );
    assert_eq!(
        erode(
            &img,
            &StructuringElement::Custom {
                w: 2,
                h: 2,
                mask: vec![true; 3],
                anchor: (0, 0),
            },
            Border::Replicate
        ),
        Err(MorphError::KernelMaskLengthMismatch {
            expected: 4,
            actual: 3
        })
    );
    assert_eq!(
        erode(
            &img,
            &StructuringElement::Custom {
                w: 2,
                h: 2,
                mask: vec![false; 4],
                anchor: (0, 0),
            },
            Border::Replicate
        ),
        Err(MorphError::EmptyCustomMask)
    );
    assert_eq!(
        erode(
            &img,
            &StructuringElement::Custom {
                w: 2,
                h: 3,
                mask: vec![true; 6],
                anchor: (2, 0),
            },
            Border::Replicate
        ),
        Err(MorphError::AnchorOutOfBounds {
            anchor: (2, 0),
            width: 2,
            height: 3
        })
    );
    assert_eq!(
        erode(
            &img,
            &StructuringElement::Custom {
                w: 2,
                h: 3,
                mask: vec![true; 6],
                anchor: (0, 3),
            },
            Border::Replicate
        ),
        Err(MorphError::AnchorOutOfBounds {
            anchor: (0, 3),
            width: 2,
            height: 3
        })
    );
}

#[test]
fn determinism_repeated_calls_bit_identical() {
    let img = random_image(24, 18, 0x7777_8888);
    let ses = [
        StructuringElement::Rect { rx: 3, ry: 2 },
        StructuringElement::Disk { r: 3 },
        StructuringElement::Custom {
            w: 3,
            h: 3,
            mask: vec![
                true, false, true, //
                false, true, true, //
                true, false, false, //
            ],
            anchor: (1, 1),
        },
    ];

    for se in &ses {
        for border in [Border::Replicate, Border::Constant(1.25), Border::Ignore] {
            assert_bit_exact(
                &erode(&img, se, border).unwrap(),
                &erode(&img, se, border).unwrap(),
                "determinism erode",
            );
            assert_bit_exact(
                &dilate(&img, se, border).unwrap(),
                &dilate(&img, se, border).unwrap(),
                "determinism dilate",
            );
            assert_bit_exact(
                &open(&img, se, border).unwrap(),
                &open(&img, se, border).unwrap(),
                "determinism open",
            );
            assert_bit_exact(
                &close(&img, se, border).unwrap(),
                &close(&img, se, border).unwrap(),
                "determinism close",
            );
            assert_bit_exact(
                &morphological_gradient(&img, se, border).unwrap(),
                &morphological_gradient(&img, se, border).unwrap(),
                "determinism gradient",
            );
            assert_bit_exact(
                &top_hat(&img, se, border).unwrap(),
                &top_hat(&img, se, border).unwrap(),
                "determinism top_hat",
            );
            assert_bit_exact(
                &black_hat(&img, se, border).unwrap(),
                &black_hat(&img, se, border).unwrap(),
                "determinism black_hat",
            );
        }
    }
}

#[test]
fn gray_image_constructors_and_display_formatting() {
    let img = GrayImage::from_slice(3, 2, &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]).unwrap();
    assert_eq!(img.as_slice(), &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
    assert_eq!(img.get(2, 1), Some(6.0));
    assert_eq!(img.get(3, 0), None);
    assert_eq!(img.get(0, 2), None);

    // Ensure every MorphError variant formats cleanly without panicking.
    let errors = [
        MorphError::ZeroDimension {
            width: 0,
            height: 1,
        },
        MorphError::DimensionOverflow,
        MorphError::DataLengthMismatch {
            expected: 4,
            actual: 2,
        },
        MorphError::NonFiniteSample {
            index: 1,
            value_bits: f32::NAN.to_bits(),
        },
        MorphError::NonFiniteResult {
            index: 2,
            value_bits: f32::INFINITY.to_bits(),
        },
        MorphError::RadiusTooLarge {
            radius: 5000,
            max: MAX_RADIUS,
        },
        MorphError::ZeroKernelDimension {
            width: 0,
            height: 0,
        },
        MorphError::KernelDimensionOverflow,
        MorphError::KernelMaskLengthMismatch {
            expected: 9,
            actual: 4,
        },
        MorphError::EmptyCustomMask,
        MorphError::AnchorOutOfBounds {
            anchor: (3, 3),
            width: 3,
            height: 3,
        },
        MorphError::NonFiniteBorderValue {
            value_bits: f32::INFINITY.to_bits(),
        },
    ];
    for err in errors {
        let msg = err.to_string();
        assert!(!msg.is_empty());
    }
}

#[test]
fn subtraction_ops_fail_closed_on_finite_overflow() {
    let rect_1d = StructuringElement::Rect { rx: 1, ry: 0 };

    // morphological_gradient: dilate([MAX, -MAX]) - erode([MAX, -MAX]) = MAX - (-MAX) = +inf
    let grad_pos_img = GrayImage::new(2, 1, vec![f32::MAX, -f32::MAX]).unwrap();
    assert_eq!(
        morphological_gradient(&grad_pos_img, &rect_1d, Border::Replicate),
        Err(MorphError::NonFiniteResult {
            index: 0,
            value_bits: f32::INFINITY.to_bits(),
        })
    );

    // morphological_gradient negative overflow (-inf) via shifted Custom SE
    // erode reads dx=+1, dilate reflects to dx=-1: at x=1, dilate=-MAX, erode=+MAX -> -MAX - MAX = -inf
    let grad_neg_img = GrayImage::new(3, 1, vec![-f32::MAX, 0.0, f32::MAX]).unwrap();
    let shifted_right = StructuringElement::Custom {
        w: 3,
        h: 1,
        mask: vec![false, false, true],
        anchor: (1, 0),
    };
    assert_eq!(
        morphological_gradient(&grad_neg_img, &shifted_right, Border::Replicate),
        Err(MorphError::NonFiniteResult {
            index: 1,
            value_bits: f32::NEG_INFINITY.to_bits(),
        })
    );

    // top_hat: image - open(image)
    // [-MAX, MAX, -MAX] -> erode=[-MAX, -MAX, -MAX] -> open=[-MAX, -MAX, -MAX]
    // index 0 is 0.0 (finite); index 1 is MAX - (-MAX) = +inf
    let top_pos_img = GrayImage::new(3, 1, vec![-f32::MAX, f32::MAX, -f32::MAX]).unwrap();
    assert_eq!(
        top_hat(&top_pos_img, &rect_1d, Border::Replicate),
        Err(MorphError::NonFiniteResult {
            index: 1,
            value_bits: f32::INFINITY.to_bits(),
        })
    );

    // top_hat negative overflow (-inf) via Border::Constant(f32::MAX)
    let top_neg_img = GrayImage::new(2, 1, vec![-f32::MAX, -f32::MAX]).unwrap();
    assert_eq!(
        top_hat(&top_neg_img, &rect_1d, Border::Constant(f32::MAX)),
        Err(MorphError::NonFiniteResult {
            index: 0,
            value_bits: f32::NEG_INFINITY.to_bits(),
        })
    );

    // black_hat: close(image) - image
    // [MAX, -MAX, MAX] -> dilate=[MAX, MAX, MAX] -> close=[MAX, MAX, MAX]
    // index 0 is 0.0 (finite); index 1 is MAX - (-MAX) = +inf
    let black_pos_img = GrayImage::new(3, 1, vec![f32::MAX, -f32::MAX, f32::MAX]).unwrap();
    assert_eq!(
        black_hat(&black_pos_img, &rect_1d, Border::Replicate),
        Err(MorphError::NonFiniteResult {
            index: 1,
            value_bits: f32::INFINITY.to_bits(),
        })
    );

    // black_hat negative overflow (-inf) via Border::Constant(-f32::MAX)
    let black_neg_img = GrayImage::new(2, 1, vec![f32::MAX, f32::MAX]).unwrap();
    assert_eq!(
        black_hat(&black_neg_img, &rect_1d, Border::Constant(-f32::MAX)),
        Err(MorphError::NonFiniteResult {
            index: 0,
            value_bits: f32::NEG_INFINITY.to_bits(),
        })
    );

    // Large finite values whose difference stays finite must still succeed and validate.
    let half_max = f32::MAX / 2.0;
    let ok_top = GrayImage::new(3, 1, vec![-half_max, half_max, -half_max]).unwrap();
    let grad = morphological_gradient(&ok_top, &rect_1d, Border::Replicate).unwrap();
    grad.validate().unwrap();
    assert_eq!(grad.data, vec![f32::MAX, f32::MAX, f32::MAX]);

    let th = top_hat(&ok_top, &rect_1d, Border::Replicate).unwrap();
    th.validate().unwrap();
    assert_eq!(th.data, vec![0.0, f32::MAX, 0.0]);

    let ok_black = GrayImage::new(3, 1, vec![half_max, -half_max, half_max]).unwrap();
    let bh = black_hat(&ok_black, &rect_1d, Border::Replicate).unwrap();
    bh.validate().unwrap();
    assert_eq!(bh.data, vec![0.0, f32::MAX, 0.0]);
}
