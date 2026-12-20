//! Tests for the closed-form radiation view factors in
//! `multiphysics::view_factor`.

use multiphysics::view_factor::{
    ViewFactorError, coaxial_parallel_disks, concentric_spheres_inner_to_outer,
    differential_to_parallel_disk, enclosure_check, parallel_rectangles,
    perpendicular_rectangles_common_edge, reciprocity,
};
use std::f64::consts::PI;

const CUBE_OPPOSITE: f64 = 0.199_825;
const CUBE_ADJACENT: f64 = 0.200_044;

fn assert_close(actual: f64, expected: f64, tol: f64) {
    assert!(
        (actual - expected).abs() <= tol,
        "expected {expected} ± {tol}, got {actual} (diff {})",
        (actual - expected).abs()
    );
}

/// Midpoint double-area quadrature of
/// `F12 = 1/A1 ∫∫ cosθ1 cosθ2 / (π s²) dA2 dA1` for two aligned parallel
/// rectangles `a × b` at separation `c`. `n` cells per unit length.
fn quad_parallel(a: f64, b: f64, c: f64, n: usize) -> f64 {
    let na = (a * n as f64).round() as usize;
    let nb = (b * n as f64).round() as usize;
    let da = a / na as f64;
    let db = b / nb as f64;
    let mut total = 0.0;
    for i1 in 0..na {
        let x1 = (i1 as f64 + 0.5) * da;
        for j1 in 0..nb {
            let y1 = (j1 as f64 + 0.5) * db;
            for i2 in 0..na {
                let dx = (i2 as f64 + 0.5) * da - x1;
                for j2 in 0..nb {
                    let dy = (j2 as f64 + 0.5) * db - y1;
                    let s2 = dx * dx + dy * dy + c * c;
                    total += c * c / (PI * s2 * s2);
                }
            }
        }
    }
    let cell = da * db;
    total * cell * cell / (a * b)
}

/// Midpoint double-area quadrature for rectangle 1 (`l × w`, plane z = 0) to
/// rectangle 2 (`l × h`, plane y = 0) sharing the edge along x.
fn quad_perpendicular(l: f64, w: f64, h: f64, n: usize) -> f64 {
    let nl = (l * n as f64).round() as usize;
    let nw = (w * n as f64).round() as usize;
    let nh = (h * n as f64).round() as usize;
    let dl = l / nl as f64;
    let dw = w / nw as f64;
    let dh = h / nh as f64;
    let mut total = 0.0;
    for i1 in 0..nl {
        let x1 = (i1 as f64 + 0.5) * dl;
        for j1 in 0..nw {
            let y1 = (j1 as f64 + 0.5) * dw;
            for i2 in 0..nl {
                let dx = (i2 as f64 + 0.5) * dl - x1;
                for k2 in 0..nh {
                    let z2 = (k2 as f64 + 0.5) * dh;
                    let s2 = dx * dx + y1 * y1 + z2 * z2;
                    // cosθ1 = z2/s (normal +z), cosθ2 = y1/s (normal +y).
                    total += y1 * z2 / (PI * s2 * s2);
                }
            }
        }
    }
    total * (dl * dw) * (dl * dh) / (l * w)
}

#[test]
fn unit_cube_opposite_faces() {
    assert_close(
        parallel_rectangles(1.0, 1.0, 1.0).unwrap(),
        CUBE_OPPOSITE,
        1e-5,
    );
}

#[test]
fn unit_cube_adjacent_faces() {
    assert_close(
        perpendicular_rectangles_common_edge(1.0, 1.0, 1.0).unwrap(),
        CUBE_ADJACENT,
        1e-5,
    );
}

#[test]
fn unit_cube_summation_rule() {
    let opposite = parallel_rectangles(1.0, 1.0, 1.0).unwrap();
    let adjacent = perpendicular_rectangles_common_edge(1.0, 1.0, 1.0).unwrap();
    let sum = 4.0 * adjacent + opposite;
    assert_close(sum, 1.0, 1e-4);
    let row = [0.0, opposite, adjacent, adjacent, adjacent, adjacent];
    enclosure_check(&row, 1e-4).unwrap();
}

#[test]
fn equal_coaxial_disks_unit_separation() {
    // Exact value (3 − √5)/2.
    let f = coaxial_parallel_disks(1.0, 1.0, 1.0).unwrap();
    assert_close(f, 0.381_966, 1e-6);
    assert_close(f, (3.0 - 5.0_f64.sqrt()) / 2.0, 1e-14);
}

#[test]
fn coaxial_disks_tend_to_one_as_gap_closes() {
    for &(r1, r2) in &[(1.0, 1.0), (1.0, 2.0), (0.5, 3.0)] {
        let mut previous = 0.0;
        for &h in &[1e-1, 1e-2, 1e-3, 1e-4, 1e-6] {
            let f = coaxial_parallel_disks(r1, r2, h).unwrap();
            assert!(f >= previous, "F must grow as h shrinks");
            previous = f;
        }
        assert!(previous > 1.0 - 1e-5, "r1={r1} r2={r2}: F={previous}");
        assert!(previous <= 1.0);
    }
}

#[test]
fn coaxial_disks_far_field() {
    // For h ≫ r1, r2: F12 ≈ r2²/h², with relative error O((r1² + r2²)/h²).
    for &h in &[1e2, 1e3, 1e5] {
        let f = coaxial_parallel_disks(1.0, 2.0, h).unwrap();
        let approx = 4.0 / (h * h);
        assert!(f > 0.0);
        assert_close(f / approx, 1.0, 10.0 / (h * h));
    }
}

#[test]
fn coaxial_disks_reciprocity() {
    let (r1, r2, h) = (0.7, 1.9, 1.3);
    let f12 = coaxial_parallel_disks(r1, r2, h).unwrap();
    let f21 = coaxial_parallel_disks(r2, r1, h).unwrap();
    assert_close(r1 * r1 * f12, r2 * r2 * f21, 1e-14);
}

#[test]
fn differential_disk_formula() {
    assert_close(differential_to_parallel_disk(1.0, 1.0).unwrap(), 0.5, 1e-15);
    assert_close(
        differential_to_parallel_disk(3.0, 4.0).unwrap(),
        9.0 / 25.0,
        1e-15,
    );
    // Large coaxial disk 2 seen from a tiny disk 1 matches the differential form.
    let disk = coaxial_parallel_disks(1e-4, 3.0, 4.0).unwrap();
    assert_close(disk, 9.0 / 25.0, 1e-8);
    // Huge lengths do not overflow.
    assert_close(
        differential_to_parallel_disk(1e300, 1e300).unwrap(),
        0.5,
        1e-15,
    );
}

#[test]
fn concentric_spheres_is_one() {
    assert!((concentric_spheres_inner_to_outer() - 1.0).abs() < f64::EPSILON);
}

#[test]
fn reciprocity_round_trip() {
    let a1 = 6.0; // 2 × 3
    let a2 = 6.0;
    let f12 = perpendicular_rectangles_common_edge(2.0, 3.0, 1.5).unwrap();
    let f21_closed = perpendicular_rectangles_common_edge(2.0, 1.5, 3.0).unwrap();
    let a2_actual = 2.0 * 1.5;
    let f21 = reciprocity(a1, f12, a2_actual).unwrap();
    assert_close(f21, f21_closed, 1e-12);
    let back = reciprocity(a2_actual, f21, a1).unwrap();
    assert_close(back, f12, 1e-14);
    // Equal areas give equal factors.
    assert_close(reciprocity(a1, 0.3, a2).unwrap(), 0.3, 1e-15);
    assert_eq!(reciprocity(a1, 0.0, a2).unwrap(), 0.0);
}

#[test]
fn reciprocity_rejects_invalid() {
    assert!(matches!(
        reciprocity(f64::NAN, 0.2, 1.0),
        Err(ViewFactorError::NonFinite("a1"))
    ));
    assert!(matches!(
        reciprocity(1.0, f64::INFINITY, 1.0),
        Err(ViewFactorError::NonFinite("f12"))
    ));
    assert!(matches!(
        reciprocity(1.0, 0.2, 0.0),
        Err(ViewFactorError::NonPositive("a2"))
    ));
    assert!(matches!(
        reciprocity(-1.0, 0.2, 1.0),
        Err(ViewFactorError::NonPositive("a1"))
    ));
    assert!(matches!(
        reciprocity(1.0, -0.1, 1.0),
        Err(ViewFactorError::OutOfRange { .. })
    ));
    assert!(matches!(
        reciprocity(1.0, 1.5, 1.0),
        Err(ViewFactorError::OutOfRange { .. })
    ));
    // A physically impossible result (F21 > 1) is rejected, not clamped.
    assert!(matches!(
        reciprocity(10.0, 0.5, 1.0),
        Err(ViewFactorError::OutOfRange { value }) if (value - 5.0).abs() < 1e-12
    ));
}

#[test]
fn parallel_rectangles_quadrature_cross_check() {
    let closed = parallel_rectangles(2.0, 3.0, 1.0).unwrap();
    let quad = quad_parallel(2.0, 3.0, 1.0, 8);
    assert_close(closed, quad, 1e-3);
}

#[test]
fn perpendicular_rectangles_quadrature_cross_check() {
    // The integrand is singular along the shared edge, so plain midpoint
    // converges only at O(1/n). One Richardson step, 2 Q(2n) − Q(n), removes
    // the leading error term.
    let richardson = |l: f64, w: f64, h: f64, n: usize| {
        2.0 * quad_perpendicular(l, w, h, 2 * n) - quad_perpendicular(l, w, h, n)
    };
    let closed = perpendicular_rectangles_common_edge(1.0, 1.0, 1.0).unwrap();
    // Plain midpoint alone is first-order and still visibly off.
    assert!(quad_perpendicular(1.0, 1.0, 1.0, 24) - closed > 1e-3);
    assert_close(closed, richardson(1.0, 1.0, 1.0, 24), 1e-4);
    let closed = perpendicular_rectangles_common_edge(2.0, 1.0, 1.5).unwrap();
    assert_close(closed, richardson(2.0, 1.0, 1.5, 12), 1e-3);
}

#[test]
fn parallel_rectangles_decrease_with_separation() {
    let mut previous = 1.0;
    for i in 0..60 {
        let c = 0.05 * 1.25_f64.powi(i);
        let f = parallel_rectangles(2.0, 3.0, c).unwrap();
        assert!(f < previous, "c={c}: F={f} not below {previous}");
        assert!(f > 0.0);
        previous = f;
    }
    // Far field: F → a b / (π c²) → 0.
    let c = 1e3;
    let f = parallel_rectangles(2.0, 3.0, c).unwrap();
    assert_close(f / (6.0 / (PI * c * c)), 1.0, 1e-4);
    assert!(parallel_rectangles(1.0, 1.0, 1e6).unwrap() < 1e-12);
}

#[test]
fn parallel_rectangles_near_field_tends_to_one() {
    let f = parallel_rectangles(1.0, 1.0, 1e-6).unwrap();
    assert!(f > 1.0 - 1e-5 && f <= 1.0, "F={f}");
}

/// Relative closeness, for factors spanning many orders of magnitude.
fn assert_rel(actual: f64, expected: f64, rel: f64) {
    assert!(
        actual.is_finite() && (actual - expected).abs() <= rel * expected.abs(),
        "expected {expected} (rel ± {rel}), got {actual}"
    );
}

// Reference values below were computed from the textbook closed forms with
// 400-digit arithmetic (mpmath).

#[test]
fn parallel_rectangles_far_field_keeps_precision() {
    // HR-G2703: the textbook form cancelled to 5%, 393% and 100% (zero)
    // error here, and gave a negative factor for (1.3, 1, 1e12).
    for &(a, b, c, exact) in &[
        (1.0, 1.0, 1e7, 3.1830988618378856e-15),
        (1.0, 1.0, 1e8, 3.183098861837907e-17),
        (1.0, 1.0, 1e9, 3.1830988618379065e-19),
        (1.0, 2.0, 1e9, 6.366197723675813e-19),
        (1.3, 1.0, 1e12, 4.138028520389279e-25),
        (1e-3, 1e-3, 1.0, 3.183096739773803e-07),
    ] {
        assert_rel(parallel_rectangles(a, b, c).unwrap(), exact, 1e-13);
        assert_rel(parallel_rectangles(b, a, c).unwrap(), exact, 1e-13);
    }
}

#[test]
fn parallel_rectangles_slender_keeps_precision() {
    // HR-G2703: (1e-8, 1, 1) and (1e-9, 1, 1) used to return exactly 0.
    // Cases on both sides of the slender-limit switch at side/c = 1e-8.
    for &(a, b, c, exact) in &[
        (1e-8, 1.0, 1.0, 2.5e-9),
        (1e-9, 1.0, 1.0, 2.5e-10),
        (2e-8, 1.0, 1.0, 4.999999999999999e-09),
        (1e-6, 3.0, 1.0, 3.975836176503259e-07),
        (1e-12, 1e6, 1.0, 4.999996816901138e-13),
    ] {
        assert_rel(parallel_rectangles(a, b, c).unwrap(), exact, 1e-13);
        assert_rel(parallel_rectangles(b, a, c).unwrap(), exact, 1e-13);
    }
}

#[test]
fn parallel_rectangles_huge_sides() {
    // X²Y² would overflow if formed directly.
    assert_rel(parallel_rectangles(1e100, 1e100, 1.0).unwrap(), 1.0, 1e-13);
    assert_rel(
        parallel_rectangles(1e100, 1.0, 1.0).unwrap(),
        0.414_213_562_373_095_05,
        1e-13,
    );
}

#[test]
fn coaxial_disks_extreme_ratios() {
    // HR-G2703: the unscaled discriminant overflowed, giving 0.0 or a NaN
    // error for these.
    for &(r1, r2, h, exact) in &[
        (1e-77, 2.0, 1.0, 0.8),
        (1.0, 2e77, 1.0, 1.0),
        (1.0, 1e154, 1.0, 1.0),
        (1.0, 1e300, 1.0, 1.0),
        (1e-300, 1.0, 1.0, 0.5),
        (1.0, 1.0, 1e-300, 1.0),
    ] {
        assert_rel(coaxial_parallel_disks(r1, r2, h).unwrap(), exact, 1e-14);
    }
}

#[test]
fn parallel_rectangles_symmetry() {
    for &(a, b, c) in &[(2.0, 3.0, 1.0), (0.1, 7.0, 0.4), (5.0, 0.2, 3.0)] {
        let f_ab = parallel_rectangles(a, b, c).unwrap();
        let f_ba = parallel_rectangles(b, a, c).unwrap();
        assert_close(f_ab, f_ba, 1e-15);
    }
}

#[test]
fn perpendicular_rectangles_known_limits() {
    // A very long shared edge approaches the 2D limit for two infinitely
    // long strips at 90° (Hottel crossed strings):
    // F12 = (w + h − √(w² + h²)) / (2w), which is (2 − √2)/2 for w = h = 1.
    let f = perpendicular_rectangles_common_edge(1e4, 1.0, 1.0).unwrap();
    assert_close(f, (2.0 - 2.0_f64.sqrt()) / 2.0, 1e-3);
    // Growing h captures more radiation.
    let mut previous = 0.0;
    for &h in &[0.1, 0.5, 1.0, 2.0, 10.0, 100.0] {
        let f = perpendicular_rectangles_common_edge(1.0, 1.0, h).unwrap();
        assert!(f > previous);
        previous = f;
    }
    assert!(previous < 0.5);
}

#[test]
fn scale_invariance() {
    for &k in &[1e-3, 0.5, 7.0, 1e4] {
        assert_close(
            parallel_rectangles(2.0 * k, 3.0 * k, k).unwrap(),
            parallel_rectangles(2.0, 3.0, 1.0).unwrap(),
            1e-12,
        );
        assert_close(
            perpendicular_rectangles_common_edge(1.5 * k, 0.7 * k, 2.2 * k).unwrap(),
            perpendicular_rectangles_common_edge(1.5, 0.7, 2.2).unwrap(),
            1e-12,
        );
        assert_close(
            coaxial_parallel_disks(0.3 * k, 1.1 * k, 0.9 * k).unwrap(),
            coaxial_parallel_disks(0.3, 1.1, 0.9).unwrap(),
            1e-12,
        );
        assert_close(
            differential_to_parallel_disk(2.0 * k, 5.0 * k).unwrap(),
            differential_to_parallel_disk(2.0, 5.0).unwrap(),
            1e-12,
        );
    }
}

#[test]
fn outputs_clamped_to_unit_interval() {
    let mut values = Vec::new();
    for &s in &[1e-9, 1e-4, 0.1, 1.0, 10.0, 1e4, 1e9] {
        values.push(parallel_rectangles(1.0, 2.0, s).unwrap());
        values.push(parallel_rectangles(s, 1.0, 1.0).unwrap());
        values.push(perpendicular_rectangles_common_edge(1.0, s, 1.0).unwrap());
        values.push(perpendicular_rectangles_common_edge(1.0, 1.0, s).unwrap());
        values.push(perpendicular_rectangles_common_edge(s, 1.0, 1.0).unwrap());
        values.push(coaxial_parallel_disks(1.0, 1.0, s).unwrap());
        values.push(coaxial_parallel_disks(1.0, s, 1.0).unwrap());
        values.push(coaxial_parallel_disks(s, 1.0, 1.0).unwrap());
        values.push(differential_to_parallel_disk(1.0, s).unwrap());
        values.push(differential_to_parallel_disk(s, 1.0).unwrap());
    }
    for v in values {
        // Every configuration here has a positive true factor well above the
        // f64 underflow threshold, so 0 would be a precision failure.
        assert!(v.is_finite() && v > 0.0 && v <= 1.0, "value {v}");
    }
}

#[test]
fn parallel_rectangles_rejects_invalid() {
    for (bad, kind) in invalid_values() {
        check(parallel_rectangles(bad, 1.0, 1.0), "a", kind);
        check(parallel_rectangles(1.0, bad, 1.0), "b", kind);
        check(parallel_rectangles(1.0, 1.0, bad), "c", kind);
    }
}

#[test]
fn perpendicular_rectangles_rejects_invalid() {
    for (bad, kind) in invalid_values() {
        check(
            perpendicular_rectangles_common_edge(bad, 1.0, 1.0),
            "l",
            kind,
        );
        check(
            perpendicular_rectangles_common_edge(1.0, bad, 1.0),
            "w",
            kind,
        );
        check(
            perpendicular_rectangles_common_edge(1.0, 1.0, bad),
            "h",
            kind,
        );
    }
}

#[test]
fn coaxial_disks_rejects_invalid() {
    for (bad, kind) in invalid_values() {
        check(coaxial_parallel_disks(bad, 1.0, 1.0), "r1", kind);
        check(coaxial_parallel_disks(1.0, bad, 1.0), "r2", kind);
        check(coaxial_parallel_disks(1.0, 1.0, bad), "h", kind);
    }
}

#[test]
fn differential_disk_rejects_invalid() {
    for (bad, kind) in invalid_values() {
        check(differential_to_parallel_disk(bad, 1.0), "r", kind);
        check(differential_to_parallel_disk(1.0, bad), "h", kind);
    }
}

#[test]
fn enclosure_check_passes_valid_rows() {
    enclosure_check(&[1.0], 1e-12).unwrap();
    enclosure_check(&[0.25, 0.25, 0.5], 1e-12).unwrap();
    // Inner sphere of a two-sphere enclosure.
    enclosure_check(&[0.0, concentric_spheres_inner_to_outer()], 1e-12).unwrap();
    // Outer sphere row via reciprocity: r_in = 1, r_out = 2.
    let f21 = reciprocity(1.0, 1.0, 4.0).unwrap();
    enclosure_check(&[f21, 1.0 - f21], 1e-12).unwrap();
}

#[test]
fn enclosure_check_fails_invalid_rows() {
    assert!(matches!(
        enclosure_check(&[0.3, 0.3], 1e-6),
        Err(ViewFactorError::SummationViolated { sum }) if (sum - 0.6).abs() < 1e-12
    ));
    assert!(matches!(
        enclosure_check(&[0.6, 0.6], 1e-6),
        Err(ViewFactorError::SummationViolated { .. })
    ));
    assert!(matches!(
        enclosure_check(&[], 1e-6),
        Err(ViewFactorError::SummationViolated { sum }) if sum == 0.0
    ));
    assert!(matches!(
        enclosure_check(&[0.5, f64::NAN], 1e-6),
        Err(ViewFactorError::NonFinite("row"))
    ));
    assert!(matches!(
        enclosure_check(&[1.2, -0.2], 1e-6),
        Err(ViewFactorError::OutOfRange { .. })
    ));
    assert!(matches!(
        enclosure_check(&[1.0], 0.0),
        Err(ViewFactorError::NonPositive("tol"))
    ));
    assert!(matches!(
        enclosure_check(&[1.0], f64::NAN),
        Err(ViewFactorError::NonFinite("tol"))
    ));
    assert!(matches!(
        enclosure_check(&[1.0], -1.0),
        Err(ViewFactorError::NonPositive("tol"))
    ));
}

#[test]
fn errors_display() {
    let msgs = [
        ViewFactorError::NonFinite("a").to_string(),
        ViewFactorError::NonPositive("h").to_string(),
        ViewFactorError::SummationViolated { sum: 0.5 }.to_string(),
        ViewFactorError::OutOfRange { value: 2.0 }.to_string(),
    ];
    assert!(msgs[0].contains("`a`"));
    assert!(msgs[1].contains("`h`"));
    assert!(msgs[2].contains("0.5"));
    assert!(msgs[3].contains('2'));
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    NonFinite,
    NonPositive,
}

fn invalid_values() -> [(f64, Kind); 6] {
    [
        (f64::NAN, Kind::NonFinite),
        (f64::INFINITY, Kind::NonFinite),
        (f64::NEG_INFINITY, Kind::NonFinite),
        (0.0, Kind::NonPositive),
        (-0.0, Kind::NonPositive),
        (-2.5, Kind::NonPositive),
    ]
}

fn check(result: Result<f64, ViewFactorError>, name: &str, kind: Kind) {
    match (result, kind) {
        (Err(ViewFactorError::NonFinite(n)), Kind::NonFinite)
        | (Err(ViewFactorError::NonPositive(n)), Kind::NonPositive) => {
            assert_eq!(n, name);
        }
        (other, _) => panic!("expected {kind:?}({name}), got {other:?}"),
    }
}
