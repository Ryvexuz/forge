use block_sim::routh_hurwitz::{
    RouthError, RouthReport, RouthTable, Stability, critical_gain, is_hurwitz_stable, routh_table,
};

/// Multiply two polynomials given in descending powers of `s`.
fn poly_mul(a: &[f64], b: &[f64]) -> Vec<f64> {
    let mut out = vec![0.0; a.len() + b.len() - 1];
    for (i, &ca) in a.iter().enumerate() {
        for (j, &cb) in b.iter().enumerate() {
            out[i + j] += ca * cb;
        }
    }
    out
}

/// Build a monic polynomial from real roots `r` (`s - r`) and conjugate complex
/// pairs `(re, im)` (`s^2 - 2*re*s + (re^2 + im^2)`).
fn poly_from_roots(real_roots: &[f64], complex_pairs: &[(f64, f64)]) -> Vec<f64> {
    let mut p = vec![1.0];
    for &r in real_roots {
        p = poly_mul(&p, &[1.0, -r]);
    }
    for &(re, im) in complex_pairs {
        p = poly_mul(&p, &[1.0, -2.0 * re, re * re + im * im]);
    }
    p
}

/// Simple deterministic SplitMix64 PRNG for seeded tests.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// Uniform float in `[-10.0, 10.0]`, never exact zero unless caller requests it.
    fn uniform(&mut self, lo: f64, hi: f64) -> f64 {
        let u = (self.next_u64() >> 11) as f64 / ((1u64 << 53) as f64);
        lo + (hi - lo) * u
    }
}

fn assert_table_shape(table: &RouthTable, degree: usize) {
    assert_eq!(table.rows.len(), degree + 1);
    for (r, row) in table.rows.iter().enumerate() {
        assert_eq!(row.len(), (degree - r) / 2 + 1);
        for &v in row {
            assert!(v.is_finite(), "non-finite entry in Routh table: {v}");
        }
    }
}

#[test]
fn degree_1_s_plus_1_stable() {
    let report = routh_table(&[1.0, 1.0]).unwrap();
    assert_table_shape(&report.table, 1);
    assert_eq!(report.table.rows, vec![vec![1.0], vec![1.0]]);
    assert_eq!(report.sign_changes, 0);
    assert_eq!(report.stability, Stability::Stable);
    assert!(!report.used_epsilon);
    assert!(!report.used_aux_poly);
    assert!(is_hurwitz_stable(&[1.0, 1.0]).unwrap());
}

#[test]
fn degree_1_s_minus_1_unstable() {
    let report = routh_table(&[1.0, -1.0]).unwrap();
    assert_table_shape(&report.table, 1);
    assert_eq!(report.sign_changes, 1);
    assert_eq!(report.stability, Stability::Unstable { rhp_roots: 1 });
    assert!(!report.used_epsilon);
    assert!(!report.used_aux_poly);
    assert!(!is_hurwitz_stable(&[1.0, -1.0]).unwrap());
}

#[test]
fn degree_2_s2_plus_2s_plus_1_stable() {
    let report = routh_table(&[1.0, 2.0, 1.0]).unwrap();
    assert_table_shape(&report.table, 2);
    assert_eq!(
        report.table.rows,
        vec![vec![1.0, 1.0], vec![2.0], vec![1.0]]
    );
    assert_eq!(report.sign_changes, 0);
    assert_eq!(report.stability, Stability::Stable);
    assert!(!report.used_epsilon);
    assert!(!report.used_aux_poly);
    assert!(is_hurwitz_stable(&[1.0, 2.0, 1.0]).unwrap());
}

#[test]
fn degree_2_s2_plus_1_marginal_one_jw_pair() {
    let report = routh_table(&[1.0, 0.0, 1.0]).unwrap();
    assert_table_shape(&report.table, 2);
    assert_eq!(report.sign_changes, 0);
    assert_eq!(
        report.stability,
        Stability::MarginallyStable { jw_root_pairs: 1 }
    );
    assert!(!report.used_epsilon);
    assert!(report.used_aux_poly);
    assert!(!is_hurwitz_stable(&[1.0, 0.0, 1.0]).unwrap());
}

#[test]
fn degree_3_s3_s2_2s_8_unstable_two_rhp() {
    // s^3 + s^2 + 2s + 8 = (s + 2)(s^2 - s + 4) -> 2 RHP roots.
    let report = routh_table(&[1.0, 1.0, 2.0, 8.0]).unwrap();
    assert_table_shape(&report.table, 3);
    assert_eq!(
        report.table.rows,
        vec![vec![1.0, 2.0], vec![1.0, 8.0], vec![-6.0], vec![8.0]]
    );
    assert_eq!(report.sign_changes, 2);
    assert_eq!(report.stability, Stability::Unstable { rhp_roots: 2 });
    assert!(!report.used_epsilon);
    assert!(!report.used_aux_poly);
    assert!(!is_hurwitz_stable(&[1.0, 1.0, 2.0, 8.0]).unwrap());
}

#[test]
fn degree_3_s3_2s2_3s_1_stable() {
    // s^3 + 2s^2 + 3s + 1: Routh first col [1, 2, 2.5, 1] -> Stable.
    let report = routh_table(&[1.0, 2.0, 3.0, 1.0]).unwrap();
    assert_table_shape(&report.table, 3);
    assert_eq!(report.sign_changes, 0);
    assert_eq!(report.stability, Stability::Stable);
    assert!(!report.used_epsilon);
    assert!(!report.used_aux_poly);
    assert!((report.table.rows[2][0] - 2.5).abs() < 1e-12);
    assert!(is_hurwitz_stable(&[1.0, 2.0, 3.0, 1.0]).unwrap());
}

#[test]
fn textbook_epsilon_case_s5_2s4_2s3_4s2_11s_10() {
    // Textbook epsilon singularity: s^5 + 2s^4 + 2s^3 + 4s^2 + 11s + 10.
    // Row 2 is [0, 6] -> replaced by [ε, 6] with ε = 1e-9 * 11.
    // Yields 2 sign changes -> Unstable { rhp_roots: 2 }.
    let coeffs = [1.0, 2.0, 2.0, 4.0, 11.0, 10.0];
    let report = routh_table(&coeffs).unwrap();
    assert_table_shape(&report.table, 5);
    assert!(report.used_epsilon);
    assert!(!report.used_aux_poly);
    assert_eq!(report.sign_changes, 2);
    assert_eq!(report.stability, Stability::Unstable { rhp_roots: 2 });
    assert!((report.table.rows[2][0] - 1e-9 * 11.0).abs() < 1e-18);
    assert!(!is_hurwitz_stable(&coeffs).unwrap());
}

#[test]
fn auxiliary_case_s4_s3_3s2_s_2_marginal() {
    // (s^2 + 1)(s^2 + s + 2) = s^4 + s^3 + 3s^2 + s + 2.
    // Roots: ±j (1 pair on jω axis) and (-1 ± j√7)/2 (strictly LHP).
    let coeffs = [1.0, 1.0, 3.0, 1.0, 2.0];
    let report = routh_table(&coeffs).unwrap();
    assert_table_shape(&report.table, 4);
    assert!(!report.used_epsilon);
    assert!(report.used_aux_poly);
    assert_eq!(report.sign_changes, 0);
    assert_eq!(
        report.stability,
        Stability::MarginallyStable { jw_root_pairs: 1 }
    );
    assert!(!is_hurwitz_stable(&coeffs).unwrap());
}

#[test]
fn auxiliary_case_multiple_and_repeated_jw_pairs() {
    // (s^2 + 1)(s^2 + 4)(s + 1) = s^5 + s^4 + 5s^3 + 5s^2 + 4s + 4 -> 2 distinct jω pairs.
    let p_distinct = poly_from_roots(&[-1.0], &[(0.0, 1.0), (0.0, 2.0)]);
    let rep1 = routh_table(&p_distinct).unwrap();
    assert_table_shape(&rep1.table, 5);
    assert!(rep1.used_aux_poly);
    assert_eq!(rep1.sign_changes, 0);
    assert_eq!(
        rep1.stability,
        Stability::MarginallyStable { jw_root_pairs: 2 }
    );

    // (s^2 + 1)^2 = s^4 + 2s^2 + 1 -> 2 repeated jω pairs.
    let rep2 = routh_table(&[1.0, 0.0, 2.0, 0.0, 1.0]).unwrap();
    assert_table_shape(&rep2.table, 4);
    assert!(rep2.used_aux_poly);
    assert_eq!(rep2.sign_changes, 0);
    assert_eq!(
        rep2.stability,
        Stability::MarginallyStable { jw_root_pairs: 2 }
    );
}

#[test]
fn root_at_origin_cases() {
    // s -> Marginal (0 jω pairs).
    let r1 = routh_table(&[1.0, 0.0]).unwrap();
    assert_table_shape(&r1.table, 1);
    assert_eq!(r1.sign_changes, 0);
    assert_eq!(
        r1.stability,
        Stability::MarginallyStable { jw_root_pairs: 0 }
    );
    assert!(!is_hurwitz_stable(&[1.0, 0.0]).unwrap());

    // s(s + 1) = s^2 + s -> Marginal (0 jω pairs).
    let r2 = routh_table(&[1.0, 1.0, 0.0]).unwrap();
    assert_table_shape(&r2.table, 2);
    assert_eq!(r2.sign_changes, 0);
    assert_eq!(
        r2.stability,
        Stability::MarginallyStable { jw_root_pairs: 0 }
    );

    // s(s^2 + 2s + 3) = s^3 + 2s^2 + 3s -> Marginal (0 jω pairs).
    let r3 = routh_table(&[1.0, 2.0, 3.0, 0.0]).unwrap();
    assert_table_shape(&r3.table, 3);
    assert_eq!(r3.sign_changes, 0);
    assert_eq!(
        r3.stability,
        Stability::MarginallyStable { jw_root_pairs: 0 }
    );

    // s(s + 1)^2(s^2 + 4) -> root at origin AND 1 jω pair (±2j).
    let p_combo = poly_from_roots(&[0.0, -1.0, -1.0], &[(0.0, 2.0)]);
    let r4 = routh_table(&p_combo).unwrap();
    assert_table_shape(&r4.table, 5);
    assert_eq!(r4.sign_changes, 0);
    assert_eq!(
        r4.stability,
        Stability::MarginallyStable { jw_root_pairs: 1 }
    );

    // s(s - 1) = s^2 - s -> root at origin + 1 RHP root => Unstable(1).
    let r5 = routh_table(&[1.0, -1.0, 0.0]).unwrap();
    assert_eq!(r5.sign_changes, 1);
    assert_eq!(r5.stability, Stability::Unstable { rhp_roots: 1 });
}

#[test]
fn negative_leading_coefficient_normalisation() {
    let cases: &[&[f64]] = &[
        &[1.0, 1.0],
        &[1.0, -1.0],
        &[1.0, 0.0, 1.0],
        &[1.0, 2.0, 3.0, 1.0],
        &[1.0, 1.0, 2.0, 8.0],
        &[1.0, 1.0, 3.0, 1.0, 2.0],
        &[1.0, 2.0, 2.0, 4.0, 11.0, 10.0],
    ];
    for &pos in cases {
        let neg: Vec<f64> = pos.iter().map(|&c| -c).collect();
        let rep_pos: RouthReport = routh_table(pos).unwrap();
        let rep_neg: RouthReport = routh_table(&neg).unwrap();
        assert_eq!(
            rep_pos, rep_neg,
            "negated polynomial must yield identical report"
        );
        assert!(rep_neg.table.rows[0][0] > 0.0);
    }
}

#[test]
fn degree_0_constant_polynomial() {
    let r_pos = routh_table(&[7.5]).unwrap();
    assert_table_shape(&r_pos.table, 0);
    assert_eq!(r_pos.table.rows, vec![vec![7.5]]);
    assert_eq!(r_pos.sign_changes, 0);
    assert_eq!(r_pos.stability, Stability::Stable);
    assert!(!r_pos.used_epsilon);
    assert!(!r_pos.used_aux_poly);
    assert!(is_hurwitz_stable(&[7.5]).unwrap());

    let r_neg = routh_table(&[-3.25]).unwrap();
    assert_table_shape(&r_neg.table, 0);
    assert_eq!(r_neg.table.rows, vec![vec![3.25]]);
    assert_eq!(r_neg.stability, Stability::Stable);
    assert!(is_hurwitz_stable(&[-3.25]).unwrap());
}

#[test]
fn degree_1_and_2_closed_form_agreement_50_seeded_cases() {
    let mut rng = Rng::new(0x0000_2912_cafe_babe);

    // 50 seeded degree-1 cases.
    for _ in 0..50 {
        let mut a1 = rng.uniform(-10.0, 10.0);
        if a1.abs() < 0.05 {
            a1 = 1.0;
        }
        let a0 = rng.uniform(-10.0, 10.0);
        let expected_stable = a0 != 0.0 && a1.signum() == a0.signum();
        let actual_stable = is_hurwitz_stable(&[a1, a0]).unwrap();
        assert_eq!(
            actual_stable, expected_stable,
            "degree-1 mismatch for [{a1}, {a0}]"
        );
    }

    // 50 seeded degree-2 cases (mix of same-sign, mixed-sign, and zero middle/constant terms).
    for i in 0..50 {
        let mut a2 = rng.uniform(-10.0, 10.0);
        if a2.abs() < 0.05 {
            a2 = -2.0;
        }
        let a1 = if i % 10 == 0 {
            0.0
        } else {
            rng.uniform(-10.0, 10.0)
        };
        let a0 = if i % 11 == 0 {
            0.0
        } else {
            rng.uniform(-10.0, 10.0)
        };
        let expected_stable =
            a1 != 0.0 && a0 != 0.0 && a2.signum() == a1.signum() && a2.signum() == a0.signum();
        let actual_stable = is_hurwitz_stable(&[a2, a1, a0]).unwrap();
        assert_eq!(
            actual_stable, expected_stable,
            "degree-2 mismatch for [{a2}, {a1}, {a0}]"
        );
    }
}

#[test]
fn crosscheck_known_roots_all_lhp_stable() {
    let cases = [
        poly_from_roots(&[-1.0, -2.0, -3.0], &[]),
        poly_from_roots(&[-0.5, -4.0], &[(-1.0, 2.0), (-2.0, 5.0)]),
        poly_from_roots(&[], &[(-0.25, 3.0), (-1.5, 0.75), (-3.0, 4.0)]),
        poly_from_roots(&[-1.0, -1.0, -1.0, -1.0], &[]),
    ];
    for p in cases {
        let rep = routh_table(&p).unwrap();
        assert_table_shape(&rep.table, p.len() - 1);
        assert_eq!(rep.sign_changes, 0);
        assert_eq!(rep.stability, Stability::Stable);
        assert!(is_hurwitz_stable(&p).unwrap());
    }
}

#[test]
fn crosscheck_known_roots_exact_rhp_count() {
    // 1 RHP real root + 2 LHP complex roots.
    let p1 = poly_from_roots(&[1.5, -2.0], &[(-1.0, 3.0)]);
    let r1 = routh_table(&p1).unwrap();
    assert_eq!(r1.sign_changes, 1);
    assert_eq!(r1.stability, Stability::Unstable { rhp_roots: 1 });

    // 2 RHP complex roots + 2 LHP real roots.
    let p2 = poly_from_roots(&[-1.0, -3.0], &[(0.5, 2.0)]);
    let r2 = routh_table(&p2).unwrap();
    assert_eq!(r2.sign_changes, 2);
    assert_eq!(r2.stability, Stability::Unstable { rhp_roots: 2 });

    // 3 RHP roots (1 real + 1 complex pair) + 1 LHP real root.
    let p3 = poly_from_roots(&[2.0, -5.0], &[(1.0, 1.5)]);
    let r3 = routh_table(&p3).unwrap();
    assert_eq!(r3.sign_changes, 3);
    assert_eq!(r3.stability, Stability::Unstable { rhp_roots: 3 });

    // 4 RHP roots (2 real + 1 complex pair) + 2 LHP complex roots.
    let p4 = poly_from_roots(&[0.5, 3.0], &[(1.2, 2.5), (-2.0, 1.0)]);
    let r4 = routh_table(&p4).unwrap();
    assert_eq!(r4.sign_changes, 4);
    assert_eq!(r4.stability, Stability::Unstable { rhp_roots: 4 });
}

#[test]
fn crosscheck_known_roots_jw_pairs_and_mixed() {
    // 1 non-integer jω pair (±j√2.3) + 2 LHP real roots (-0.7, -1.3).
    let p_marg = poly_from_roots(&[-0.7, -1.3], &[(0.0, 2.3_f64.sqrt())]);
    let r_marg = routh_table(&p_marg).unwrap();
    assert!(r_marg.used_aux_poly);
    assert_eq!(r_marg.sign_changes, 0);
    assert_eq!(
        r_marg.stability,
        Stability::MarginallyStable { jw_root_pairs: 1 }
    );

    // 1 jω pair + 2 RHP complex roots -> still Unstable { rhp_roots: 2 }.
    let p_mix = poly_from_roots(&[], &[(0.0, 1.0), (1.0, 1.0)]);
    let r_mix = routh_table(&p_mix).unwrap();
    assert!(r_mix.used_aux_poly);
    assert_eq!(r_mix.sign_changes, 2);
    assert_eq!(r_mix.stability, Stability::Unstable { rhp_roots: 2 });
}

#[test]
fn singular_epsilon_row1_and_combined_aux_epsilon_cases() {
    // s^3 + 0*s^2 + 2s + 1: Row 1 is [0, 1] -> epsilon in row 1, 2 RHP roots.
    let r1 = routh_table(&[1.0, 0.0, 2.0, 1.0]).unwrap();
    assert!(r1.used_epsilon);
    assert!(!r1.used_aux_poly);
    assert_eq!(r1.sign_changes, 2);
    assert_eq!(r1.stability, Stability::Unstable { rhp_roots: 2 });

    // s^4 + 4 = (s^2 - 2s + 2)(s^2 + 2s + 2): aux poly + epsilon, 2 RHP roots.
    let r2 = routh_table(&[1.0, 0.0, 0.0, 0.0, 4.0]).unwrap();
    assert!(r2.used_aux_poly);
    assert!(r2.used_epsilon);
    assert_eq!(r2.sign_changes, 2);
    assert_eq!(r2.stability, Stability::Unstable { rhp_roots: 2 });

    // s^5 + 1: double consecutive epsilon rows, roots e^{i pi (2k+1)/5} -> 2 RHP roots.
    let r3 = routh_table(&[1.0, 0.0, 0.0, 0.0, 0.0, 1.0]).unwrap();
    assert!(r3.used_epsilon);
    assert_eq!(r3.sign_changes, 2);
    assert_eq!(r3.stability, Stability::Unstable { rhp_roots: 2 });

    // s^2 - 1: aux poly with symmetric real roots ±1 -> Unstable(1), not marginal.
    let r4 = routh_table(&[1.0, 0.0, -1.0]).unwrap();
    assert!(r4.used_aux_poly);
    assert_eq!(r4.sign_changes, 1);
    assert_eq!(r4.stability, Stability::Unstable { rhp_roots: 1 });
}

#[test]
fn critical_gain_integrator_third_order_exact() {
    // G(s) = 1 / (s(s + 1)(s + 2)) = 1 / (s^3 + 3s^2 + 2s).
    // Closed-loop: s^3 + 3s^2 + 2s + K = 0 => K_crit = 6, ω_crit = √2.
    let den = [1.0, 3.0, 2.0, 0.0];
    let (k_crit, omega_crit) = critical_gain(&den, &[1.0]).unwrap().unwrap();
    assert!(
        (k_crit - 6.0).abs() < 1e-8,
        "expected K_crit = 6.0, got {k_crit}"
    );
    assert!(
        (omega_crit - 2.0_f64.sqrt()).abs() < 1e-8,
        "expected ω_crit = √2, got {omega_crit}"
    );

    // Leading-zero-padded numerator must yield identical result.
    let (k_pad, w_pad) = critical_gain(&den, &[0.0, 0.0, 0.0, 1.0]).unwrap().unwrap();
    assert!((k_pad - 6.0).abs() < 1e-8);
    assert!((w_pad - 2.0_f64.sqrt()).abs() < 1e-8);
}

#[test]
fn critical_gain_additional_plants_and_numerator_zeros() {
    // 1 / (s + 1)^3: s^3 + 3s^2 + 3s + (1 + K) => K_crit = 8, ω_crit = √3.
    let (k1, w1) = critical_gain(&[1.0, 3.0, 3.0, 1.0], &[1.0])
        .unwrap()
        .unwrap();
    assert!((k1 - 8.0).abs() < 1e-8, "got {k1}");
    assert!((w1 - 3.0_f64.sqrt()).abs() < 1e-8, "got {w1}");

    // 1 / ((s+1)(s+2)(s+3)(s+4)): s^4 + 10s^3 + 35s^2 + 50s + (24 + K) => K_crit = 126, ω_crit = √5.
    let (k2, w2) = critical_gain(&[1.0, 10.0, 35.0, 50.0, 24.0], &[1.0])
        .unwrap()
        .unwrap();
    assert!((k2 - 126.0).abs() < 1e-7, "got {k2}");
    assert!((w2 - 5.0_f64.sqrt()).abs() < 1e-8, "got {w2}");

    // (s + 5) / (s^3 + 3s^2 + 2s): s^3 + 3s^2 + (2 + K)s + 5K => K_crit = 3, ω_crit = √5.
    let (k3, w3) = critical_gain(&[1.0, 3.0, 2.0, 0.0], &[1.0, 5.0])
        .unwrap()
        .unwrap();
    assert!((k3 - 3.0).abs() < 1e-8, "got {k3}");
    assert!((w3 - 5.0_f64.sqrt()).abs() < 1e-8, "got {w3}");
}

#[test]
fn critical_gain_none_for_stable_for_all_k() {
    // 1 / (s + 1): s + (1 + K) stable for all K >= 0.
    assert_eq!(critical_gain(&[1.0, 1.0], &[1.0]).unwrap(), None);

    // 1 / (s^2 + 2s + 1): s^2 + 2s + (1 + K) stable for all K >= 0.
    assert_eq!(critical_gain(&[1.0, 2.0, 1.0], &[1.0]).unwrap(), None);

    // 1 / (s(s + 1)): s^2 + s + K stable for all K > 0.
    assert_eq!(critical_gain(&[1.0, 1.0, 0.0], &[1.0]).unwrap(), None);
}

#[test]
fn critical_gain_real_origin_crossing() {
    // den = s + 1, num = -1 => s + (1 - K) crosses origin at K = 1, ω = 0.
    let (k_crit, omega_crit) = critical_gain(&[1.0, 1.0], &[-1.0]).unwrap().unwrap();
    assert!((k_crit - 1.0).abs() < 1e-8, "got {k_crit}");
    assert!(
        omega_crit.abs() < 1e-8,
        "expected ω_crit = 0, got {omega_crit}"
    );
}

#[test]
fn error_variants_all_covered() {
    // Empty
    assert_eq!(routh_table(&[]), Err(RouthError::Empty));
    assert_eq!(is_hurwitz_stable(&[]), Err(RouthError::Empty));
    assert_eq!(critical_gain(&[], &[1.0]), Err(RouthError::Empty));
    assert_eq!(critical_gain(&[1.0, 1.0], &[]), Err(RouthError::Empty));

    // NonFinite (NaN, +Inf, -Inf)
    assert_eq!(routh_table(&[f64::NAN, 1.0]), Err(RouthError::NonFinite));
    assert_eq!(
        routh_table(&[1.0, f64::INFINITY, 1.0]),
        Err(RouthError::NonFinite)
    );
    assert_eq!(
        routh_table(&[1.0, f64::NEG_INFINITY]),
        Err(RouthError::NonFinite)
    );
    assert_eq!(
        routh_table(&[0.0, f64::NAN]),
        Err(RouthError::NonFinite),
        "NonFinite must take precedence over LeadingZero"
    );
    assert_eq!(
        is_hurwitz_stable(&[1.0, f64::NAN]),
        Err(RouthError::NonFinite)
    );
    assert_eq!(
        critical_gain(&[1.0, f64::INFINITY], &[1.0]),
        Err(RouthError::NonFinite)
    );
    assert_eq!(
        critical_gain(&[1.0, 1.0], &[f64::NAN]),
        Err(RouthError::NonFinite)
    );

    // LeadingZero
    assert_eq!(routh_table(&[0.0, 1.0, 2.0]), Err(RouthError::LeadingZero));
    assert_eq!(is_hurwitz_stable(&[0.0, 1.0]), Err(RouthError::LeadingZero));
    assert_eq!(
        critical_gain(&[0.0, 1.0, 1.0], &[1.0]),
        Err(RouthError::LeadingZero)
    );

    // ZeroPolynomial
    assert_eq!(routh_table(&[0.0]), Err(RouthError::ZeroPolynomial));
    assert_eq!(
        routh_table(&[0.0, -0.0, 0.0]),
        Err(RouthError::ZeroPolynomial)
    );
    assert_eq!(
        is_hurwitz_stable(&[0.0, 0.0]),
        Err(RouthError::ZeroPolynomial)
    );
    assert_eq!(
        critical_gain(&[0.0, 0.0], &[1.0]),
        Err(RouthError::ZeroPolynomial)
    );

    // Verify Display + std::error::Error implementation on every variant.
    let all_errors = [
        RouthError::Empty,
        RouthError::NonFinite,
        RouthError::LeadingZero,
        RouthError::ZeroPolynomial,
    ];
    for err in all_errors {
        let msg = err.to_string();
        assert!(!msg.is_empty());
        let _: &dyn std::error::Error = &err;
    }
}

#[test]
fn critical_gain_wide_scales_and_fifth_order_verification() {
    let den = [1.0, 3.0, 2.0, 0.0];

    // Very small critical gain: K_crit = 6e-4, ω_crit = √2.
    let (k_small, w_small) = critical_gain(&den, &[1e4]).unwrap().unwrap();
    assert!((k_small - 6e-4).abs() < 1e-12, "got {k_small}");
    assert!((w_small - 2.0_f64.sqrt()).abs() < 1e-8, "got {w_small}");

    // Very large critical gain: K_crit = 6e6, ω_crit = √2.
    let (k_large, w_large) = critical_gain(&den, &[1e-6]).unwrap().unwrap();
    assert!((k_large - 6e6).abs() / 6e6 < 1e-8, "got {k_large}");
    assert!((w_large - 2.0_f64.sqrt()).abs() < 1e-8, "got {w_large}");

    // Numerator longer than denominator with leading zeros must still work.
    let (k_overpad, w_overpad) = critical_gain(&den, &[0.0, 0.0, 0.0, 0.0, 1.0])
        .unwrap()
        .unwrap();
    assert!((k_overpad - 6.0).abs() < 1e-8);
    assert!((w_overpad - 2.0_f64.sqrt()).abs() < 1e-8);

    // 5th-order plant: (s + 1)(s^2 + 2s + 2)(s^2 + 2s + 5) + K = 0.
    let den5 = poly_from_roots(&[-1.0], &[(-1.0, 1.0), (-1.0, 2.0)]);
    let (k5, w5) = critical_gain(&den5, &[1.0]).unwrap().unwrap();
    assert!(k5 > 0.0 && w5 > 0.0);

    // Verify stability strictly below and instability strictly above K_crit.
    let mut below = den5.clone();
    *below.last_mut().unwrap() += k5 * (1.0 - 1e-4);
    let mut above = den5.clone();
    *above.last_mut().unwrap() += k5 * (1.0 + 1e-4);
    assert!(is_hurwitz_stable(&below).unwrap());
    assert!(!is_hurwitz_stable(&above).unwrap());

    // Verify P(j * w5; k5) ≈ 0 directly.
    let mut at_crit = den5;
    *at_crit.last_mut().unwrap() += k5;
    let mut re = 0.0;
    let mut im = 0.0;
    for &c in &at_crit {
        let nr = -im * w5 + c;
        let ni = re * w5;
        re = nr;
        im = ni;
    }
    assert!(
        re.hypot(im) < 1e-5,
        "|P(j ω_crit; K_crit)| = {} should be near 0",
        re.hypot(im)
    );
}

#[test]
fn scaling_invariance_and_overflow_fails_closed() {
    let base = [1.0, 2.0, 3.0, 1.0];
    for scale in [1e-50, 1e-6, 1e6, 1e50] {
        let scaled: Vec<f64> = base.iter().map(|&c| c * scale).collect();
        let rep = routh_table(&scaled).unwrap();
        assert_eq!(rep.stability, Stability::Stable);
        assert_eq!(rep.sign_changes, 0);
    }

    // Overflow during Routh row computation must fail closed with NonFinite.
    assert_eq!(
        routh_table(&[1.0, 1e-300, 1e300, 1e300]),
        Err(RouthError::NonFinite)
    );
    // Overflow during closed-loop gain evaluation must fail closed with NonFinite.
    assert_eq!(
        critical_gain(&[1.0, 1.0], &[1e305]),
        Err(RouthError::NonFinite)
    );
}

#[test]
fn regression_epsilon_limit_ill_scaled_cubics() {
    // s^3 + s + 1e-12 = (s + δ)(s^2 - δs + 1) has 2 RHP roots at Re ≈ +δ/2.
    // A fixed ε = 1e-9 wrongly gave r2 = +0.999 and Stability::Stable.
    let c1 = [1.0, 0.0, 1.0, 1e-12];
    let r1 = routh_table(&c1).unwrap();
    assert_table_shape(&r1.table, 3);
    assert!(r1.used_epsilon);
    assert!(!r1.used_aux_poly);
    assert_eq!(r1.sign_changes, 2);
    assert_eq!(r1.stability, Stability::Unstable { rhp_roots: 2 });
    assert!(r1.table.rows[2][0] < 0.0);
    assert!(!is_hurwitz_stable(&c1).unwrap());

    // s^3 + 1e6 s + 1e-4 also has 2 RHP roots.
    let c2 = [1.0, 0.0, 1e6, 1e-4];
    let r2 = routh_table(&c2).unwrap();
    assert_table_shape(&r2.table, 3);
    assert!(r2.used_epsilon);
    assert!(!r2.used_aux_poly);
    assert_eq!(r2.sign_changes, 2);
    assert_eq!(r2.stability, Stability::Unstable { rhp_roots: 2 });
    assert!(r2.table.rows[2][0] < 0.0);
    assert!(!is_hurwitz_stable(&c2).unwrap());

    // Negated polynomial yields identical report.
    let neg_c1: Vec<f64> = c1.iter().map(|&v| -v).collect();
    assert_eq!(routh_table(&neg_c1).unwrap(), r1);

    // Scaling invariance across wide magnitudes.
    for scale in [1e-50, 1e-6, 1e6, 1e50] {
        let scaled: Vec<f64> = c1.iter().map(|&v| v * scale).collect();
        let rep = routh_table(&scaled).unwrap();
        assert_eq!(rep.stability, Stability::Unstable { rhp_roots: 2 });
        assert_eq!(rep.sign_changes, 2);
    }

    // critical_gain must not falsely bracket s^3 + s + K as stable near K = 1e-12.
    assert_eq!(critical_gain(&[1.0, 0.0, 1.0, 0.0], &[1.0]).unwrap(), None);
}

#[test]
fn regression_epsilon_limit_higher_order_and_extreme_ratios() {
    // s^4 + 2s^3 + 2s^2 + 4s + 1e-12: all coefficients strictly positive, but
    // Row 2 is [0, 1e-12] and true RHP root count is 2.
    let c_pos = [1.0, 2.0, 2.0, 4.0, 1e-12];
    let r_pos = routh_table(&c_pos).unwrap();
    assert_table_shape(&r_pos.table, 4);
    assert!(r_pos.used_epsilon);
    assert_eq!(r_pos.sign_changes, 2);
    assert_eq!(r_pos.stability, Stability::Unstable { rhp_roots: 2 });
    assert!(!is_hurwitz_stable(&c_pos).unwrap());

    // Extreme ratios below f64::EPSILON and down to 1e-300.
    for coeffs in [
        [1.0, 0.0, 1.0, 1e-20],
        [1.0, 0.0, -1.0, 1e-12],
        [1.0, 0.0, 1e10, 1e-300],
    ] {
        let rep = routh_table(&coeffs).unwrap();
        assert_table_shape(&rep.table, 3);
        assert!(rep.used_epsilon);
        assert_eq!(rep.sign_changes, 2);
        assert_eq!(rep.stability, Stability::Unstable { rhp_roots: 2 });
    }

    // s^3 + s - 1e-12 has 1 RHP real root and 2 LHP complex roots.
    let r_one = routh_table(&[1.0, 0.0, 1.0, -1e-12]).unwrap();
    assert!(r_one.used_epsilon);
    assert_eq!(r_one.sign_changes, 1);
    assert_eq!(r_one.stability, Stability::Unstable { rhp_roots: 1 });

    // s(s^3 + s + 1e-12): root at origin combined with ill-scaled epsilon row.
    let r_orig = routh_table(&[1.0, 0.0, 1.0, 1e-12, 0.0]).unwrap();
    assert!(r_orig.used_epsilon);
    assert_eq!(r_orig.sign_changes, 2);
    assert_eq!(r_orig.stability, Stability::Unstable { rhp_roots: 2 });

    // (s^2 + 1)(s^3 + 2s + 1) = s^5 + 3s^3 + s^2 + 2s + 1:
    // jω pair ±j combined with an earlier zero leading entry; true RHP roots = 2.
    let r_jw_eps = routh_table(&[1.0, 0.0, 3.0, 1.0, 2.0, 1.0]).unwrap();
    assert_table_shape(&r_jw_eps.table, 5);
    assert!(r_jw_eps.used_epsilon);
    assert_eq!(r_jw_eps.sign_changes, 2);
    assert_eq!(r_jw_eps.stability, Stability::Unstable { rhp_roots: 2 });

    // s^7 + 1: triple consecutive epsilon rows, roots e^{i pi (2k+1)/7} -> 4 RHP roots.
    let r_s7 = routh_table(&[1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0]).unwrap();
    assert_table_shape(&r_s7.table, 7);
    assert!(r_s7.used_epsilon);
    assert_eq!(r_s7.sign_changes, 4);
    assert_eq!(r_s7.stability, Stability::Unstable { rhp_roots: 4 });
}
