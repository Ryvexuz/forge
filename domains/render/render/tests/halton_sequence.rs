//! Tests for `render::halton_sequence`: radical inverse, Halton sequences, TAA jitter, and
//! 1D star discrepancy.

use render::halton_sequence::{
    HaltonError, Jitter, halton, halton_2d, jitter_sequence, radical_inverse, star_discrepancy_1d,
};

/// Fixed 64-bit LCG (Knuth MMIX constants) for deterministic Monte Carlo comparison.
struct Lcg(u64);

impl Lcg {
    fn next_u64(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0
    }

    fn next_unit_f64(&mut self) -> f64 {
        // Use the top 53 bits for an exact uniform value in [0, 1).
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }
}

fn assert_close(actual: f64, expected: f64, tol: f64) {
    assert!(
        (actual - expected).abs() <= tol,
        "expected {expected:.17}, got {actual:.17} (diff {:.3e}, tol {tol:.3e})",
        (actual - expected).abs()
    );
}

#[test]
fn radical_inverse_zero_is_zero_across_bases() {
    for base in [2u32, 3, 4, 5, 7, 10, 16, 256, 65_537, u32::MAX] {
        assert_eq!(radical_inverse(0, base), Ok(0.0));
    }
}

#[test]
fn radical_inverse_known_base2_values() {
    let expected = [
        0.0, 0.5, 0.25, 0.75, 0.125, 0.625, 0.375, 0.875, 0.0625, 0.5625, 0.3125, 0.8125, 0.1875,
        0.6875, 0.4375, 0.9375,
    ];
    for (i, &exp) in expected.iter().enumerate() {
        assert_eq!(radical_inverse(i as u64, 2), Ok(exp));
    }
}

#[test]
fn radical_inverse_known_base3_values() {
    let expected = [
        0.0,
        1.0 / 3.0,
        2.0 / 3.0,
        1.0 / 9.0,
        4.0 / 9.0,
        7.0 / 9.0,
        2.0 / 9.0,
        5.0 / 9.0,
        8.0 / 9.0,
        1.0 / 27.0,
    ];
    for (i, &exp) in expected.iter().enumerate() {
        assert_eq!(radical_inverse(i as u64, 3), Ok(exp));
    }
}

#[test]
fn radical_inverse_accepts_composite_and_other_bases() {
    // Base 4: 0, 1/4, 2/4, 3/4, 1/16
    assert_eq!(radical_inverse(1, 4), Ok(0.25));
    assert_eq!(radical_inverse(2, 4), Ok(0.5));
    assert_eq!(radical_inverse(3, 4), Ok(0.75));
    assert_eq!(radical_inverse(4, 4), Ok(0.0625));
    // Base 5: 0, 1/5, 2/5, 3/5, 4/5, 1/25
    assert_eq!(radical_inverse(1, 5), Ok(0.2));
    assert_eq!(radical_inverse(5, 5), Ok(0.04));
    // Base 6 (composite): 1/6, 5/6, 1/36
    assert_eq!(radical_inverse(1, 6), Ok(1.0 / 6.0));
    assert_eq!(radical_inverse(5, 6), Ok(5.0 / 6.0));
    assert_eq!(radical_inverse(6, 6), Ok(1.0 / 36.0));
    // Base 10 (composite): 123 -> 0.321
    assert_eq!(radical_inverse(123, 10), Ok(321.0 / 1000.0));
}

#[test]
fn radical_inverse_base2_matches_bit_reversal_exactly() {
    let two_pow_64 = (1u128 << 64) as f64;
    for i in 0u64..1024 {
        let expected = (i.reverse_bits() as f64) / two_pow_64;
        let actual = radical_inverse(i, 2).unwrap();
        assert_eq!(actual.to_bits(), expected.to_bits(), "mismatch at i={i}");
    }
    let samples = [
        1_000_000u64,
        0x1234_5678_9ABC_DEF0,
        0xAAAA_AAAA_AAAA_AAAA,
        0x5555_5555_5555_5555,
        0x0000_FFFF_FFFF_FFFF,
        (1u64 << 53) - 1,
        (1u64 << 53),
    ];
    for &i in &samples {
        let expected = (i.reverse_bits() as f64) / two_pow_64;
        assert!(expected < 1.0);
        let actual = radical_inverse(i, 2).unwrap();
        assert_eq!(actual.to_bits(), expected.to_bits(), "mismatch at i={i:#x}");
    }
}

fn check_permutation_block(base: u32, k: u32) {
    let count = (base as usize).pow(k);
    let mut seen = vec![false; count];
    for i in 0..count {
        let v = radical_inverse(i as u64, base).unwrap();
        assert!((0.0..1.0).contains(&v));
        let scaled = v * count as f64;
        let bucket = scaled.round() as usize;
        assert_close(scaled, bucket as f64, 1e-9);
        assert!(bucket < count, "bucket out of range for base={base}, k={k}");
        assert!(
            !seen[bucket],
            "duplicate bucket {bucket} for base={base}, k={k}"
        );
        seen[bucket] = true;
    }
    assert!(seen.into_iter().all(|b| b));
}

#[test]
fn radical_inverse_permutation_blocks_base2() {
    for k in 1..=8 {
        check_permutation_block(2, k);
    }
}

#[test]
fn radical_inverse_permutation_blocks_base3() {
    for k in 1..=5 {
        check_permutation_block(3, k);
    }
}

#[test]
fn radical_inverse_permutation_blocks_base5() {
    for k in 1..=4 {
        check_permutation_block(5, k);
    }
}

#[test]
fn radical_inverse_u64_max_strictly_below_one() {
    for base in [2u32, 3, 5, 7, 10, 16, 256, 65_537, u32::MAX] {
        for index in [u64::MAX, u64::MAX - 1, u64::MAX - 2048, u64::MAX / 2] {
            let v = radical_inverse(index, base).unwrap();
            assert!(v.is_finite(), "non-finite for index={index}, base={base}");
            assert!(
                (0.0..1.0).contains(&v),
                "out of [0, 1) for index={index}, base={base}: {v:.17}"
            );
        }
    }
}

#[test]
fn radical_inverse_handles_extreme_base_and_digit_boundary_indices() {
    // 3^40 - 1 is the largest all-2s base-3 number fitting in u64.
    let all_twos_b3 = 3u64.pow(40) - 1;
    let v = radical_inverse(all_twos_b3, 3).unwrap();
    assert!((0.0..1.0).contains(&v));
    assert!(v > 0.999_999);

    let big_base = u32::MAX;
    let v_big = radical_inverse(u64::MAX, big_base).unwrap();
    assert!((0.0..1.0).contains(&v_big));

    let v_one = radical_inverse(1, big_base).unwrap();
    assert_close(v_one, 1.0 / f64::from(big_base), 1e-18);
}

#[test]
fn radical_inverse_rejects_base_below_two() {
    assert_eq!(radical_inverse(0, 0), Err(HaltonError::BaseTooSmall));
    assert_eq!(radical_inverse(5, 0), Err(HaltonError::BaseTooSmall));
    assert_eq!(radical_inverse(0, 1), Err(HaltonError::BaseTooSmall));
    assert_eq!(radical_inverse(42, 1), Err(HaltonError::BaseTooSmall));
}

#[test]
fn halton_multidimensional_known_points() {
    let bases = [2u32, 3, 5, 7];
    assert_eq!(halton(0, &bases), Ok(vec![0.0, 0.0, 0.0, 0.0]));
    assert_eq!(
        halton(1, &bases),
        Ok(vec![0.5, 1.0 / 3.0, 1.0 / 5.0, 1.0 / 7.0])
    );
    assert_eq!(
        halton(2, &bases),
        Ok(vec![0.25, 2.0 / 3.0, 2.0 / 5.0, 2.0 / 7.0])
    );
    assert_eq!(
        halton(3, &bases),
        Ok(vec![0.75, 1.0 / 9.0, 3.0 / 5.0, 3.0 / 7.0])
    );
    assert_eq!(
        halton(4, &bases),
        Ok(vec![0.125, 4.0 / 9.0, 4.0 / 5.0, 4.0 / 7.0])
    );
}

#[test]
fn halton_empty_bases_returns_empty_vec() {
    assert_eq!(halton(0, &[]), Ok(Vec::new()));
    assert_eq!(halton(17, &[]), Ok(Vec::new()));
}

#[test]
fn halton_rejects_base_below_two() {
    assert_eq!(halton(1, &[0]), Err(HaltonError::BaseTooSmall));
    assert_eq!(halton(1, &[1]), Err(HaltonError::BaseTooSmall));
    assert_eq!(halton(1, &[2, 1]), Err(HaltonError::BaseTooSmall));
    assert_eq!(halton(1, &[2, 3, 0]), Err(HaltonError::BaseTooSmall));
}

#[test]
fn halton_rejects_composite_bases() {
    let composites = [
        4u32,
        6,
        8,
        9,
        10,
        12,
        15,
        21,
        25,
        49,
        121,
        1000,
        u32::MAX - 1,
    ];
    for &c in &composites {
        assert_eq!(halton(1, &[c]), Err(HaltonError::BaseNotPrime), "base={c}");
        assert_eq!(
            halton(1, &[2, 3, c]),
            Err(HaltonError::BaseNotPrime),
            "base={c}"
        );
    }
}

#[test]
fn halton_accepts_large_prime_bases() {
    let primes = [65_537u32, 999_999_937, 2_147_483_647];
    let pt = halton(1, &primes).unwrap();
    assert_eq!(pt.len(), primes.len());
    for (&val, &p) in pt.iter().zip(&primes) {
        assert_eq!(val, 1.0 / f64::from(p));
    }
}

#[test]
fn halton_2d_first_eight_points() {
    let expected = [
        [0.0, 0.0],
        [0.5, 1.0 / 3.0],
        [0.25, 2.0 / 3.0],
        [0.75, 1.0 / 9.0],
        [0.125, 4.0 / 9.0],
        [0.625, 7.0 / 9.0],
        [0.375, 2.0 / 9.0],
        [0.875, 5.0 / 9.0],
    ];
    for (i, &exp) in expected.iter().enumerate() {
        assert_eq!(halton_2d(i as u64), exp, "mismatch at index {i}");
    }
}

#[test]
fn jitter_sequence_range_and_ndc_scaling_1080p() {
    let width = 1920u32;
    let height = 1080u32;
    let seq = jitter_sequence(64, width, height).unwrap();
    assert_eq!(seq.len(), 64);

    // Index 0 must be skipped: first sample corresponds to Halton index 1.
    let first: Jitter = seq[0];
    assert_eq!(first.x_px, 0.5 - 0.5);
    assert_eq!(first.y_px, 1.0 / 3.0 - 0.5);

    for (i, j) in seq.iter().enumerate() {
        let [hx, hy] = halton_2d((i + 1) as u64);
        assert!((-0.5..0.5).contains(&j.x_px));
        assert!((-0.5..0.5).contains(&j.y_px));
        assert_eq!(j.x_px, hx - 0.5);
        assert_eq!(j.y_px, hy - 0.5);
        assert_close(j.x_ndc, 2.0 * j.x_px / f64::from(width), 1e-18);
        assert_close(j.y_ndc, 2.0 * j.y_px / f64::from(height), 1e-18);
    }
}

#[test]
fn jitter_sequence_mean_over_16_samples_near_zero() {
    let seq = jitter_sequence(16, 1920, 1080).unwrap();
    let mean_x = seq.iter().map(|j| j.x_px).sum::<f64>() / 16.0;
    let mean_y = seq.iter().map(|j| j.y_px).sum::<f64>() / 16.0;
    assert!(mean_x.abs() < 0.05, "mean_x={mean_x}");
    assert!(mean_y.abs() < 0.05, "mean_y={mean_y}");

    let mean_x_ndc = seq.iter().map(|j| j.x_ndc).sum::<f64>() / 16.0;
    let mean_y_ndc = seq.iter().map(|j| j.y_ndc).sum::<f64>() / 16.0;
    assert_close(mean_x_ndc, 2.0 * mean_x / 1920.0, 1e-18);
    assert_close(mean_y_ndc, 2.0 * mean_y / 1080.0, 1e-18);
}

#[test]
fn jitter_sequence_rejects_zero_length() {
    assert_eq!(jitter_sequence(0, 1920, 1080), Err(HaltonError::ZeroLength));
}

#[test]
fn jitter_sequence_rejects_bad_viewport() {
    assert_eq!(jitter_sequence(8, 0, 1080), Err(HaltonError::BadViewport));
    assert_eq!(jitter_sequence(8, 1920, 0), Err(HaltonError::BadViewport));
    assert_eq!(jitter_sequence(8, 0, 0), Err(HaltonError::BadViewport));
}

#[test]
fn star_discrepancy_known_sets() {
    assert_close(star_discrepancy_1d(&[0.5]).unwrap(), 0.5, 1e-15);
    assert_close(star_discrepancy_1d(&[0.0]).unwrap(), 1.0, 1e-15);
    assert_close(star_discrepancy_1d(&[1.0]).unwrap(), 1.0, 1e-15);
    assert_close(star_discrepancy_1d(&[0.25, 0.75]).unwrap(), 0.25, 1e-15);
    assert_close(star_discrepancy_1d(&[0.75, 0.25]).unwrap(), 0.25, 1e-15);
    assert_close(star_discrepancy_1d(&[0.0, 0.5]).unwrap(), 0.5, 1e-15);
    assert_close(
        star_discrepancy_1d(&[5.0 / 6.0, 1.0 / 6.0, 3.0 / 6.0]).unwrap(),
        1.0 / 6.0,
        1e-15,
    );
    // Negative zero is equal to 0.0 and must behave cleanly.
    assert_close(star_discrepancy_1d(&[-0.0, 0.5]).unwrap(), 0.5, 1e-15);
}

#[test]
fn star_discrepancy_halton_beats_lcg_at_256() {
    let n = 256usize;
    let halton_b2: Vec<f64> = (0..n)
        .map(|i| radical_inverse(i as u64, 2).unwrap())
        .collect();
    let halton_b3: Vec<f64> = (0..n)
        .map(|i| radical_inverse(i as u64, 3).unwrap())
        .collect();

    let mut lcg = Lcg(0x9E37_79B9_7F4A_7C15);
    let random: Vec<f64> = (0..n).map(|_| lcg.next_unit_f64()).collect();

    let d_h2 = star_discrepancy_1d(&halton_b2).unwrap();
    let d_h3 = star_discrepancy_1d(&halton_b3).unwrap();
    let d_rand = star_discrepancy_1d(&random).unwrap();

    assert!(
        d_h2 < d_rand,
        "expected Halton base-2 discrepancy ({d_h2}) < LCG ({d_rand})"
    );
    assert!(
        d_h3 < d_rand,
        "expected Halton base-3 discrepancy ({d_h3}) < LCG ({d_rand})"
    );
    // Exact Van der Corput base-2 discrepancy at n = 2^8 is 1/256.
    assert_close(d_h2, 1.0 / 256.0, 1e-15);
}

#[test]
fn star_discrepancy_rejects_empty_slice() {
    assert_eq!(star_discrepancy_1d(&[]), Err(HaltonError::ZeroLength));
}

#[test]
fn star_discrepancy_rejects_non_finite_and_out_of_range() {
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -0.001, 1.001] {
        assert_eq!(
            star_discrepancy_1d(&[0.2, bad, 0.8]),
            Err(HaltonError::InvalidSample),
            "expected InvalidSample for {bad}"
        );
    }
}

#[test]
fn outputs_are_deterministic_and_error_display_is_non_empty() {
    let a_rad: Vec<u64> = (0..128)
        .map(|i| radical_inverse(i, 3).unwrap().to_bits())
        .collect();
    let b_rad: Vec<u64> = (0..128)
        .map(|i| radical_inverse(i, 3).unwrap().to_bits())
        .collect();
    assert_eq!(a_rad, b_rad);

    let a_hal: Vec<Vec<f64>> = (0..32).map(|i| halton(i, &[2, 3, 5]).unwrap()).collect();
    let b_hal: Vec<Vec<f64>> = (0..32).map(|i| halton(i, &[2, 3, 5]).unwrap()).collect();
    assert_eq!(a_hal, b_hal);

    let a_jit = jitter_sequence(32, 1280, 720).unwrap();
    let b_jit = jitter_sequence(32, 1280, 720).unwrap();
    assert_eq!(a_jit, b_jit);

    let d_in: Vec<f64> = a_jit.iter().map(|j| j.x_px + 0.5).collect();
    assert_eq!(
        star_discrepancy_1d(&d_in).unwrap().to_bits(),
        star_discrepancy_1d(&d_in).unwrap().to_bits()
    );

    for err in [
        HaltonError::BaseTooSmall,
        HaltonError::BaseNotPrime,
        HaltonError::ZeroLength,
        HaltonError::BadViewport,
        HaltonError::InvalidSample,
    ] {
        assert!(!err.to_string().is_empty());
    }
}
