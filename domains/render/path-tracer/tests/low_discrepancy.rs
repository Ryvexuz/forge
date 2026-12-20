//! Integration tests for `path_tracer::low_discrepancy` (G2105).

use std::collections::BTreeSet;

use path_tracer::low_discrepancy::{
    LowDiscrepancyError, cranley_patterson, halton, owen_scramble, r2, radical_inverse,
    scrambled_sobol_2d, sobol_2d, star_discrepancy_2d_estimate,
};

const TOL: f64 = 1e-12;

fn assert_close(actual: f64, expected: f64, tol: f64, ctx: &str) {
    assert!(
        (actual - expected).abs() <= tol,
        "{ctx}: expected {expected}, got {actual} (diff = {})",
        (actual - expected).abs()
    );
}

fn assert_in_unit(x: f64, ctx: &str) {
    assert!(
        x.is_finite() && (0.0..1.0).contains(&x),
        "{ctx}: expected value in [0, 1), got {x:?}"
    );
}

#[test]
fn test_01_radical_inverse_base_2_index_1() {
    let val = radical_inverse(2, 1).expect("base 2 is prime");
    assert_close(val, 0.5, TOL, "radical_inverse(2, 1)");
}

#[test]
fn test_02_radical_inverse_base_2_index_3() {
    let val = radical_inverse(2, 3).expect("base 2 is prime");
    assert_close(val, 0.75, TOL, "radical_inverse(2, 3)");
}

#[test]
fn test_03_radical_inverse_base_3_index_1() {
    let val = radical_inverse(3, 1).expect("base 3 is prime");
    assert_close(val, 1.0 / 3.0, TOL, "radical_inverse(3, 1)");
}

#[test]
fn test_04_radical_inverse_rejects_base_4() {
    assert_eq!(radical_inverse(4, 1), Err(LowDiscrepancyError::InvalidBase));
    assert_eq!(radical_inverse(9, 2), Err(LowDiscrepancyError::InvalidBase));
    assert_eq!(
        radical_inverse(1008, 1),
        Err(LowDiscrepancyError::InvalidBase)
    );
}

#[test]
fn test_05_radical_inverse_rejects_base_1_and_out_of_bounds() {
    assert_eq!(radical_inverse(0, 1), Err(LowDiscrepancyError::InvalidBase));
    assert_eq!(radical_inverse(1, 1), Err(LowDiscrepancyError::InvalidBase));
    assert_eq!(
        radical_inverse(1013, 1),
        Err(LowDiscrepancyError::InvalidBase)
    );
    // Upper bound 1009 is prime and accepted.
    let val = radical_inverse(1009, 1).expect("1009 is prime and within range");
    assert_close(val, 1.0 / 1009.0, TOL, "radical_inverse(1009, 1)");
}

#[test]
fn test_06_halton_dim_0_matches_base_2() {
    for index in 0..64u64 {
        let h = halton(index, 0).expect("dim 0 is valid");
        let r = radical_inverse(2, index).expect("base 2 is valid");
        assert_eq!(h.to_bits(), r.to_bits(), "dim 0 mismatch at index {index}");
    }
}

#[test]
fn test_07_halton_dim_1_matches_base_3() {
    for index in 0..64u64 {
        let h = halton(index, 1).expect("dim 1 is valid");
        let r = radical_inverse(3, index).expect("base 3 is valid");
        assert_eq!(h.to_bits(), r.to_bits(), "dim 1 mismatch at index {index}");
    }
}

#[test]
fn test_08_halton_rejects_dim_32_and_accepts_dim_31() {
    assert_eq!(halton(1, 32), Err(LowDiscrepancyError::DimensionOutOfRange));
    assert_eq!(
        halton(0, 100),
        Err(LowDiscrepancyError::DimensionOutOfRange)
    );
    // 32nd prime (dim 31) is 131.
    let h31 = halton(1, 31).expect("dim 31 is valid");
    assert_close(h31, 1.0 / 131.0, TOL, "halton(1, 31)");
}

#[test]
fn test_09_sobol_dim0_first_8_exact_dyadics() {
    let expected: [f64; 8] = [0.0, 0.5, 0.25, 0.75, 0.125, 0.625, 0.375, 0.875];
    for (i, &exp) in expected.iter().enumerate() {
        let (x, _) = sobol_2d(i as u32);
        assert_eq!(x.to_bits(), exp.to_bits(), "sobol_2d({i}).0");
    }
}

#[test]
fn test_10_sobol_dim1_indices_1_to_4_hardcoded() {
    let expected: [(u32, f64); 4] = [(1, 0.5), (2, 0.75), (3, 0.25), (4, 0.625)];
    for (idx, exp) in expected {
        let (_, y) = sobol_2d(idx);
        assert_eq!(y.to_bits(), exp.to_bits(), "sobol_2d({idx}).1");
    }
}

#[test]
fn test_11_sobol_dim0_stratification_for_powers_of_two() {
    for k in 1..=8u32 {
        let n = 1usize << k;
        let mut counts = vec![0usize; n];
        for i in 0..n {
            let (x, _) = sobol_2d(i as u32);
            let bin = (x * (n as f64)).floor() as usize;
            assert!(bin < n, "bin out of range for k={k}, i={i}");
            counts[bin] += 1;
        }
        assert!(
            counts.iter().all(|&c| c == 1),
            "expected exactly 1 point per 2^{k} interval in dim 0, got {counts:?}"
        );
    }
}

#[test]
fn test_12_sobol_first_16_points_form_0_2_net() {
    let pts: Vec<(f64, f64)> = (0..16u32).map(sobol_2d).collect();

    // Check 4x4 grid as well as all other (0, 4, 2)-net elementary interval shapes.
    let shapes = [(4usize, 4usize), (16, 1), (8, 2), (2, 8), (1, 16)];
    for (nx, ny) in shapes {
        let mut cells = vec![0usize; nx * ny];
        for &(x, y) in &pts {
            let cx = (x * (nx as f64)).floor() as usize;
            let cy = (y * (ny as f64)).floor() as usize;
            cells[cx * ny + cy] += 1;
        }
        assert!(
            cells.iter().all(|&c| c == 1),
            "expected 1 point per cell for {nx}x{ny} elementary intervals, got {cells:?}"
        );
    }
}

#[test]
fn test_13_owen_scramble_same_seed_is_deterministic() {
    let seed = 0x1234_5678u32;
    for x in [0u32, 1, 7, 42, 0x8000_0000, 0xAAAA_5555, u32::MAX] {
        let a = owen_scramble(x, seed);
        let b = owen_scramble(x, seed);
        assert_eq!(a, b, "owen_scramble must be deterministic for x={x:#x}");
    }
    for i in 0..64u32 {
        assert_eq!(
            scrambled_sobol_2d(i, seed),
            scrambled_sobol_2d(i, seed),
            "scrambled_sobol_2d must be deterministic at index {i}"
        );
    }
}

#[test]
fn test_14_owen_scramble_different_seeds_give_different_sequences() {
    let seq_a: Vec<(f64, f64)> = (0..32u32).map(|i| scrambled_sobol_2d(i, 1)).collect();
    let seq_b: Vec<(f64, f64)> = (0..32u32).map(|i| scrambled_sobol_2d(i, 2)).collect();
    assert_ne!(seq_a, seq_b, "distinct seeds must yield distinct sequences");

    let raw_a: Vec<u32> = (0..32u32).map(|x| owen_scramble(x, 11)).collect();
    let raw_b: Vec<u32> = (0..32u32).map(|x| owen_scramble(x, 29)).collect();
    assert_ne!(
        raw_a, raw_b,
        "distinct seeds must yield distinct owen_scramble outputs"
    );
}

#[test]
fn test_15_scrambled_sobol_preserves_4x4_stratification() {
    for seed in [0u32, 1, 42, 1337, 0xDEAD_BEEF, u32::MAX] {
        let mut cells = [0usize; 16];
        for i in 0..16u32 {
            let (x, y) = scrambled_sobol_2d(i, seed);
            assert_in_unit(x, "scrambled_sobol_2d.0");
            assert_in_unit(y, "scrambled_sobol_2d.1");
            let cx = (x * 4.0).floor() as usize;
            let cy = (y * 4.0).floor() as usize;
            cells[cx * 4 + cy] += 1;
        }
        assert!(
            cells.iter().all(|&c| c == 1),
            "seed {seed:#x} broke 4x4 stratification: {cells:?}"
        );
    }
}

#[test]
fn test_16_all_outputs_in_unit_interval_over_10000_indices() {
    for i in 0..10_000u64 {
        let ri = radical_inverse(5, i).expect("base 5 is valid");
        assert_in_unit(ri, "radical_inverse(5, i)");

        let h = halton(i, (i as usize) % 32).expect("dim < 32 is valid");
        assert_in_unit(h, "halton");

        let (sx, sy) = sobol_2d(i as u32);
        assert_in_unit(sx, "sobol_2d.0");
        assert_in_unit(sy, "sobol_2d.1");

        let (ssx, ssy) = scrambled_sobol_2d(i as u32, 99);
        assert_in_unit(ssx, "scrambled_sobol_2d.0");
        assert_in_unit(ssy, "scrambled_sobol_2d.1");

        let (rx, ry) = r2(i);
        assert_in_unit(rx, "r2.0");
        assert_in_unit(ry, "r2.1");

        let cp = cranley_patterson(rx, 0.371_234_5).expect("valid shift");
        assert_in_unit(cp, "cranley_patterson");
    }
}

#[test]
fn test_17_r2_in_unit_and_pairwise_distinct_first_1000() {
    let mut seen: BTreeSet<(u64, u64)> = BTreeSet::new();
    for i in 0..1000u64 {
        let (x, y) = r2(i);
        assert_in_unit(x, "r2.0");
        assert_in_unit(y, "r2.1");
        let inserted = seen.insert((x.to_bits(), y.to_bits()));
        assert!(inserted, "duplicate R2 point at index {i}: ({x}, {y})");
    }
    assert_eq!(seen.len(), 1000);
}

#[test]
fn test_18_cranley_patterson_wraps_correctly() {
    let no_wrap = cranley_patterson(0.25, 0.5).expect("valid");
    assert_close(no_wrap, 0.75, TOL, "0.25 + 0.5");

    let wrapped = cranley_patterson(0.7, 0.5).expect("valid");
    assert_close(wrapped, 0.2, TOL, "(0.7 + 0.5) mod 1");

    let exact_wrap = cranley_patterson(0.5, 0.5).expect("valid");
    assert_close(exact_wrap, 0.0, TOL, "(0.5 + 0.5) mod 1");

    let near_one = 1.0 - f64::EPSILON / 2.0;
    let tiny = cranley_patterson(near_one, 1e-18).expect("valid near-1 input");
    assert_in_unit(tiny, "near-1 wrap");
}

#[test]
fn test_19_cranley_patterson_rejects_nan_and_one_and_invalid() {
    assert_eq!(
        cranley_patterson(f64::NAN, 0.5),
        Err(LowDiscrepancyError::OutOfRange)
    );
    assert_eq!(
        cranley_patterson(0.5, f64::NAN),
        Err(LowDiscrepancyError::OutOfRange)
    );
    assert_eq!(
        cranley_patterson(1.0, 0.0),
        Err(LowDiscrepancyError::OutOfRange)
    );
    assert_eq!(
        cranley_patterson(0.0, 1.0),
        Err(LowDiscrepancyError::OutOfRange)
    );
    assert_eq!(
        cranley_patterson(-0.1, 0.5),
        Err(LowDiscrepancyError::OutOfRange)
    );
    assert_eq!(
        cranley_patterson(0.5, f64::INFINITY),
        Err(LowDiscrepancyError::OutOfRange)
    );
    assert_eq!(
        cranley_patterson(f64::NEG_INFINITY, 0.5),
        Err(LowDiscrepancyError::OutOfRange)
    );
}

#[test]
fn test_20_sobol_256_discrepancy_less_than_fixed_lcg_reference() {
    let sobol_pts: Vec<(f64, f64)> = (0..256u32).map(sobol_2d).collect();

    // Fixed deterministic LCG reference point set (Numerical Recipes 32-bit LCG).
    let mut state: u32 = 0x1234_5678;
    let mut next_u = || {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        f64::from(state) / 4_294_967_296.0
    };
    let lcg_pts: Vec<(f64, f64)> = (0..256).map(|_| (next_u(), next_u())).collect();

    let sobol_disc = star_discrepancy_2d_estimate(&sobol_pts, 64).expect("valid Sobol points");
    let lcg_disc = star_discrepancy_2d_estimate(&lcg_pts, 64).expect("valid LCG points");

    assert_in_unit(sobol_disc, "sobol discrepancy");
    assert_in_unit(lcg_disc, "lcg discrepancy");
    assert!(
        sobol_disc < lcg_disc,
        "expected Sobol 256-pt discrepancy ({sobol_disc}) < LCG discrepancy ({lcg_disc})"
    );
}

#[test]
fn test_21_discrepancy_rejects_empty_zero_grid_and_bad_points() {
    assert_eq!(
        star_discrepancy_2d_estimate(&[], 16),
        Err(LowDiscrepancyError::Empty)
    );
    assert_eq!(
        star_discrepancy_2d_estimate(&[(0.5, 0.5)], 0),
        Err(LowDiscrepancyError::Empty)
    );
    assert_eq!(
        star_discrepancy_2d_estimate(&[(f64::NAN, 0.5)], 8),
        Err(LowDiscrepancyError::OutOfRange)
    );
    assert_eq!(
        star_discrepancy_2d_estimate(&[(0.5, 1.0)], 8),
        Err(LowDiscrepancyError::OutOfRange)
    );
    assert_eq!(
        star_discrepancy_2d_estimate(&[(-0.01, 0.5)], 8),
        Err(LowDiscrepancyError::OutOfRange)
    );
}

#[test]
fn test_22_sequences_are_bit_identical_across_repeated_calls() {
    for i in 0..128u64 {
        assert_eq!(
            radical_inverse(7, i).expect("ok").to_bits(),
            radical_inverse(7, i).expect("ok").to_bits()
        );
        assert_eq!(
            halton(i, 5).expect("ok").to_bits(),
            halton(i, 5).expect("ok").to_bits()
        );

        let (sx1, sy1) = sobol_2d(i as u32);
        let (sx2, sy2) = sobol_2d(i as u32);
        assert_eq!(
            (sx1.to_bits(), sy1.to_bits()),
            (sx2.to_bits(), sy2.to_bits())
        );

        let (ssx1, ssy1) = scrambled_sobol_2d(i as u32, 0xCAFE_BABE);
        let (ssx2, ssy2) = scrambled_sobol_2d(i as u32, 0xCAFE_BABE);
        assert_eq!(
            (ssx1.to_bits(), ssy1.to_bits()),
            (ssx2.to_bits(), ssy2.to_bits())
        );

        let (rx1, ry1) = r2(i);
        let (rx2, ry2) = r2(i);
        assert_eq!(
            (rx1.to_bits(), ry1.to_bits()),
            (rx2.to_bits(), ry2.to_bits())
        );
    }
}

#[test]
fn test_23_halton_index_0_gives_zero_all_dims() {
    for dim in 0..32 {
        let val = halton(0, dim).expect("dim < 32 is valid");
        assert_eq!(
            val.to_bits(),
            0.0_f64.to_bits(),
            "halton(0, {dim}) must be 0.0"
        );
    }
}

#[test]
fn test_24_radical_inverse_extreme_indices_stay_in_unit() {
    for base in [2u32, 3, 5, 31, 131, 1009] {
        let val = radical_inverse(base, u64::MAX).expect("valid prime base");
        assert_in_unit(val, "radical_inverse(base, u64::MAX)");
    }
}

#[test]
fn test_25_owen_scramble_preserves_dyadic_prefix_bijection() {
    for k in 1..=6u32 {
        let count = 1u32 << k;
        let shift = 32 - k;
        let mut seen = BTreeSet::new();
        for prefix in 0..count {
            let x = prefix << shift;
            let scrambled = owen_scramble(x, 0x55AA_1234);
            seen.insert(scrambled >> shift);
        }
        assert_eq!(
            seen.len(),
            count as usize,
            "owen_scramble must permute {k}-bit MSB prefixes bijectively"
        );
    }
}

#[test]
fn test_26_error_display_and_std_error() {
    let errors = [
        LowDiscrepancyError::InvalidBase,
        LowDiscrepancyError::DimensionOutOfRange,
        LowDiscrepancyError::OutOfRange,
        LowDiscrepancyError::Empty,
    ];
    for err in errors {
        let msg = err.to_string();
        assert!(
            !msg.is_empty(),
            "Display message must be non-empty for {err:?}"
        );
        let dyn_err: &dyn std::error::Error = &err;
        assert!(dyn_err.source().is_none());
    }
}
