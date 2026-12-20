//! Integration tests for `matrix_lang::poly`.

use matrix_lang::poly::{
    Poly, PolyError, conv, deconv, polyder, polyfit, polyint, polyval, polyval_complex,
    polyval_slice, roots,
};

fn poly_from_real_roots(rs: &[f64]) -> Poly {
    let mut acc = Poly::constant(1.0).expect("constant 1");
    for &r in rs {
        let factor = Poly::new(vec![1.0, -r]).expect("linear factor");
        acc = conv(&acc, &factor).expect("conv factor");
    }
    acc
}

fn poly_add(a: &Poly, b: &Poly) -> Poly {
    let n = a.coeffs.len().max(b.coeffs.len());
    let mut out = vec![0.0_f64; n];
    let off_a = n - a.coeffs.len();
    let off_b = n - b.coeffs.len();
    for (i, &c) in a.coeffs.iter().enumerate() {
        out[off_a + i] += c;
    }
    for (i, &c) in b.coeffs.iter().enumerate() {
        out[off_b + i] += c;
    }
    Poly::new(out).expect("valid sum")
}

fn coeff_scale_at(p: &Poly, z: (f64, f64)) -> f64 {
    let r = z.0.hypot(z.1);
    let mut acc = 0.0_f64;
    let mut pow = 1.0_f64;
    for &c in p.coeffs.iter().rev() {
        acc += c.abs() * pow;
        pow *= r;
    }
    acc.max(1.0)
}

fn assert_poly_close(actual: &Poly, expected: &Poly, tol: f64) {
    assert_eq!(
        actual.coeffs.len(),
        expected.coeffs.len(),
        "degree mismatch: actual={:?}, expected={:?}",
        actual.coeffs,
        expected.coeffs
    );
    for (i, (&a, &e)) in actual.coeffs.iter().zip(&expected.coeffs).enumerate() {
        assert!(
            (a - e).abs() <= tol,
            "coeff[{i}] mismatch: actual={a}, expected={e}, diff={} > tol={tol}",
            (a - e).abs()
        );
    }
}

fn assert_roots_close(actual: &[(f64, f64)], expected: &[(f64, f64)], tol: f64) {
    assert_eq!(
        actual.len(),
        expected.len(),
        "root count mismatch: actual={actual:?}, expected={expected:?}"
    );
    for pair in actual.windows(2) {
        let ord = pair[0]
            .0
            .total_cmp(&pair[1].0)
            .then_with(|| pair[0].1.total_cmp(&pair[1].1));
        assert!(
            ord != std::cmp::Ordering::Greater,
            "actual roots not sorted by (re, im): {:?} before {:?}",
            pair[0],
            pair[1]
        );
    }
    let mut used = vec![false; actual.len()];
    for (i, &e) in expected.iter().enumerate() {
        let mut best_idx = None;
        let mut best_dist = f64::INFINITY;
        for (j, &a) in actual.iter().enumerate() {
            if !used[j] {
                let d = (a.0 - e.0).hypot(a.1 - e.1);
                if d < best_dist {
                    best_dist = d;
                    best_idx = Some(j);
                }
            }
        }
        let j = best_idx.expect("unmatched root exists");
        assert!(
            best_dist <= tol,
            "expected root[{i}]={e:?} nearest unmatched actual={:?} has dist={best_dist} > tol={tol}\nactual={actual:?}",
            actual[j]
        );
        used[j] = true;
    }
}

#[test]
fn new_trims_leading_zeros_and_normalizes_zero() {
    let p = Poly::new(vec![0.0, -0.0, 2.5, 0.0, -1.0]).expect("valid poly");
    assert_eq!(p.coeffs(), &[2.5, 0.0, -1.0]);
    assert_eq!(p.degree(), 2);
    assert!(!p.is_zero());

    let z = Poly::new(vec![0.0, -0.0, 0.0]).expect("zero poly");
    assert_eq!(z.coeffs(), &[0.0]);
    assert_eq!(z.degree(), 0);
    assert!(z.is_zero());
    assert!(z.coeffs[0].is_sign_positive());
}

#[test]
fn horner_hand_cases() {
    // p(x) = 2x^3 - 6x^2 + 2x - 1
    let p = Poly::new(vec![2.0, -6.0, 2.0, -1.0]).expect("cubic");
    assert!((polyval(&p, 3.0).expect("x=3") - 5.0).abs() < 1e-14);
    assert!((polyval(&p, 0.0).expect("x=0") - (-1.0)).abs() < 1e-14);
    assert!((polyval(&p, -2.0).expect("x=-2") - (-45.0)).abs() < 1e-14);
    assert!((p.eval(1.0).expect("x=1") - (-3.0)).abs() < 1e-14);

    let vals = polyval_slice(&p, &[-2.0, 0.0, 1.0, 3.0]).expect("slice eval");
    assert_eq!(vals, vec![-45.0, -1.0, -3.0, 5.0]);

    // Constant and zero polynomials
    let c = Poly::constant(7.25).expect("const");
    assert_eq!(polyval(&c, 42.0).expect("const eval"), 7.25);
    assert_eq!(polyval(&Poly::zero(), 99.0).expect("zero eval"), 0.0);

    // Complex evaluation: p(i) = 2(-i) - 6(-1) + 2i - 1 = 5 + 0i
    let (re, im) = polyval_complex(&p, (0.0, 1.0)).expect("complex eval");
    assert!((re - 5.0).abs() < 1e-14);
    assert!(im.abs() < 1e-14);
}

#[test]
fn polyder_and_polyint_hand_cases_and_roundtrip() {
    // p(x) = 4x^3 - 3x^2 + 2x - 5 -> p'(x) = 12x^2 - 6x + 2
    let p = Poly::new(vec![4.0, -3.0, 2.0, -5.0]).expect("poly");
    let dp = polyder(&p).expect("der");
    assert_poly_close(&dp, &Poly::new(vec![12.0, -6.0, 2.0]).unwrap(), 1e-14);

    // antiderivative of 12x^2 - 6x + 2 with C = -5 is 4x^3 - 3x^2 + 2x - 5
    let ip = polyint(&dp, -5.0).expect("int");
    assert_poly_close(&ip, &p, 1e-14);

    // Invariant: polyder(polyint(p, C)) == p across degrees and constants
    let cases = [
        Poly::zero(),
        Poly::constant(9.5).unwrap(),
        Poly::new(vec![-3.0, 4.0]).unwrap(),
        Poly::new(vec![1.5, -2.25, 0.0, 7.0, -11.0, 0.125]).unwrap(),
    ];
    for case in &cases {
        for &c in &[0.0, -4.25, 13.75] {
            let integrated = polyint(case, c).expect("polyint");
            let recovered = polyder(&integrated).expect("polyder");
            assert_poly_close(&recovered, case, 1e-13);
        }
    }

    // Derivative of constant is zero
    assert_eq!(
        polyder(&Poly::constant(42.0).unwrap()).unwrap(),
        Poly::zero()
    );
    assert_eq!(polyder(&Poly::zero()).unwrap(), Poly::zero());
}

#[test]
fn conv_hand_cases_and_identities() {
    // (x + 1)(x - 1) = x^2 - 1
    let a = Poly::new(vec![1.0, 1.0]).unwrap();
    let b = Poly::new(vec![1.0, -1.0]).unwrap();
    assert_poly_close(
        &conv(&a, &b).unwrap(),
        &Poly::new(vec![1.0, 0.0, -1.0]).unwrap(),
        1e-14,
    );

    // (2x^2 - 3x + 4)(x + 5) = 2x^3 + 7x^2 - 11x + 20
    let c = Poly::new(vec![2.0, -3.0, 4.0]).unwrap();
    let d = Poly::new(vec![1.0, 5.0]).unwrap();
    let prod = conv(&c, &d).unwrap();
    assert_poly_close(
        &prod,
        &Poly::new(vec![2.0, 7.0, -11.0, 20.0]).unwrap(),
        1e-14,
    );
    assert_poly_close(&conv(&d, &c).unwrap(), &prod, 1e-14);

    // Multiplication by zero gives zero
    assert_eq!(conv(&c, &Poly::zero()).unwrap(), Poly::zero());
    assert_eq!(conv(&Poly::zero(), &c).unwrap(), Poly::zero());
}

#[test]
fn deconv_conv_roundtrip_invariant() {
    let pairs = [
        (vec![1.0, -2.0, 3.0], vec![1.0, 4.0]),
        (vec![2.5, -0.5, 0.0, 7.0, -1.25], vec![3.0, -2.0, 5.0]),
        (vec![-4.0, 0.0, 0.0, 1.0], vec![0.5, -1.5, 2.0, -0.25]),
        (vec![6.0, -12.0, 18.0], vec![3.0]),
        (vec![0.0], vec![2.0, 1.0]),
    ];
    for (a_c, b_c) in pairs {
        let a = Poly::new(a_c).unwrap();
        let b = Poly::new(b_c).unwrap();
        let prod = conv(&a, &b).unwrap();
        let (q, r) = deconv(&prod, &b).unwrap();
        assert_poly_close(&q, &a, 1e-12);
        for &rc in &r.coeffs {
            assert!(
                rc.abs() <= 1e-12,
                "expected zero remainder, got {:?}",
                r.coeffs
            );
        }
    }
}

#[test]
fn deconv_with_nonzero_remainder() {
    // (x^3 + 2x^2 - x + 5) / (x^2 + 1) = (x + 2) rem (-2x + 3)
    let dividend = Poly::new(vec![1.0, 2.0, -1.0, 5.0]).unwrap();
    let divisor = Poly::new(vec![1.0, 0.0, 1.0]).unwrap();
    let (q, r) = deconv(&dividend, &divisor).unwrap();
    assert_poly_close(&q, &Poly::new(vec![1.0, 2.0]).unwrap(), 1e-12);
    assert_poly_close(&r, &Poly::new(vec![-2.0, 3.0]).unwrap(), 1e-12);

    let reconstructed = poly_add(&conv(&q, &divisor).unwrap(), &r);
    assert_poly_close(&reconstructed, &dividend, 1e-12);

    // Degree(dividend) < Degree(divisor) => quotient = 0, remainder = dividend
    let small = Poly::new(vec![3.0, -1.0]).unwrap();
    let (q2, r2) = deconv(&small, &divisor).unwrap();
    assert_eq!(q2, Poly::zero());
    assert_poly_close(&r2, &small, 1e-14);
}

#[test]
fn polyfit_exact_degree_n_data() {
    let cases: &[(&[f64], &[f64])] = &[
        (&[5.0], &[3.25]),
        (&[-2.0, 4.0], &[2.5, -1.5]),
        (&[-3.0, 0.0, 2.0], &[1.5, -4.0, 7.0]),
        (&[-2.0, -0.5, 1.0, 3.5], &[-0.5, 2.0, -3.0, 4.0]),
        (
            &[-3.0, -2.0, -1.0, 0.0, 1.0, 2.0, 3.0],
            &[0.25, -1.0, 2.5, -0.5, 3.0, -2.0],
        ),
    ];

    for &(xs, true_coeffs) in cases {
        let truth = Poly::from_slice(true_coeffs).unwrap();
        let ys = polyval_slice(&truth, xs).unwrap();
        let fitted = polyfit(xs, &ys, truth.degree()).expect("exact polyfit");
        assert_poly_close(&fitted, &truth, 1e-11);
    }
}

#[test]
fn polyfit_noisy_line_fit() {
    // True line: y = 2.5 x - 1.0, perturbed by deterministic zero-mean noise.
    let xs: Vec<f64> = (0..20).map(|i| i as f64 * 0.5).collect();
    let noise: Vec<f64> = (0_usize..20)
        .map(|i| if i.is_multiple_of(2) { 0.15 } else { -0.15 } * ((i % 5) as f64 - 2.0))
        .collect();
    let ys: Vec<f64> = xs
        .iter()
        .zip(&noise)
        .map(|(&x, &e)| 2.5 * x - 1.0 + e)
        .collect();

    let fitted = polyfit(&xs, &ys, 1).expect("noisy line fit");
    assert_eq!(fitted.degree(), 1);

    // Verify exact agreement with closed-form OLS slope & intercept.
    let n = xs.len() as f64;
    let mx = xs.iter().sum::<f64>() / n;
    let my = ys.iter().sum::<f64>() / n;
    let num: f64 = xs.iter().zip(&ys).map(|(&x, &y)| (x - mx) * (y - my)).sum();
    let den: f64 = xs.iter().map(|&x| (x - mx) * (x - mx)).sum();
    let ols_slope = num / den;
    let ols_intercept = my - ols_slope * mx;

    assert!((fitted.coeffs[0] - ols_slope).abs() < 1e-12);
    assert!((fitted.coeffs[1] - ols_intercept).abs() < 1e-12);
    assert!((fitted.coeffs[0] - 2.5).abs() < 0.05);
    assert!((fitted.coeffs[1] - (-1.0)).abs() < 0.25);
}

#[test]
fn polyfit_overdetermined_with_repeated_x_satisfies_normal_equations() {
    let xs = [0.0, 0.0, 1.0, 1.0, 2.0, 2.0, 3.0, 3.0];
    let ys = [1.0, 1.4, 2.8, 3.2, 7.1, 6.7, 13.2, 12.6];
    let fitted = polyfit(&xs, &ys, 2).expect("quadratic fit with duplicate x");
    let preds = polyval_slice(&fitted, &xs).unwrap();

    // Residual must be orthogonal to 1, x, x^2 (normal equations).
    for power in 0..=2 {
        let dot: f64 = xs
            .iter()
            .zip(&ys)
            .zip(&preds)
            .map(|((&x, &y), &p)| (y - p) * x.powi(power))
            .sum();
        assert!(
            dot.abs() < 1e-11,
            "residual not orthogonal to x^{power}: dot={dot}"
        );
    }
}

#[test]
fn polyfit_shifted_large_x_conditioning() {
    // Points tightly clustered around x = 10_000 challenge naive unscaled Vandermonde.
    let xs: Vec<f64> = (0..6).map(|i| 10_000.0 + i as f64).collect();
    // Evaluate a known quadratic around x0 = 10_000: q(t) = 2t^2 - 3t + 5 where t = x - 10_000
    let ys: Vec<f64> = (0..6)
        .map(|i| {
            let t = i as f64;
            2.0 * t * t - 3.0 * t + 5.0
        })
        .collect();

    let fitted = polyfit(&xs, &ys, 2).expect("shifted polyfit");
    for (&x, &y) in xs.iter().zip(&ys) {
        let pred = polyval(&fitted, x).unwrap();
        assert!(
            (pred - y).abs() < 1e-7,
            "shifted prediction mismatch at x={x}: pred={pred}, y={y}"
        );
    }
}

#[test]
fn polyfit_wilkinson_like_ill_conditioning() {
    // Fit degree-10 polynomial sampled on x = 1..=15 (ill-conditioned Vandermonde).
    let truth = poly_from_real_roots(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0]);
    let xs: Vec<f64> = (1..=15).map(|i| i as f64).collect();
    let ys = polyval_slice(&truth, &xs).unwrap();

    let fitted = polyfit(&xs, &ys, 10).expect("wilkinson-like polyfit");
    for (&x, &y) in xs.iter().zip(&ys) {
        let pred = polyval(&fitted, x).unwrap();
        let scale = coeff_scale_at(&truth, (x, 0.0));
        assert!(
            (pred - y).abs() <= 1e-10 * scale,
            "wilkinson fit residual too large at x={x}: diff={}, scale={scale}",
            (pred - y).abs()
        );
    }
    for (i, (&a, &e)) in fitted.coeffs.iter().zip(&truth.coeffs).enumerate() {
        let tol = 1e-6 * e.abs().max(1.0);
        assert!(
            (a - e).abs() <= tol,
            "wilkinson coeff[{i}] mismatch: actual={a}, expected={e}"
        );
    }
}

#[test]
fn roots_constant_and_zero_return_empty() {
    assert!(roots(&Poly::zero()).unwrap().is_empty());
    assert!(roots(&Poly::constant(5.0).unwrap()).unwrap().is_empty());
    assert!(roots(&Poly::constant(-1e-9).unwrap()).unwrap().is_empty());
}

#[test]
fn roots_linear_and_widely_separated_quadratic() {
    // 3x + 6 = 0 -> x = -2
    let lin = Poly::new(vec![3.0, 6.0]).unwrap();
    assert_roots_close(&roots(&lin).unwrap(), &[(-2.0, 0.0)], 1e-14);

    // (x - 1e6)(x - 1e-6) = x^2 - (1e6 + 1e-6)x + 1 = 0
    // Tests Citardauq cancellation avoidance for the tiny root.
    let quad = Poly::new(vec![1.0, -(1e6 + 1e-6), 1.0]).unwrap();
    let r = roots(&quad).unwrap();
    assert_eq!(r.len(), 2);
    assert!((r[0].0 - 1e-6).abs() <= 1e-15);
    assert_eq!(r[0].1, 0.0);
    assert!((r[1].0 - 1e6).abs() <= 1e-9);
    assert_eq!(r[1].1, 0.0);
}

#[test]
fn roots_complex_conjugate_pairs() {
    // x^2 + 1 = 0 -> +-i
    let p1 = Poly::new(vec![1.0, 0.0, 1.0]).unwrap();
    assert_roots_close(&roots(&p1).unwrap(), &[(0.0, -1.0), (0.0, 1.0)], 1e-14);

    // (x^2 + 4)(x^2 - 2x + 5) -> +-2i, 1 +- 2i
    let p2 = conv(
        &Poly::new(vec![1.0, 0.0, 4.0]).unwrap(),
        &Poly::new(vec![1.0, -2.0, 5.0]).unwrap(),
    )
    .unwrap();
    let r2 = roots(&p2).unwrap();
    assert_roots_close(
        &r2,
        &[(0.0, -2.0), (0.0, 2.0), (1.0, -2.0), (1.0, 2.0)],
        1e-12,
    );
    for &z in &r2 {
        let (re, im) = polyval_complex(&p2, z).unwrap();
        assert!(re.hypot(im) <= 1e-12 * coeff_scale_at(&p2, z));
    }
}

#[test]
fn roots_of_unity_cyclic_symmetry() {
    // x^3 - 1, x^4 + 1, x^6 - 1 test exceptional shifts breaking cyclic companion matrices.
    for &(deg, sign) in &[(3_usize, -1.0_f64), (4, 1.0), (6, -1.0), (8, 1.0)] {
        let mut c = vec![0.0_f64; deg + 1];
        c[0] = 1.0;
        c[deg] = sign;
        let p = Poly::new(c).unwrap();
        let rs = roots(&p).unwrap();
        assert_eq!(rs.len(), deg);

        let mut expected = Vec::with_capacity(deg);
        for k in 0..deg {
            let angle = if sign < 0.0 {
                std::f64::consts::TAU * (k as f64) / (deg as f64)
            } else {
                std::f64::consts::PI * (2 * k + 1) as f64 / (deg as f64)
            };
            expected.push((angle.cos(), angle.sin()));
        }
        assert_roots_close(&rs, &expected, 1e-12);
        for &z in &rs {
            let (re, im) = polyval_complex(&p, z).unwrap();
            assert!(re.hypot(im) <= 1e-12 * coeff_scale_at(&p, z));
        }
    }
}

#[test]
fn roots_trailing_zeros_exact() {
    // x^3 * (x - 2) * (x - 3) = x^5 - 5x^4 + 6x^3
    let p = Poly::new(vec![1.0, -5.0, 6.0, 0.0, 0.0, 0.0]).unwrap();
    let rs = roots(&p).unwrap();
    assert_eq!(rs.len(), 5);
    assert_eq!(rs[0], (0.0, 0.0));
    assert_eq!(rs[1], (0.0, 0.0));
    assert_eq!(rs[2], (0.0, 0.0));
    assert!((rs[3].0 - 2.0).abs() < 1e-13 && rs[3].1 == 0.0);
    assert!((rs[4].0 - 3.0).abs() < 1e-13 && rs[4].1 == 0.0);
}

#[test]
fn roots_repeated_real_and_complex_within_tolerance() {
    // Triple real root: (x - 2)^3 = x^3 - 6x^2 + 12x - 8
    // Perturbation sensitivity of a multiplicity-3 root in f64 is O(eps^(1/3)) ~ 6e-6.
    let p3 = poly_from_real_roots(&[2.0, 2.0, 2.0]);
    let r3 = roots(&p3).unwrap();
    assert_roots_close(&r3, &[(2.0, 0.0), (2.0, 0.0), (2.0, 0.0)], 1e-4);
    for &z in &r3 {
        let (re, im) = polyval_complex(&p3, z).unwrap();
        assert!(re.hypot(im) <= 1e-11 * coeff_scale_at(&p3, z));
    }

    // Quadruple real root: (x + 1)^4 (sensitivity O(eps^(1/4)) ~ 1e-4)
    let p4 = poly_from_real_roots(&[-1.0, -1.0, -1.0, -1.0]);
    let r4 = roots(&p4).unwrap();
    assert_roots_close(
        &r4,
        &[(-1.0, 0.0), (-1.0, 0.0), (-1.0, 0.0), (-1.0, 0.0)],
        5e-3,
    );
    for &z in &r4 {
        let (re, im) = polyval_complex(&p4, z).unwrap();
        assert!(re.hypot(im) <= 1e-11 * coeff_scale_at(&p4, z));
    }

    // Double complex conjugate root: (x^2 + 1)^2 = x^4 + 2x^2 + 1 (sensitivity O(eps^(1/2)) ~ 1.5e-8)
    let pc = conv(
        &Poly::new(vec![1.0, 0.0, 1.0]).unwrap(),
        &Poly::new(vec![1.0, 0.0, 1.0]).unwrap(),
    )
    .unwrap();
    let rc = roots(&pc).unwrap();
    assert_roots_close(
        &rc,
        &[(0.0, -1.0), (0.0, -1.0), (0.0, 1.0), (0.0, 1.0)],
        1e-6,
    );
    for &z in &rc {
        let (re, im) = polyval_complex(&pc, z).unwrap();
        assert!(re.hypot(im) <= 1e-11 * coeff_scale_at(&pc, z));
    }
}

#[test]
fn roots_wilkinson_polynomial_degree_10() {
    let expected_real: Vec<f64> = (1..=10).map(|k| k as f64).collect();
    let wilk = poly_from_real_roots(&expected_real);
    let rs = roots(&wilk).unwrap();
    let expected: Vec<(f64, f64)> = expected_real.into_iter().map(|r| (r, 0.0)).collect();
    assert_roots_close(&rs, &expected, 1e-7);

    for &z in &rs {
        let (re, im) = polyval_complex(&wilk, z).unwrap();
        assert!(
            re.hypot(im) <= 1e-10 * coeff_scale_at(&wilk, z),
            "wilkinson root residual too high at {z:?}"
        );
    }
}

#[test]
fn roots_extreme_coefficient_scaling() {
    // 1e-12 * x^3 - 1e12 = 0 => x^3 = 1e24 => roots of magnitude 1e8
    let large = Poly::new(vec![1e-12, 0.0, 0.0, -1e12]).unwrap();
    let rl = roots(&large).unwrap();
    assert_eq!(rl.len(), 3);
    for &z in &rl {
        let mag = z.0.hypot(z.1);
        assert!((mag - 1e8).abs() <= 1e-4, "expected |z| = 1e8, got {mag}");
        let (re, im) = polyval_complex(&large, z).unwrap();
        assert!(re.hypot(im) <= 1e-11 * coeff_scale_at(&large, z));
    }

    // 1e12 * x^3 - 1e-12 = 0 => x^3 = 1e-24 => roots of magnitude 1e-8
    let small = Poly::new(vec![1e12, 0.0, 0.0, -1e-12]).unwrap();
    let rs = roots(&small).unwrap();
    assert_eq!(rs.len(), 3);
    for &z in &rs {
        let mag = z.0.hypot(z.1);
        assert!(
            (mag - 1e-8).abs() <= 1e-20,
            "expected |z| = 1e-8, got {mag}"
        );
        let (re, im) = polyval_complex(&small, z).unwrap();
        assert!(re.hypot(im) <= 1e-11 * coeff_scale_at(&small, z));
    }
}

#[test]
fn roots_polyval_invariant_relative_to_coeff_scale() {
    let polys = [
        vec![1.0, -6.0, 11.0, -6.0],
        vec![2.0, -3.0, 5.0, -7.0, 11.0],
        vec![-0.1, 1.2, -3.4, 5.6, -7.8, 9.0],
        vec![1e4, -2e4, 3e4, -1e4, 5e3, -2e3, 1e3],
        vec![1.0, 0.0, -10.0, 0.0, 24.0, 0.0, -5.0, 2.0],
    ];
    for coeffs in polys {
        let p = Poly::new(coeffs).unwrap();
        let rs = roots(&p).unwrap();
        assert_eq!(rs.len(), p.degree());
        for &z in &rs {
            let (re, im) = polyval_complex(&p, z).unwrap();
            let err = re.hypot(im);
            let scale = coeff_scale_at(&p, z);
            assert!(
                err <= 1e-10 * scale,
                "polyval({z:?}) = ({re}, {im}), |err|={err} > 1e-10 * {scale}"
            );
        }
    }
}

#[test]
fn roots_deterministic_ordering() {
    // Mix of negative real, complex conjugate pair, zero, and positive real roots.
    // (x + 3) * x * (x - 2) * (x^2 - 2x + 5)
    let p1 = poly_from_real_roots(&[-3.0, 0.0, 2.0]);
    let p2 = Poly::new(vec![1.0, -2.0, 5.0]).unwrap();
    let p = conv(&p1, &p2).unwrap();

    let r_first = roots(&p).unwrap();
    for _ in 0..5 {
        let r_again = roots(&p).unwrap();
        assert_eq!(r_first, r_again, "roots must be bit-for-bit deterministic");
    }

    // Verify strict lexicographical order: re ascending, then im ascending.
    for pair in r_first.windows(2) {
        let ord = pair[0]
            .0
            .total_cmp(&pair[1].0)
            .then_with(|| pair[0].1.total_cmp(&pair[1].1));
        assert!(
            ord != std::cmp::Ordering::Greater,
            "roots not sorted: {:?} came before {:?}",
            pair[0],
            pair[1]
        );
    }

    // Verify expected order: -3, 0, 1-2i, 1+2i, 2
    assert_roots_close(
        &r_first,
        &[(-3.0, 0.0), (0.0, 0.0), (1.0, -2.0), (1.0, 2.0), (2.0, 0.0)],
        1e-12,
    );
    assert!(r_first[2].1 < 0.0 && r_first[3].1 > 0.0);
}

#[test]
fn rejects_empty_and_non_finite_coefficients() {
    assert_eq!(Poly::new(vec![]), Err(PolyError::EmptyCoefficients));
    assert_eq!(Poly::from_slice(&[]), Err(PolyError::EmptyCoefficients));
    assert_eq!(
        Poly::new(vec![1.0, f64::NAN]),
        Err(PolyError::NonFiniteValue)
    );
    assert_eq!(
        Poly::new(vec![f64::INFINITY, 1.0]),
        Err(PolyError::NonFiniteValue)
    );
    assert_eq!(
        Poly::new(vec![1.0, f64::NEG_INFINITY]),
        Err(PolyError::NonFiniteValue)
    );
    assert_eq!(Poly::constant(f64::NAN), Err(PolyError::NonFiniteValue));

    // Directly constructed invalid Poly structs must also fail closed without panicking.
    let raw_empty = Poly { coeffs: vec![] };
    let raw_nan = Poly {
        coeffs: vec![1.0, f64::NAN],
    };
    let good = Poly::new(vec![1.0, 2.0]).unwrap();

    assert_eq!(polyval(&raw_empty, 1.0), Err(PolyError::EmptyCoefficients));
    assert_eq!(polyder(&raw_empty), Err(PolyError::EmptyCoefficients));
    assert_eq!(polyint(&raw_empty, 0.0), Err(PolyError::EmptyCoefficients));
    assert_eq!(conv(&raw_empty, &good), Err(PolyError::EmptyCoefficients));
    assert_eq!(deconv(&raw_empty, &good), Err(PolyError::EmptyCoefficients));
    assert_eq!(roots(&raw_empty), Err(PolyError::EmptyCoefficients));

    assert_eq!(polyval(&raw_nan, 1.0), Err(PolyError::NonFiniteValue));
    assert_eq!(polyder(&raw_nan), Err(PolyError::NonFiniteValue));
    assert_eq!(polyint(&raw_nan, 0.0), Err(PolyError::NonFiniteValue));
    assert_eq!(conv(&good, &raw_nan), Err(PolyError::NonFiniteValue));
    assert_eq!(deconv(&good, &raw_nan), Err(PolyError::NonFiniteValue));
    assert_eq!(roots(&raw_nan), Err(PolyError::NonFiniteValue));
}

#[test]
fn rejects_non_finite_eval_and_integration_inputs() {
    let p = Poly::new(vec![1.0, -2.0, 3.0]).unwrap();
    assert_eq!(polyval(&p, f64::NAN), Err(PolyError::NonFiniteValue));
    assert_eq!(polyval(&p, f64::INFINITY), Err(PolyError::NonFiniteValue));
    assert_eq!(
        polyval_complex(&p, (1.0, f64::NAN)),
        Err(PolyError::NonFiniteValue)
    );
    assert_eq!(
        polyval_complex(&p, (f64::NEG_INFINITY, 0.0)),
        Err(PolyError::NonFiniteValue)
    );
    assert_eq!(
        polyval_slice(&p, &[1.0, f64::NAN]),
        Err(PolyError::NonFiniteValue)
    );
    assert_eq!(polyint(&p, f64::NAN), Err(PolyError::NonFiniteValue));
    assert_eq!(polyint(&p, f64::INFINITY), Err(PolyError::NonFiniteValue));
}

#[test]
fn rejects_deconv_by_zero_polynomial() {
    let p = Poly::new(vec![1.0, 2.0, 3.0]).unwrap();
    assert_eq!(deconv(&p, &Poly::zero()), Err(PolyError::DivisionByZero));
    assert_eq!(
        deconv(&Poly::zero(), &Poly::zero()),
        Err(PolyError::DivisionByZero)
    );
    let raw_zeros = Poly {
        coeffs: vec![0.0, 0.0, 0.0],
    };
    assert_eq!(deconv(&p, &raw_zeros), Err(PolyError::DivisionByZero));
}

#[test]
fn rejects_polyfit_invalid_inputs() {
    // Length mismatch
    assert_eq!(
        polyfit(&[1.0, 2.0], &[1.0], 0),
        Err(PolyError::LengthMismatch { x_len: 2, y_len: 1 })
    );

    // Empty data
    assert_eq!(
        polyfit(&[], &[], 0),
        Err(PolyError::InsufficientDistinctPoints {
            degree: 0,
            distinct: 0
        })
    );

    // Non-finite x or y
    assert_eq!(
        polyfit(&[1.0, f64::NAN, 3.0], &[1.0, 2.0, 3.0], 1),
        Err(PolyError::NonFiniteValue)
    );
    assert_eq!(
        polyfit(&[1.0, 2.0, 3.0], &[1.0, f64::INFINITY, 3.0], 1),
        Err(PolyError::NonFiniteValue)
    );

    // Duplicate-only x rejected for both n = 0 and n >= 1
    assert_eq!(
        polyfit(&[2.0, 2.0, 2.0], &[1.0, 2.0, 3.0], 0),
        Err(PolyError::DuplicateOnlyX)
    );
    assert_eq!(
        polyfit(&[2.0, 2.0, 2.0], &[1.0, 2.0, 3.0], 1),
        Err(PolyError::DuplicateOnlyX)
    );
    assert_eq!(
        polyfit(&[-0.0, 0.0], &[1.0, 2.0], 0),
        Err(PolyError::DuplicateOnlyX)
    );

    // n >= distinct x (including partial duplicates)
    assert_eq!(
        polyfit(&[1.0, 2.0, 2.0], &[1.0, 2.0, 3.0], 2),
        Err(PolyError::InsufficientDistinctPoints {
            degree: 2,
            distinct: 2
        })
    );
    assert_eq!(
        polyfit(&[1.0, 2.0, 3.0], &[1.0, 4.0, 9.0], 3),
        Err(PolyError::InsufficientDistinctPoints {
            degree: 3,
            distinct: 3
        })
    );
}

#[test]
fn polyfit_and_roots_end_to_end_roundtrip() {
    // Construct polynomial with known roots [-2.5, -0.5, 1.0, 3.5], sample it,
    // recover via polyfit, and recover roots via roots().
    let expected_roots = [-2.5, -0.5, 1.0, 3.5];
    let truth = poly_from_real_roots(&expected_roots);
    let xs: Vec<f64> = (-6..=8).map(|i| i as f64 * 0.5).collect();
    let ys = polyval_slice(&truth, &xs).unwrap();

    let fitted = polyfit(&xs, &ys, 4).expect("degree-4 fit");
    assert_poly_close(&fitted, &truth, 1e-11);

    let recovered = fitted.roots().expect("roots of fitted poly");
    let expected: Vec<(f64, f64)> = expected_roots.into_iter().map(|r| (r, 0.0)).collect();
    assert_roots_close(&recovered, &expected, 1e-11);
}
