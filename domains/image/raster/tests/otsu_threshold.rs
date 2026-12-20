use std::error::Error;

use raster::otsu_threshold::{OtsuError, OtsuResult, binarize, histogram_u8, otsu, otsu_multi};

/// Deterministic LCG (Numerical Recipes constants) for reproducible synthetic histograms.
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
}

/// Independent brute-force between-class variance evaluator for arbitrary sorted thresholds.
fn brute_multi_between_class_variance(hist: &[u64; 256], thresholds: &[u8]) -> f64 {
    let total: f64 = hist.iter().map(|&c| c as f64).sum();
    if total == 0.0 {
        return 0.0;
    }
    let total_mean: f64 = hist
        .iter()
        .enumerate()
        .map(|(i, &c)| (i as f64) * (c as f64))
        .sum::<f64>()
        / total;

    let mut bounds: Vec<(usize, usize)> = Vec::with_capacity(thresholds.len() + 1);
    let mut start = 0usize;
    for &t in thresholds {
        let end = usize::from(t);
        bounds.push((start, end));
        start = end + 1;
    }
    bounds.push((start, 255));

    let mut sigma_b2 = 0.0_f64;
    for (lo, hi) in bounds {
        if lo > hi {
            continue;
        }
        let mut count = 0.0_f64;
        let mut weighted_sum = 0.0_f64;
        for (i, &c) in hist.iter().enumerate().take(hi + 1).skip(lo) {
            count += c as f64;
            weighted_sum += (i as f64) * (c as f64);
        }
        if count > 0.0 {
            let w = count / total;
            let mu = weighted_sum / count;
            let diff = mu - total_mean;
            sigma_b2 += w * diff * diff;
        }
    }
    sigma_b2
}

/// Independent brute-force 2-class Otsu solver directly computing class means and weights.
fn brute_otsu(hist: &[u64; 256]) -> OtsuResult {
    let total: f64 = hist.iter().map(|&c| c as f64).sum();
    let total_mean: f64 = hist
        .iter()
        .enumerate()
        .map(|(i, &c)| (i as f64) * (c as f64))
        .sum::<f64>()
        / total;
    let total_var: f64 = hist
        .iter()
        .enumerate()
        .map(|(i, &c)| {
            let d = (i as f64) - total_mean;
            ((c as f64) / total) * d * d
        })
        .sum();

    let mut best_var = -1.0_f64;
    let mut best_t = 0u8;
    for t in 0u8..=254 {
        let mut c0 = 0.0_f64;
        let mut s0 = 0.0_f64;
        let mut c1 = 0.0_f64;
        let mut s1 = 0.0_f64;
        for (i, &cnt) in hist.iter().enumerate() {
            if i <= usize::from(t) {
                c0 += cnt as f64;
                s0 += (i as f64) * (cnt as f64);
            } else {
                c1 += cnt as f64;
                s1 += (i as f64) * (cnt as f64);
            }
        }
        if c0 == 0.0 || c1 == 0.0 {
            continue;
        }
        let w0 = c0 / total;
        let w1 = c1 / total;
        let mu0 = s0 / c0;
        let mu1 = s1 / c1;
        let var = w0 * w1 * (mu0 - mu1) * (mu0 - mu1);
        if var > best_var {
            best_var = var;
            best_t = t;
        }
    }

    OtsuResult {
        threshold: best_t,
        between_class_variance: best_var,
        effectiveness: if total_var > 0.0 {
            (best_var / total_var).clamp(0.0, 1.0)
        } else {
            0.0
        },
    }
}

/// Builds a synthetic histogram composed of Gaussian-like peaks at `(center, sigma, amplitude)`.
fn gaussian_mixture_histogram(peaks: &[(f64, f64, f64)]) -> [u64; 256] {
    let mut hist = [0u64; 256];
    for (i, slot) in hist.iter_mut().enumerate() {
        let x = i as f64;
        let mut val = 0.0_f64;
        for &(center, sigma, amp) in peaks {
            let z = (x - center) / sigma;
            val += amp * (-0.5 * z * z).exp();
        }
        *slot = val.round() as u64;
    }
    hist
}

#[test]
fn histogram_u8_empty_slice_is_all_zeros() {
    let hist = histogram_u8(&[]);
    assert_eq!(hist, [0u64; 256]);
}

#[test]
fn histogram_u8_counts_every_byte_value_accurately() {
    let mut pixels = Vec::with_capacity(256 * 3 + 5);
    for _ in 0..3 {
        for v in 0u8..=255 {
            pixels.push(v);
        }
    }
    pixels.extend_from_slice(&[0, 42, 42, 200, 255]);

    let hist = histogram_u8(&pixels);
    let total: u64 = hist.iter().sum();
    assert_eq!(total as usize, pixels.len());
    assert_eq!(hist[0], 4);
    assert_eq!(hist[42], 5);
    assert_eq!(hist[200], 4);
    assert_eq!(hist[255], 4);
    assert_eq!(hist[100], 3);
}

#[test]
fn otsu_all_zero_histogram_returns_empty_error() {
    let hist = [0u64; 256];
    assert_eq!(otsu(&hist), Err(OtsuError::EmptyHistogram));
}

#[test]
fn otsu_single_value_histogram_returns_value_with_zero_variance_and_effectiveness() {
    for &val in &[0u8, 1, 50, 128, 254, 255] {
        let mut hist = [0u64; 256];
        hist[usize::from(val)] = 77;

        let res = otsu(&hist).expect("single-valued histogram succeeds");
        assert_eq!(res.threshold, val);
        assert_eq!(res.between_class_variance, 0.0);
        assert_eq!(res.effectiveness, 0.0);
    }
}

#[test]
fn otsu_two_value_histogram_exact_variance_and_unit_effectiveness() {
    // Equal weights at 50 and 200: w0 = w1 = 0.5, sigma_b^2 = 0.25 * 150^2 = 5625.0.
    let mut hist = [0u64; 256];
    hist[50] = 100;
    hist[200] = 100;
    let res = otsu(&hist).expect("two-value histogram");
    assert_eq!(res.threshold, 50);
    assert!((res.between_class_variance - 5625.0).abs() < 1e-9);
    assert!((res.effectiveness - 1.0).abs() < 1e-12);

    // Asymmetric weights at 20 (weight 0.25) and 180 (weight 0.75):
    // sigma_b^2 = 0.25 * 0.75 * 160^2 = 4800.0, effectiveness = 1.0.
    let mut asym = [0u64; 256];
    asym[20] = 25;
    asym[180] = 75;
    let res2 = otsu(&asym).expect("asymmetric two-value histogram");
    assert_eq!(res2.threshold, 20);
    assert!((res2.between_class_variance - 4800.0).abs() < 1e-9);
    assert!((res2.effectiveness - 1.0).abs() < 1e-12);

    // Adjacent bins at the top of the range: 254 and 255.
    let mut top = [0u64; 256];
    top[254] = 10;
    top[255] = 10;
    let res3 = otsu(&top).expect("adjacent high two-value histogram");
    assert_eq!(res3.threshold, 254);
    assert!((res3.between_class_variance - 0.25).abs() < 1e-12);
    assert!((res3.effectiveness - 1.0).abs() < 1e-12);
}

#[test]
fn otsu_bimodal_50_200_threshold_lies_in_expected_interval() {
    // Pure two-spike 50/200.
    let mut spike = [0u64; 256];
    spike[50] = 500;
    spike[200] = 500;
    let res_spike = otsu(&spike).expect("spike bimodal");
    assert!(
        (50..=199).contains(&res_spike.threshold),
        "expected threshold in [50, 199], got {}",
        res_spike.threshold
    );

    // Broad bimodal peaks centered at 50 and 200.
    let spread = gaussian_mixture_histogram(&[(50.0, 15.0, 1000.0), (200.0, 15.0, 1000.0)]);
    let res_spread = otsu(&spread).expect("spread bimodal");
    assert!(
        (50..=199).contains(&res_spread.threshold),
        "expected threshold in [50, 199], got {}",
        res_spread.threshold
    );
    assert!(
        res_spread.effectiveness > 0.85,
        "well-separated bimodal should have high effectiveness, got {}",
        res_spread.effectiveness
    );
}

#[test]
fn otsu_symmetric_bimodal_gives_midpoint() {
    // Symmetric around 127.5 (modes at 64 and 191, h[i] == h[255 - i] with positive valley).
    let mut hist = [0u64; 256];
    for i in 0..128 {
        let x = i as f64;
        let v = (1000.0 * (-0.5 * ((x - 64.0) / 20.0).powi(2)).exp()
            + 1000.0 * (-0.5 * ((x - 191.0) / 20.0).powi(2)).exp())
        .round() as u64
            + 1;
        hist[i] = v;
        hist[255 - i] = v;
    }

    let res = otsu(&hist).expect("symmetric bimodal around 127.5");
    assert_eq!(res.threshold, 127);

    // Also verify shifted symmetric bimodal around 124.5 (modes at 50 and 199).
    let mut shifted = [0u64; 256];
    for d in 0..=124 {
        let left = 124 - d;
        let right = 125 + d;
        let x = left as f64;
        let v = (800.0 * (-0.5 * ((x - 50.0) / 18.0).powi(2)).exp()).round() as u64 + 1;
        shifted[left] = v;
        shifted[right] = v;
    }
    let res_shifted = otsu(&shifted).expect("symmetric bimodal around 124.5");
    assert_eq!(res_shifted.threshold, 124);
}

#[test]
fn otsu_tie_breaking_picks_smallest_threshold() {
    // Case 1: Flat zero valley between 50 and 200 — all t in 50..=199 have identical variance.
    let mut flat_valley = [0u64; 256];
    flat_valley[50] = 300;
    flat_valley[200] = 300;
    assert_eq!(otsu(&flat_valley).unwrap().threshold, 50);

    // Case 2: Sparse symmetric triple (50, 125, 200) — every t in 50..=199 ties,
    // so smallest t picks 50.
    let mut sym_sparse = [0u64; 256];
    sym_sparse[50] = 100;
    sym_sparse[125] = 1;
    sym_sparse[200] = 100;
    assert_eq!(
        otsu(&sym_sparse).expect("symmetric sparse tie").threshold,
        50
    );

    // Case 3: Adjacent symmetric triple (124, 125, 126) — only t = 124 and t = 125 tie
    // with mathematically identical between-class variance, so smallest t picks 124.
    let mut sym_adjacent = [0u64; 256];
    sym_adjacent[124] = 100;
    sym_adjacent[125] = 1;
    sym_adjacent[126] = 100;
    assert_eq!(
        otsu(&sym_adjacent)
            .expect("symmetric adjacent tie")
            .threshold,
        124
    );

    // Case 4: Symmetric broad modes centered at 50 and 200 with positive support across [50..=200]:
    // t = 124 and t = 125 tie mathematically, so smallest t picks 124.
    let mut sym_broad = [0u64; 256];
    sym_broad[125] = 10;
    for d in 1..=75 {
        let v = 10 + (d as u64) * (d as u64) / 10;
        sym_broad[125 - d] = v;
        sym_broad[125 + d] = v;
    }
    let res_broad = otsu(&sym_broad).expect("symmetric broad tie");
    assert_eq!(res_broad.threshold, 124);
}

#[test]
fn otsu_effectiveness_bounds_across_diverse_distributions() {
    let mut distributions: Vec<[u64; 256]> = Vec::new();

    // Uniform over 0..=255.
    distributions.push([10u64; 256]);

    // Ramp.
    let mut ramp = [0u64; 256];
    for (i, slot) in ramp.iter_mut().enumerate() {
        *slot = (i as u64) + 1;
    }
    distributions.push(ramp);

    // Single value.
    let mut single = [0u64; 256];
    single[99] = 500;
    distributions.push(single);

    // Extreme two-point.
    let mut extreme = [0u64; 256];
    extreme[0] = 1;
    extreme[255] = 1_000_000;
    distributions.push(extreme);

    // Trimodal.
    distributions.push(gaussian_mixture_histogram(&[
        (30.0, 10.0, 500.0),
        (128.0, 12.0, 700.0),
        (225.0, 10.0, 600.0),
    ]));

    for hist in &distributions {
        let res = otsu(hist).expect("non-empty histogram");
        assert!(res.between_class_variance.is_finite());
        assert!(res.between_class_variance >= 0.0);
        assert!(res.effectiveness.is_finite());
        assert!(
            (0.0..=1.0).contains(&res.effectiveness),
            "effectiveness out of [0, 1]: {}",
            res.effectiveness
        );
    }
}

#[test]
fn otsu_matches_brute_force_maximization_on_random_histograms() {
    let mut rng = Lcg::new(0x5EED_2813_CAFE_BABEu64);

    for trial in 0..40 {
        let mut hist = [0u64; 256];
        for (i, slot) in hist.iter_mut().enumerate() {
            // Mix dense and sparse histograms across trials.
            let r = rng.next_u32();
            if trial % 3 == 0 && !r.is_multiple_of(5) {
                continue;
            }
            let bias = if (trial % 2 == 0) && !(90..=170).contains(&i) {
                500
            } else {
                0
            };
            *slot = u64::from(r % 1000) + bias;
        }
        // Guarantee at least two distinct non-zero bins.
        hist[10] += 1;
        hist[240] += 1;

        let got = otsu(&hist).expect("otsu result");
        let expected = brute_otsu(&hist);

        assert!(
            (got.between_class_variance - expected.between_class_variance).abs() < 1e-8,
            "trial {trial}: variance mismatch: got {}, expected {}",
            got.between_class_variance,
            expected.between_class_variance
        );
        assert!(
            (got.effectiveness - expected.effectiveness).abs() < 1e-10,
            "trial {trial}: effectiveness mismatch: got {}, expected {}",
            got.effectiveness,
            expected.effectiveness
        );
        // Verify optimal threshold attains the brute-force maximum variance.
        let got_var_at_t = brute_multi_between_class_variance(&hist, &[got.threshold]);
        assert!(
            (got_var_at_t - expected.between_class_variance).abs() < 1e-8,
            "trial {trial}: threshold {} did not achieve maximum variance",
            got.threshold
        );
        assert_eq!(got.threshold, expected.threshold, "trial {trial}");
    }
}

#[test]
fn otsu_large_u64_counts_do_not_overflow_or_panic() {
    let mut hist = [0u64; 256];
    hist[40] = u64::MAX;
    hist[210] = u64::MAX;

    let res = otsu(&hist).expect("huge u64 counts succeed");
    assert_eq!(res.threshold, 40);
    // Equal weights at 40 and 210: 0.25 * 170^2 = 7225.0.
    assert!((res.between_class_variance - 7225.0).abs() < 1e-6);
    assert!((res.effectiveness - 1.0).abs() < 1e-12);

    // Every bin saturated at u64::MAX.
    let saturated = [u64::MAX; 256];
    let sat_res = otsu(&saturated).expect("all-MAX histogram succeeds");
    assert!(sat_res.between_class_variance.is_finite());
    assert!((0.0..=1.0).contains(&sat_res.effectiveness));
    assert_eq!(sat_res.threshold, 127);
}

#[test]
fn otsu_multi_rejects_bad_levels() {
    let mut hist = [0u64; 256];
    hist[50] = 10;
    hist[200] = 10;

    for bad in [0usize, 1, 5, 6, 16, usize::MAX] {
        assert_eq!(otsu_multi(&hist, bad), Err(OtsuError::BadLevels));
        assert_eq!(otsu_multi(&[0u64; 256], bad), Err(OtsuError::BadLevels));
    }
}

#[test]
fn otsu_multi_empty_histogram_returns_error_for_all_valid_levels() {
    let empty = [0u64; 256];
    for classes in 2..=4 {
        assert_eq!(otsu_multi(&empty, classes), Err(OtsuError::EmptyHistogram));
    }
}

#[test]
fn otsu_multi_two_classes_equals_otsu() {
    let mut rng = Lcg::new(0x1234_5678_9ABC_DEF0u64);
    let mut cases: Vec<[u64; 256]> = vec![
        [1u64; 256],
        gaussian_mixture_histogram(&[(50.0, 15.0, 500.0), (200.0, 15.0, 500.0)]),
        gaussian_mixture_histogram(&[
            (30.0, 10.0, 300.0),
            (120.0, 12.0, 400.0),
            (215.0, 10.0, 500.0),
        ]),
    ];

    let mut single = [0u64; 256];
    single[137] = 42;
    cases.push(single);

    let mut two = [0u64; 256];
    two[10] = 100;
    two[250] = 200;
    cases.push(two);

    for _ in 0..10 {
        let mut h = [0u64; 256];
        for slot in &mut h {
            *slot = u64::from(rng.next_u32() % 500);
        }
        cases.push(h);
    }

    for hist in &cases {
        let expected = otsu(hist).expect("otsu succeeds").threshold;
        let multi = otsu_multi(hist, 2).expect("otsu_multi(2) succeeds");
        assert_eq!(multi, vec![expected]);
    }
}

#[test]
fn otsu_multi_three_and_four_classes_on_trimodal_synthetic_data() {
    let trimodal = gaussian_mixture_histogram(&[
        (35.0, 10.0, 1000.0),
        (128.0, 10.0, 1000.0),
        (220.0, 10.0, 1000.0),
    ]);

    let t3 = otsu_multi(&trimodal, 3).expect("3-class otsu on trimodal");
    assert_eq!(t3.len(), 2);
    assert!(t3[0] < t3[1], "thresholds must be strictly ascending");
    assert!(
        (55..=105).contains(&t3[0]),
        "first threshold should separate mode 35 and mode 128, got {}",
        t3[0]
    );
    assert!(
        (150..=200).contains(&t3[1]),
        "second threshold should separate mode 128 and mode 220, got {}",
        t3[1]
    );

    let t4 = otsu_multi(&trimodal, 4).expect("4-class otsu on trimodal");
    assert_eq!(t4.len(), 3);
    assert!(
        t4[0] < t4[1] && t4[1] < t4[2],
        "4-class thresholds must be strictly ascending: {t4:?}"
    );

    // Adding a class can only maintain or improve between-class variance.
    let var2 = brute_multi_between_class_variance(&trimodal, &otsu_multi(&trimodal, 2).unwrap());
    let var3 = brute_multi_between_class_variance(&trimodal, &t3);
    let var4 = brute_multi_between_class_variance(&trimodal, &t4);
    assert!(var3 > var2, "3 classes should beat 2 on trimodal data");
    assert!(
        var4 >= var3 - 1e-9,
        "4 classes should have variance >= 3 classes ({var4} vs {var3})"
    );
}

#[test]
fn otsu_multi_four_classes_on_quadrimodal_synthetic_data() {
    let quad = gaussian_mixture_histogram(&[
        (25.0, 8.0, 1000.0),
        (90.0, 8.0, 1000.0),
        (165.0, 8.0, 1000.0),
        (230.0, 8.0, 1000.0),
    ]);

    let t4 = otsu_multi(&quad, 4).expect("4-class otsu on quadrimodal");
    assert_eq!(t4.len(), 3);
    assert!(t4[0] < t4[1] && t4[1] < t4[2]);
    assert!(
        (40..=75).contains(&t4[0]),
        "t1 should separate 25 and 90, got {}",
        t4[0]
    );
    assert!(
        (105..=150).contains(&t4[1]),
        "t2 should separate 90 and 165, got {}",
        t4[1]
    );
    assert!(
        (180..=215).contains(&t4[2]),
        "t3 should separate 165 and 230, got {}",
        t4[2]
    );
}

#[test]
fn otsu_multi_3_classes_matches_brute_force() {
    let hist = gaussian_mixture_histogram(&[
        (40.0, 14.0, 800.0),
        (115.0, 12.0, 500.0),
        (210.0, 16.0, 950.0),
    ]);

    let got = otsu_multi(&hist, 3).expect("otsu_multi(3)");
    let got_var = brute_multi_between_class_variance(&hist, &got);

    // Exhaustive reference over every valid pair (t1, t2) on support [0..=254].
    // Restrict brute-force inner scan to steps of 1 around the whole range using prefix sums
    // built independently inside the test.
    let mut p_cnt = [0.0_f64; 257];
    let mut p_sum = [0.0_f64; 257];
    for i in 0..256 {
        p_cnt[i + 1] = p_cnt[i] + (hist[i] as f64);
        p_sum[i + 1] = p_sum[i] + (i as f64) * (hist[i] as f64);
    }
    let total = p_cnt[256];
    let mu_t = p_sum[256] / total;
    let seg_var = |a: usize, b: usize| -> f64 {
        let c = p_cnt[b + 1] - p_cnt[a];
        if c == 0.0 {
            return 0.0;
        }
        let mu = (p_sum[b + 1] - p_sum[a]) / c;
        (c / total) * (mu - mu_t) * (mu - mu_t)
    };

    let mut best_var = -1.0_f64;
    let mut best_pair = (0u8, 1u8);
    for t1 in 0..254usize {
        for t2 in (t1 + 1)..255usize {
            let v = seg_var(0, t1) + seg_var(t1 + 1, t2) + seg_var(t2 + 1, 255);
            if v > best_var {
                best_var = v;
                best_pair = (t1 as u8, t2 as u8);
            }
        }
    }

    assert_eq!(got, vec![best_pair.0, best_pair.1]);
    assert!((got_var - best_var).abs() < 1e-9);
}

#[test]
fn otsu_multi_4_classes_matches_brute_force_on_compact_support() {
    // Support in [0..=60] so a naive O(60^3) triple loop runs instantaneously.
    let mut hist = [0u64; 256];
    let peaks = [
        (8.0, 2.5, 400.0),
        (22.0, 2.5, 500.0),
        (38.0, 2.5, 450.0),
        (52.0, 2.5, 600.0),
    ];
    for (i, slot) in hist.iter_mut().enumerate().take(61) {
        let x = i as f64;
        let mut val = 0.0;
        for &(c, s, a) in &peaks {
            let z = (x - c) / s;
            val += a * (-0.5 * z * z).exp();
        }
        *slot = val.round() as u64 + 1;
    }

    let got = otsu_multi(&hist, 4).expect("otsu_multi(4)");
    let got_var = brute_multi_between_class_variance(&hist, &got);

    let mut p_cnt = [0.0_f64; 257];
    let mut p_sum = [0.0_f64; 257];
    for i in 0..256 {
        p_cnt[i + 1] = p_cnt[i] + (hist[i] as f64);
        p_sum[i + 1] = p_sum[i] + (i as f64) * (hist[i] as f64);
    }
    let total = p_cnt[256];
    let mu_t = p_sum[256] / total;
    let seg_var = |a: usize, b: usize| -> f64 {
        let c = p_cnt[b + 1] - p_cnt[a];
        if c == 0.0 {
            return 0.0;
        }
        let mu = (p_sum[b + 1] - p_sum[a]) / c;
        (c / total) * (mu - mu_t) * (mu - mu_t)
    };

    let mut best_var = -1.0_f64;
    let mut best_triple = (0u8, 1u8, 2u8);
    for t1 in 0..58usize {
        for t2 in (t1 + 1)..59usize {
            for t3 in (t2 + 1)..60usize {
                let v = seg_var(0, t1)
                    + seg_var(t1 + 1, t2)
                    + seg_var(t2 + 1, t3)
                    + seg_var(t3 + 1, 255);
                if v > best_var {
                    best_var = v;
                    best_triple = (t1 as u8, t2 as u8, t3 as u8);
                }
            }
        }
    }

    assert_eq!(got, vec![best_triple.0, best_triple.1, best_triple.2]);
    assert!((got_var - best_var).abs() < 1e-9);
}

#[test]
fn otsu_multi_degenerate_few_distinct_bins_never_panics() {
    // Single-valued histograms at boundary and interior positions.
    for &v in &[0u8, 128, 255] {
        let mut hist = [0u64; 256];
        hist[usize::from(v)] = 25;

        for classes in 2..=4 {
            let ts = otsu_multi(&hist, classes).expect("single-valued multi succeeds");
            assert_eq!(ts.len(), classes - 1);
            for w in ts.windows(2) {
                assert!(w[0] < w[1], "thresholds must be strictly ascending: {ts:?}");
            }
        }
    }

    // Two adjacent bins at the top of u8 range with 3 and 4 classes.
    let mut top_two = [0u64; 256];
    top_two[254] = 10;
    top_two[255] = 20;
    for classes in 2..=4 {
        let ts = otsu_multi(&top_two, classes).expect("top-two multi succeeds");
        assert_eq!(ts.len(), classes - 1);
        for w in ts.windows(2) {
            assert!(w[0] < w[1], "thresholds must be strictly ascending: {ts:?}");
        }
    }
}

#[test]
fn binarize_output_values_and_threshold_boundary() {
    let pixels: Vec<u8> = (0u8..=255).collect();
    let out = binarize(&pixels, 16, 16, 127).expect("binarize 16x16");
    assert_eq!(out.len(), 256);
    for (i, &v) in out.iter().enumerate() {
        let expected = if i <= 127 { 0u8 } else { 255u8 };
        assert_eq!(v, expected, "mismatch at pixel intensity {i}");
    }

    // Boundary t = 0: only 0 maps to 0, everything >= 1 maps to 255.
    let out0 = binarize(&[0, 1, 2, 255], 2, 2, 0).expect("t=0");
    assert_eq!(out0, vec![0, 255, 255, 255]);

    // Boundary t = 255: every byte <= 255 maps to 0.
    let out255 = binarize(&[0, 127, 254, 255], 4, 1, 255).expect("t=255");
    assert_eq!(out255, vec![0, 0, 0, 0]);
}

#[test]
fn binarize_end_to_end_pipeline_segments_bimodal_image() {
    let width = 16;
    let height = 16;
    let mut pixels = Vec::with_capacity(width * height);
    for y in 0..height {
        for x in 0..width {
            let is_fg = (4..12).contains(&x) && (4..12).contains(&y);
            let intensity = if is_fg {
                200 + ((x + y) % 15) as u8
            } else {
                40 + ((x + y) % 15) as u8
            };
            pixels.push(intensity);
        }
    }

    let hist = histogram_u8(&pixels);
    let res = otsu(&hist).expect("otsu on bimodal image");
    let binary = binarize(&pixels, width, height, res.threshold).expect("binarize image");

    for y in 0..height {
        for x in 0..width {
            let is_fg = (4..12).contains(&x) && (4..12).contains(&y);
            let expected = if is_fg { 255u8 } else { 0u8 };
            assert_eq!(binary[y * width + x], expected, "pixel ({x}, {y})");
        }
    }
}

#[test]
fn binarize_empty_image_returns_empty_error() {
    assert_eq!(binarize(&[], 0, 0, 128), Err(OtsuError::EmptyImage));
    assert_eq!(binarize(&[], 0, 10, 128), Err(OtsuError::EmptyImage));
    assert_eq!(binarize(&[], 4, 4, 128), Err(OtsuError::EmptyImage));
}

#[test]
fn binarize_dimension_mismatch_returns_error() {
    let pixels = [10u8, 20, 30, 40, 50];

    assert_eq!(
        binarize(&pixels, 2, 2, 25),
        Err(OtsuError::DimensionMismatch {
            expected: 4,
            got: 5,
        })
    );
    assert_eq!(
        binarize(&pixels, 3, 2, 25),
        Err(OtsuError::DimensionMismatch {
            expected: 6,
            got: 5,
        })
    );
    assert_eq!(
        binarize(&pixels, 0, 5, 25),
        Err(OtsuError::DimensionMismatch {
            expected: 0,
            got: 5,
        })
    );
}

#[test]
fn binarize_dimension_overflow_counts_as_mismatch() {
    let pixels = [1u8, 2, 3, 4];

    let err1 = binarize(&pixels, usize::MAX, 2, 1).expect_err("overflow must fail");
    assert!(matches!(err1, OtsuError::DimensionMismatch { got: 4, .. }));

    let half_plus_one = (usize::MAX / 2) + 1;
    let err2 = binarize(&pixels, half_plus_one, 2, 1).expect_err("overflow must fail");
    assert!(matches!(err2, OtsuError::DimensionMismatch { got: 4, .. }));

    let err3 = binarize(&pixels, usize::MAX, usize::MAX, 1).expect_err("overflow must fail");
    assert!(matches!(err3, OtsuError::DimensionMismatch { got: 4, .. }));
}

#[test]
fn determinism_across_repeated_invocations() {
    let mut rng = Lcg::new(0xDEAD_BEEF_F00D_2813u64);
    let pixels: Vec<u8> = (0..4096).map(|_| (rng.next_u32() & 0xFF) as u8).collect();

    let h1 = histogram_u8(&pixels);
    let r1 = otsu(&h1).expect("first otsu");
    let m2_1 = otsu_multi(&h1, 2).expect("first multi 2");
    let m3_1 = otsu_multi(&h1, 3).expect("first multi 3");
    let m4_1 = otsu_multi(&h1, 4).expect("first multi 4");
    let b1 = binarize(&pixels, 64, 64, r1.threshold).expect("first binarize");

    for _ in 0..5 {
        let h2 = histogram_u8(&pixels);
        let r2 = otsu(&h2).expect("repeat otsu");
        let m2_2 = otsu_multi(&h2, 2).expect("repeat multi 2");
        let m3_2 = otsu_multi(&h2, 3).expect("repeat multi 3");
        let m4_2 = otsu_multi(&h2, 4).expect("repeat multi 4");
        let b2 = binarize(&pixels, 64, 64, r2.threshold).expect("repeat binarize");

        assert_eq!(h1, h2);
        assert_eq!(r1.threshold, r2.threshold);
        assert_eq!(
            r1.between_class_variance.to_bits(),
            r2.between_class_variance.to_bits()
        );
        assert_eq!(r1.effectiveness.to_bits(), r2.effectiveness.to_bits());
        assert_eq!(m2_1, m2_2);
        assert_eq!(m3_1, m3_2);
        assert_eq!(m4_1, m4_2);
        assert_eq!(b1, b2);
    }
}

#[test]
fn otsu_error_implements_display_and_std_error() {
    let errors: [OtsuError; 4] = [
        OtsuError::EmptyHistogram,
        OtsuError::EmptyImage,
        OtsuError::DimensionMismatch {
            expected: 16,
            got: 12,
        },
        OtsuError::BadLevels,
    ];
    for err in errors {
        let msg = err.to_string();
        assert!(!msg.is_empty(), "Display must produce a non-empty message");
        let dyn_err: &dyn Error = &err;
        assert!(dyn_err.source().is_none());
    }
}
