//! Comprehensive integration tests for `vector2d::bezier_bounds`.

use vector2d::bezier_bounds::{Aabb, BoundsError, CubicBez, Pt, QuadBez, solve_quadratic};

/// Deterministic SplitMix64 PRNG for reproducible cross-platform property tests.
struct SplitMix64(u64);

impl SplitMix64 {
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

    /// Returns a deterministic float uniformly distributed in `[-100.0, 100.0]`.
    fn next_coord(&mut self) -> f64 {
        let bits = self.next_u64() >> 11;
        let unit = (bits as f64) * (1.0 / ((1u64 << 53) as f64));
        unit * 200.0 - 100.0
    }

    fn next_pt(&mut self) -> Pt {
        Pt::new(self.next_coord(), self.next_coord())
    }
}

fn assert_approx(actual: f64, expected: f64, tol: f64, label: &str) {
    let diff = (actual - expected).abs();
    assert!(
        diff <= tol,
        "{label}: actual={actual:?}, expected={expected:?}, diff={diff:.3e} > tol={tol:.3e}"
    );
}

fn assert_aabb_approx(actual: &Aabb, expected: &Aabb, tol: f64, label: &str) {
    assert_approx(actual.min.x, expected.min.x, tol, &format!("{label}.min.x"));
    assert_approx(actual.min.y, expected.min.y, tol, &format!("{label}.min.y"));
    assert_approx(actual.max.x, expected.max.x, tol, &format!("{label}.max.x"));
    assert_approx(actual.max.y, expected.max.y, tol, &format!("{label}.max.y"));
}

/// Verifies that every side of `bounds` is touched by at least one endpoint or extremum.
fn assert_bounds_touch_quad(curve: &QuadBez, bounds: &Aabb, tol: f64) {
    let mut candidates = vec![curve.eval(0.0), curve.eval(1.0)];
    for t in curve.extrema_params() {
        candidates.push(curve.eval(t));
    }
    assert!(
        candidates.iter().any(|p| (p.x - bounds.min.x).abs() <= tol),
        "min.x not touched: bounds={bounds:?}, candidates={candidates:?}"
    );
    assert!(
        candidates.iter().any(|p| (p.x - bounds.max.x).abs() <= tol),
        "max.x not touched: bounds={bounds:?}, candidates={candidates:?}"
    );
    assert!(
        candidates.iter().any(|p| (p.y - bounds.min.y).abs() <= tol),
        "min.y not touched: bounds={bounds:?}, candidates={candidates:?}"
    );
    assert!(
        candidates.iter().any(|p| (p.y - bounds.max.y).abs() <= tol),
        "max.y not touched: bounds={bounds:?}, candidates={candidates:?}"
    );
}

/// Verifies that every side of `bounds` is touched by at least one endpoint or extremum.
fn assert_bounds_touch_cubic(curve: &CubicBez, bounds: &Aabb, tol: f64) {
    let mut candidates = vec![curve.eval(0.0), curve.eval(1.0)];
    for t in curve.extrema_params() {
        candidates.push(curve.eval(t));
    }
    assert!(
        candidates.iter().any(|p| (p.x - bounds.min.x).abs() <= tol),
        "min.x not touched: bounds={bounds:?}, candidates={candidates:?}"
    );
    assert!(
        candidates.iter().any(|p| (p.x - bounds.max.x).abs() <= tol),
        "max.x not touched: bounds={bounds:?}, candidates={candidates:?}"
    );
    assert!(
        candidates.iter().any(|p| (p.y - bounds.min.y).abs() <= tol),
        "min.y not touched: bounds={bounds:?}, candidates={candidates:?}"
    );
    assert!(
        candidates.iter().any(|p| (p.y - bounds.max.y).abs() <= tol),
        "max.y not touched: bounds={bounds:?}, candidates={candidates:?}"
    );
}

fn assert_valid_extrema_params(params: &[f64]) {
    for &t in params {
        assert!(
            t.is_finite() && t > 0.0 && t < 1.0,
            "extremum {t:?} must lie in open interval (0, 1)"
        );
    }
    for w in params.windows(2) {
        assert!(
            w[0] < w[1],
            "extrema must be strictly sorted and deduplicated: {params:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// 1. Straight-line cubic & quadratic
// ---------------------------------------------------------------------------

#[test]
fn straight_line_cubic() {
    let c = CubicBez::new(
        Pt::new(1.0, 2.0),
        Pt::new(3.0, 6.0),
        Pt::new(5.0, 10.0),
        Pt::new(7.0, 14.0),
    )
    .expect("finite");

    assert!(c.extrema_params().is_empty());
    let tight = c.tight_bounds();
    let ctrl = c.control_bounds();
    let expected = Aabb::new(Pt::new(1.0, 2.0), Pt::new(7.0, 14.0));
    assert_aabb_approx(&tight, &expected, 1e-12, "straight_line_cubic");
    assert_aabb_approx(&ctrl, &expected, 1e-12, "straight_line_cubic_ctrl");
    assert!(ctrl.contains_aabb(&tight));
    assert_bounds_touch_cubic(&c, &tight, 1e-12);
}

#[test]
fn straight_line_quad() {
    let q =
        QuadBez::new(Pt::new(-2.0, 5.0), Pt::new(1.0, 2.0), Pt::new(4.0, -1.0)).expect("finite");
    assert!(q.extrema_params().is_empty());
    let tight = q.tight_bounds();
    let expected = Aabb::new(Pt::new(-2.0, -1.0), Pt::new(4.0, 5.0));
    assert_aabb_approx(&tight, &expected, 1e-12, "straight_line_quad");
    assert!(q.control_bounds().contains_aabb(&tight));
    assert_bounds_touch_quad(&q, &tight, 1e-12);
}

// ---------------------------------------------------------------------------
// 2. Degenerate point curves
// ---------------------------------------------------------------------------

#[test]
fn degenerate_point_curves() {
    let p = Pt::new(3.25, -7.5);
    let q = QuadBez::new(p, p, p).expect("finite");
    let c = CubicBez::new(p, p, p, p).expect("finite");

    assert!(q.extrema_params().is_empty());
    assert!(c.extrema_params().is_empty());

    let qb = q.tight_bounds();
    let cb = c.tight_bounds();
    assert_eq!(qb, Aabb::new(p, p));
    assert_eq!(cb, Aabb::new(p, p));
    assert_eq!(qb.width(), 0.0);
    assert_eq!(qb.height(), 0.0);
    assert_eq!(cb.width(), 0.0);
    assert_eq!(cb.height(), 0.0);

    for i in 0..=10 {
        let t = (i as f64) / 10.0;
        assert_eq!(q.eval(t), p);
        assert_eq!(c.eval(t), p);
        assert_eq!(q.derivative(t), Pt::new(0.0, 0.0));
        assert_eq!(c.derivative(t), Pt::new(0.0, 0.0));
    }
}

// ---------------------------------------------------------------------------
// 3. Quadratic with an interior y extremum (known exact analytical value)
// ---------------------------------------------------------------------------

#[test]
fn quad_interior_y_extremum_exact() {
    // p0 = (0, 0), p1 = (1, 6), p2 = (4, 2)
    // x'(t) = 2 * ((3 - 1)*t + 1) = 4t + 2 -> root at t = -0.5 (outside [0, 1])
    // y'(t) = 2 * ((-4 - 6)*t + 6) = -20t + 12 -> root at t = 0.6
    // y(0.6) = (0.4)^2 * 0 + 2 * 0.4 * 0.6 * 6 + (0.6)^2 * 2 = 2.88 + 0.72 = 3.6
    let q = QuadBez::new(Pt::new(0.0, 0.0), Pt::new(1.0, 6.0), Pt::new(4.0, 2.0)).expect("finite");
    let extrema = q.extrema_params();
    assert_eq!(extrema.len(), 1);
    assert_approx(extrema[0], 0.6, 1e-12, "quad_y_extremum_t");
    assert_approx(q.derivative(extrema[0]).y, 0.0, 1e-12, "quad_dy_zero");

    let tight = q.tight_bounds();
    let expected = Aabb::new(Pt::new(0.0, 0.0), Pt::new(4.0, 3.6));
    assert_aabb_approx(&tight, &expected, 1e-12, "quad_y_extremum_bounds");
    assert!(q.control_bounds().contains_aabb(&tight));
    assert!(tight.max.y < q.control_bounds().max.y);
    assert_bounds_touch_quad(&q, &tight, 1e-12);
}

// ---------------------------------------------------------------------------
// 4. Cubic S-curve with 2 x extrema
// ---------------------------------------------------------------------------

#[test]
fn cubic_s_curve_two_x_extrema() {
    // p0 = (0, 0), p1 = (4, 1), p2 = (-3, 2), p3 = (1, 3)
    // y(t) = 3t -> strictly increasing, no y extrema
    // d0.x = 4, d1.x = -7, d2.x = 4 -> a = 22, b = -22, c = 4 -> 11t^2 - 11t + 2 = 0
    // roots: t = (11 ± sqrt(33)) / 22
    let c = CubicBez::new(
        Pt::new(0.0, 0.0),
        Pt::new(4.0, 1.0),
        Pt::new(-3.0, 2.0),
        Pt::new(1.0, 3.0),
    )
    .expect("finite");

    let extrema = c.extrema_params();
    assert_eq!(extrema.len(), 2);
    assert_valid_extrema_params(&extrema);

    let t1_exact = (11.0 - 33.0_f64.sqrt()) / 22.0;
    let t2_exact = (11.0 + 33.0_f64.sqrt()) / 22.0;
    assert_approx(extrema[0], t1_exact, 1e-12, "s_curve_t1");
    assert_approx(extrema[1], t2_exact, 1e-12, "s_curve_t2");
    assert_approx(c.derivative(extrema[0]).x, 0.0, 1e-11, "s_curve_dx_t1");
    assert_approx(c.derivative(extrema[1]).x, 0.0, 1e-11, "s_curve_dx_t2");

    let tight = c.tight_bounds();
    let x_max = c.eval(t1_exact).x;
    let x_min = c.eval(t2_exact).x;
    assert!(x_max > 1.0, "S-curve should overshoot x=1");
    assert!(x_min < 0.0, "S-curve should undershoot x=0");
    assert_aabb_approx(
        &tight,
        &Aabb::new(Pt::new(x_min, 0.0), Pt::new(x_max, 3.0)),
        1e-12,
        "s_curve_bounds",
    );
    assert!(c.control_bounds().contains_aabb(&tight));
    assert_bounds_touch_cubic(&c, &tight, 1e-12);
}

// ---------------------------------------------------------------------------
// 5. Cusp cubic (vanishing derivative on both axes at t = 0.5)
// ---------------------------------------------------------------------------

#[test]
fn cusp_cubic() {
    // p0 = (0, 0), p1 = (1, 1), p2 = (0, 1), p3 = (1, 0)
    // x'(t) = 3(1 - 2t)^2 -> double root at t = 0.5
    // y'(t) = 3(1 - 2t)   -> linear root at t = 0.5
    // B(0.5) = (0.5, 0.75), B'(0.5) = (0, 0)
    let c = CubicBez::new(
        Pt::new(0.0, 0.0),
        Pt::new(1.0, 1.0),
        Pt::new(0.0, 1.0),
        Pt::new(1.0, 0.0),
    )
    .expect("finite");

    let extrema = c.extrema_params();
    assert_eq!(
        extrema.len(),
        1,
        "double root and shared x/y cusp root must deduplicate to one entry"
    );
    assert_approx(extrema[0], 0.5, 1e-12, "cusp_t");
    let cusp_pt = c.eval(0.5);
    assert_approx(cusp_pt.x, 0.5, 1e-12, "cusp_x");
    assert_approx(cusp_pt.y, 0.75, 1e-12, "cusp_y");
    assert_approx(c.derivative(0.5).x, 0.0, 1e-12, "cusp_dx");
    assert_approx(c.derivative(0.5).y, 0.0, 1e-12, "cusp_dy");

    let tight = c.tight_bounds();
    assert_aabb_approx(
        &tight,
        &Aabb::new(Pt::new(0.0, 0.0), Pt::new(1.0, 0.75)),
        1e-12,
        "cusp_bounds",
    );
    assert!(c.control_bounds().contains_aabb(&tight));
    assert_bounds_touch_cubic(&c, &tight, 1e-12);
}

// ---------------------------------------------------------------------------
// 6. Loop cubic (self-intersecting)
// ---------------------------------------------------------------------------

#[test]
fn loop_cubic() {
    // Symmetric self-intersecting loop:
    // p0 = (0, 0), p1 = (4, 4), p2 = (-3, 4), p3 = (1, 0)
    // Self-intersects at x = 0.5 for t = (11 ± sqrt(99)) / 22
    // x extrema at (11 ± sqrt(33)) / 22, y extremum at t = 0.5 with y = 3.0
    let c = CubicBez::new(
        Pt::new(0.0, 0.0),
        Pt::new(4.0, 4.0),
        Pt::new(-3.0, 4.0),
        Pt::new(1.0, 0.0),
    )
    .expect("finite");

    // Verify self-intersection exists.
    let ts1 = (11.0 - 99.0_f64.sqrt()) / 22.0;
    let ts2 = (11.0 + 99.0_f64.sqrt()) / 22.0;
    let p_s1 = c.eval(ts1);
    let p_s2 = c.eval(ts2);
    assert_approx(p_s1.x, p_s2.x, 1e-12, "loop_self_intersect_x");
    assert_approx(p_s1.y, p_s2.y, 1e-12, "loop_self_intersect_y");

    let extrema = c.extrema_params();
    assert_eq!(extrema.len(), 3);
    assert_valid_extrema_params(&extrema);
    assert_approx(
        extrema[0],
        (11.0 - 33.0_f64.sqrt()) / 22.0,
        1e-12,
        "loop_t0",
    );
    assert_approx(extrema[1], 0.5, 1e-12, "loop_t1");
    assert_approx(
        extrema[2],
        (11.0 + 33.0_f64.sqrt()) / 22.0,
        1e-12,
        "loop_t2",
    );

    let tight = c.tight_bounds();
    assert_approx(tight.min.y, 0.0, 1e-12, "loop_min_y");
    assert_approx(tight.max.y, 3.0, 1e-12, "loop_max_y");
    assert!(tight.min.x < 0.0 && tight.min.x > -3.0);
    assert!(tight.max.x > 1.0 && tight.max.x < 4.0);
    assert!(c.control_bounds().contains_aabb(&tight));
    assert_bounds_touch_cubic(&c, &tight, 1e-12);
}

// ---------------------------------------------------------------------------
// 7. Collinear controls overshooting (cubic & quadratic)
// ---------------------------------------------------------------------------

#[test]
fn collinear_controls_overshooting_cubic() {
    // All points lie on y = 2.0, but control points overshoot both sides of [0, 1].
    let c = CubicBez::new(
        Pt::new(0.0, 2.0),
        Pt::new(4.0, 2.0),
        Pt::new(-3.0, 2.0),
        Pt::new(1.0, 2.0),
    )
    .expect("finite");

    let extrema = c.extrema_params();
    assert_eq!(extrema.len(), 2);
    assert_valid_extrema_params(&extrema);

    let tight = c.tight_bounds();
    let ctrl = c.control_bounds();
    assert_approx(tight.min.y, 2.0, 1e-12, "collinear_y_min");
    assert_approx(tight.max.y, 2.0, 1e-12, "collinear_y_max");
    assert!(tight.min.x < 0.0 && tight.min.x > ctrl.min.x);
    assert!(tight.max.x > 1.0 && tight.max.x < ctrl.max.x);
    assert!(ctrl.contains_aabb(&tight));
    assert_bounds_touch_cubic(&c, &tight, 1e-12);
}

#[test]
fn collinear_controls_overshooting_quad() {
    // All points on y = 0, p1 overshoots to x = 3 beyond p2 = (1, 0).
    // x'(t) = 2 * ((-2 - 3)*t + 3) = -10t + 6 -> t = 0.6, x(0.6) = 2*0.4*0.6*3 + 0.36 = 1.8
    let q = QuadBez::new(Pt::new(0.0, 0.0), Pt::new(3.0, 0.0), Pt::new(1.0, 0.0)).expect("finite");
    let extrema = q.extrema_params();
    assert_eq!(extrema.len(), 1);
    assert_approx(extrema[0], 0.6, 1e-12, "collinear_quad_t");

    let tight = q.tight_bounds();
    assert_aabb_approx(
        &tight,
        &Aabb::new(Pt::new(0.0, 0.0), Pt::new(1.8, 0.0)),
        1e-12,
        "collinear_quad_bounds",
    );
    assert!(q.control_bounds().contains_aabb(&tight));
    assert_bounds_touch_quad(&q, &tight, 1e-12);
}

// ---------------------------------------------------------------------------
// 8. Symmetric arches with exact max at t = 0.5
// ---------------------------------------------------------------------------

#[test]
fn symmetric_arch_exact_max_at_half() {
    // Quadratic arch: p0=(0,0), p1=(1,2), p2=(2,0) -> max y = 1.0 at t = 0.5
    let q = QuadBez::new(Pt::new(0.0, 0.0), Pt::new(1.0, 2.0), Pt::new(2.0, 0.0)).expect("finite");
    assert_eq!(q.extrema_params(), vec![0.5]);
    assert_eq!(q.eval(0.5), Pt::new(1.0, 1.0));
    assert_eq!(
        q.tight_bounds(),
        Aabb::new(Pt::new(0.0, 0.0), Pt::new(2.0, 1.0))
    );

    // Cubic arch: p0=(0,0), p1=(1,4), p2=(2,4), p3=(3,0) -> max y = 3.0 at t = 0.5
    let c = CubicBez::new(
        Pt::new(0.0, 0.0),
        Pt::new(1.0, 4.0),
        Pt::new(2.0, 4.0),
        Pt::new(3.0, 0.0),
    )
    .expect("finite");
    assert_eq!(c.extrema_params(), vec![0.5]);
    assert_eq!(c.eval(0.5), Pt::new(1.5, 3.0));
    assert_eq!(
        c.tight_bounds(),
        Aabb::new(Pt::new(0.0, 0.0), Pt::new(3.0, 3.0))
    );
}

// ---------------------------------------------------------------------------
// 9. solve_quadratic cases
// ---------------------------------------------------------------------------

#[test]
fn solve_quadratic_two_distinct_roots() {
    // (t - 2)(t + 3) = t^2 + t - 6 = 0
    let roots = solve_quadratic(1.0, 1.0, -6.0);
    assert_eq!(roots.len(), 2);
    assert_approx(roots[0], -3.0, 1e-14, "two_roots_0");
    assert_approx(roots[1], 2.0, 1e-14, "two_roots_1");

    // b == 0 symmetric roots: 2t^2 - 8 = 0 -> ±2
    let sym = solve_quadratic(2.0, 0.0, -8.0);
    assert_eq!(sym.len(), 2);
    assert_approx(sym[0], -2.0, 1e-14, "sym_0");
    assert_approx(sym[1], 2.0, 1e-14, "sym_1");

    // c == 0: t^2 - 5t = 0 -> [0, 5]
    let zero_c = solve_quadratic(1.0, -5.0, 0.0);
    assert_eq!(zero_c.len(), 2);
    assert_approx(zero_c[0], 0.0, 1e-14, "zero_c_0");
    assert_approx(zero_c[1], 5.0, 1e-14, "zero_c_1");
}

#[test]
fn solve_quadratic_double_root() {
    // Exact double root: (t - 1.5)^2 = t^2 - 3t + 2.25 = 0
    let r = solve_quadratic(1.0, -3.0, 2.25);
    assert_eq!(r.len(), 1);
    assert_approx(r[0], 1.5, 1e-14, "double_root_exact");

    // Double root at zero: 4t^2 = 0
    let r0 = solve_quadratic(4.0, 0.0, 0.0);
    assert_eq!(r0, vec![0.0]);
    assert!(r0[0].is_sign_positive(), "zero root must not be -0.0");

    // Non-dyadic double root: 3*(t - 1/3)^2 = 3t^2 - 2t + 1/3 = 0
    let r_third = solve_quadratic(3.0, -2.0, 1.0 / 3.0);
    assert_eq!(r_third.len(), 1, "near-double root must be reported once");
    assert_approx(r_third[0], 1.0 / 3.0, 1e-14, "double_root_third");
}

#[test]
fn solve_quadratic_no_real_roots() {
    assert!(solve_quadratic(1.0, 0.0, 1.0).is_empty());
    assert!(solve_quadratic(2.0, 1.0, 5.0).is_empty());
    assert!(solve_quadratic(-1.0, 0.0, -1e-8).is_empty());
    assert!(solve_quadratic(1.0, -2.0, 1.0 + 1e-10).is_empty());
}

#[test]
fn solve_quadratic_linear_and_degenerate() {
    // Exact linear: 0*t^2 + 4t - 10 = 0 -> t = 2.5
    let r = solve_quadratic(0.0, 4.0, -10.0);
    assert_eq!(r.len(), 1);
    assert_approx(r[0], 2.5, 1e-14, "exact_linear");

    // Near-linear (|a| <= 1e-12 * scale): 1e-15*t^2 + 2t - 4 = 0 -> t = 2.0
    let r_near = solve_quadratic(1e-15, 2.0, -4.0);
    assert_eq!(r_near.len(), 1);
    assert_approx(r_near[0], 2.0, 1e-14, "near_linear");

    // All zero: 0*t^2 + 0*t + 0 = 0
    assert!(solve_quadratic(0.0, 0.0, 0.0).is_empty());

    // Constant nonzero: 0*t^2 + 0*t + 7 = 0
    assert!(solve_quadratic(0.0, 0.0, 7.0).is_empty());
    assert!(solve_quadratic(1e-15, -1e-15, 7.0).is_empty());
}

#[test]
fn solve_quadratic_catastrophic_cancellation() {
    // b^2 >> 4ac with positive b: t^2 + 1e9 * t + 1 = 0
    // Naive (-b + sqrt(b^2 - 4ac)) / 2a returns 0.0 (100% relative error).
    // True roots: ~ -1e9 and ~ -1e-9.
    let roots_pos = solve_quadratic(1.0, 1e9, 1.0);
    assert_eq!(roots_pos.len(), 2);
    assert_approx(roots_pos[0], -1e9, 1e-5, "cancel_pos_large");
    assert_approx(roots_pos[1], -1e-9, 1e-22, "cancel_pos_small");

    // b^2 >> 4ac with negative b: t^2 - 1e10 * t + 1 = 0
    // True roots: ~ 1e-10 and ~ 1e10.
    let roots_neg = solve_quadratic(1.0, -1e10, 1.0);
    assert_eq!(roots_neg.len(), 2);
    assert_approx(roots_neg[0], 1e-10, 1e-24, "cancel_neg_small");
    assert_approx(roots_neg[1], 1e10, 1e-4, "cancel_neg_large");

    // Verify small root relative error is near machine epsilon.
    let expected_small = 1.0e-10;
    let rel_err = (roots_neg[0] - expected_small).abs() / expected_small;
    assert!(
        rel_err < 1e-14,
        "Citardauq small root relative error too large: {rel_err:.3e}"
    );
}

#[test]
fn solve_quadratic_extreme_scales_and_non_finite() {
    // Very large coefficients that would overflow unscaled b^2.
    let large = solve_quadratic(1e250, -3e250, 2e250);
    assert_eq!(large.len(), 2);
    assert_approx(large[0], 1.0, 1e-14, "large_scale_0");
    assert_approx(large[1], 2.0, 1e-14, "large_scale_1");

    // Very small coefficients that would underflow unscaled b^2.
    let small = solve_quadratic(1e-250, -3e-250, 2e-250);
    assert_eq!(small.len(), 2);
    assert_approx(small[0], 1.0, 1e-14, "small_scale_0");
    assert_approx(small[1], 2.0, 1e-14, "small_scale_1");

    // Non-finite inputs fail closed without panicking.
    assert!(solve_quadratic(f64::NAN, 1.0, 1.0).is_empty());
    assert!(solve_quadratic(1.0, f64::INFINITY, 1.0).is_empty());
    assert!(solve_quadratic(1.0, 1.0, f64::NEG_INFINITY).is_empty());
}

// ---------------------------------------------------------------------------
// 10. NaN and Inf rejection in constructors
// ---------------------------------------------------------------------------

#[test]
fn constructor_rejects_nan_and_inf() {
    let ok = Pt::new(1.0, 2.0);
    let bad_pts = [
        Pt::new(f64::NAN, 0.0),
        Pt::new(0.0, f64::NAN),
        Pt::new(f64::INFINITY, 0.0),
        Pt::new(0.0, f64::NEG_INFINITY),
    ];

    for bad in bad_pts {
        assert_eq!(QuadBez::new(bad, ok, ok), Err(BoundsError::NonFinite));
        assert_eq!(QuadBez::new(ok, bad, ok), Err(BoundsError::NonFinite));
        assert_eq!(QuadBez::new(ok, ok, bad), Err(BoundsError::NonFinite));

        assert_eq!(CubicBez::new(bad, ok, ok, ok), Err(BoundsError::NonFinite));
        assert_eq!(CubicBez::new(ok, bad, ok, ok), Err(BoundsError::NonFinite));
        assert_eq!(CubicBez::new(ok, ok, bad, ok), Err(BoundsError::NonFinite));
        assert_eq!(CubicBez::new(ok, ok, ok, bad), Err(BoundsError::NonFinite));
    }

    // Display & Error impl check.
    let err = BoundsError::NonFinite;
    assert!(!err.to_string().is_empty());
    let _: &dyn std::error::Error = &err;
}

// ---------------------------------------------------------------------------
// 11. Dense-sampling containment over fixed-seed random curves
// ---------------------------------------------------------------------------

#[test]
fn dense_sampling_containment_random_quads() {
    let mut rng = SplitMix64::new(0x0000_2513_DEAD_BEEF);
    const CURVES: usize = 200;
    const SAMPLES: usize = 1000;

    for idx in 0..CURVES {
        let q = QuadBez::new(rng.next_pt(), rng.next_pt(), rng.next_pt()).expect("finite");
        let tight = q.tight_bounds();
        let ctrl = q.control_bounds();
        assert!(tight.is_finite());
        assert!(
            ctrl.contains_aabb(&tight),
            "quad #{idx}: tight {tight:?} not inside ctrl {ctrl:?}"
        );
        assert_valid_extrema_params(&q.extrema_params());
        assert_bounds_touch_quad(&q, &tight, 1e-12);

        for s in 0..=SAMPLES {
            let t = (s as f64) / (SAMPLES as f64);
            let p = q.eval(t);
            assert!(
                tight.contains_point_eps(p, 1e-9),
                "quad #{idx} at t={t}: point {p:?} outside tight bounds {tight:?}"
            );
        }
    }
}

#[test]
fn dense_sampling_containment_random_cubics() {
    let mut rng = SplitMix64::new(0x0000_2513_CAFE_BABE);
    const CURVES: usize = 200;
    const SAMPLES: usize = 1000;

    for idx in 0..CURVES {
        let c = CubicBez::new(rng.next_pt(), rng.next_pt(), rng.next_pt(), rng.next_pt())
            .expect("finite");
        let tight = c.tight_bounds();
        let ctrl = c.control_bounds();
        assert!(tight.is_finite());
        assert!(
            ctrl.contains_aabb(&tight),
            "cubic #{idx}: tight {tight:?} not inside ctrl {ctrl:?}"
        );
        assert_valid_extrema_params(&c.extrema_params());
        assert_bounds_touch_cubic(&c, &tight, 1e-12);

        for s in 0..=SAMPLES {
            let t = (s as f64) / (SAMPLES as f64);
            let p = c.eval(t);
            assert!(
                tight.contains_point_eps(p, 1e-9),
                "cubic #{idx} at t={t}: point {p:?} outside tight bounds {tight:?}"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// 12. Split-union equality & de Casteljau consistency
// ---------------------------------------------------------------------------

#[test]
fn split_union_equality_quad() {
    let mut rng = SplitMix64::new(0x5117_0001);
    let split_ts = [0.0, 0.1, 0.25, 0.5, 0.73, 1.0];

    for _ in 0..80 {
        let q = QuadBez::new(rng.next_pt(), rng.next_pt(), rng.next_pt()).expect("finite");
        let orig = q.tight_bounds();

        let mut ts = split_ts.to_vec();
        ts.extend(q.extrema_params());

        for t in ts {
            let (left, right) = q.split(t);
            assert_eq!(left.p0, q.p0);
            assert_eq!(right.p2, q.p2);
            assert_eq!(left.p2, right.p0);
            assert_eq!(left.p2, q.eval(t));

            let combined = left.tight_bounds().union(&right.tight_bounds());
            assert_aabb_approx(&combined, &orig, 1e-9, "quad_split_union");

            // Check reparameterized curve evaluation matches parent curve.
            for u in [0.2, 0.5, 0.8] {
                let pl = left.eval(u);
                let pe_l = q.eval(u * t);
                assert_approx(pl.x, pe_l.x, 1e-11, "quad_left_eval_x");
                assert_approx(pl.y, pe_l.y, 1e-11, "quad_left_eval_y");

                let pr = right.eval(u);
                let pe_r = q.eval(t + u * (1.0 - t));
                assert_approx(pr.x, pe_r.x, 1e-11, "quad_right_eval_x");
                assert_approx(pr.y, pe_r.y, 1e-11, "quad_right_eval_y");
            }
        }
    }
}

#[test]
fn split_union_equality_cubic() {
    let mut rng = SplitMix64::new(0x5117_0002);
    let split_ts = [0.0, 0.1, 0.25, 0.5, 0.73, 1.0];

    for _ in 0..80 {
        let c = CubicBez::new(rng.next_pt(), rng.next_pt(), rng.next_pt(), rng.next_pt())
            .expect("finite");
        let orig = c.tight_bounds();

        let mut ts = split_ts.to_vec();
        ts.extend(c.extrema_params());

        for t in ts {
            let (left, right) = c.split(t);
            assert_eq!(left.p0, c.p0);
            assert_eq!(right.p3, c.p3);
            assert_eq!(left.p3, right.p0);
            assert_eq!(left.p3, c.eval(t));

            let combined = left.tight_bounds().union(&right.tight_bounds());
            assert_aabb_approx(&combined, &orig, 1e-9, "cubic_split_union");

            // Check reparameterized curve evaluation matches parent curve.
            for u in [0.2, 0.5, 0.8] {
                let pl = left.eval(u);
                let pe_l = c.eval(u * t);
                assert_approx(pl.x, pe_l.x, 1e-11, "cubic_left_eval_x");
                assert_approx(pl.y, pe_l.y, 1e-11, "cubic_left_eval_y");

                let pr = right.eval(u);
                let pe_r = c.eval(t + u * (1.0 - t));
                assert_approx(pr.x, pe_r.x, 1e-11, "cubic_right_eval_x");
                assert_approx(pr.y, pe_r.y, 1e-11, "cubic_right_eval_y");
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 13. tight_bounds ⊆ control_bounds
// ---------------------------------------------------------------------------

#[test]
fn tight_bounds_subset_of_control_bounds() {
    let quads = [
        QuadBez::new(Pt::new(0.0, 0.0), Pt::new(10.0, 10.0), Pt::new(0.0, 1.0)).unwrap(),
        QuadBez::new(Pt::new(-5.0, 3.0), Pt::new(100.0, -50.0), Pt::new(2.0, 2.0)).unwrap(),
        QuadBez::new(Pt::new(1.0, 1.0), Pt::new(1.0, 1.0), Pt::new(1.0, 1.0)).unwrap(),
    ];
    for q in quads {
        let tight = q.tight_bounds();
        let ctrl = q.control_bounds();
        assert!(ctrl.contains_aabb(&tight));
    }

    let cubics = [
        CubicBez::new(
            Pt::new(0.0, 0.0),
            Pt::new(50.0, -30.0),
            Pt::new(-40.0, 60.0),
            Pt::new(5.0, 5.0),
        )
        .unwrap(),
        CubicBez::new(
            Pt::new(0.0, 0.0),
            Pt::new(0.0, 10.0),
            Pt::new(10.0, 0.0),
            Pt::new(10.0, 10.0),
        )
        .unwrap(),
    ];
    for c in cubics {
        let tight = c.tight_bounds();
        let ctrl = c.control_bounds();
        assert!(ctrl.contains_aabb(&tight));
    }
}

// ---------------------------------------------------------------------------
// 14. Translation invariance
// ---------------------------------------------------------------------------

#[test]
fn translation_invariance() {
    let dx = 1234.5;
    let dy = -9876.25;

    let q = QuadBez::new(Pt::new(-1.0, 2.0), Pt::new(3.0, -7.0), Pt::new(5.0, 4.0)).unwrap();
    let qt = QuadBez::new(
        q.p0.translate(dx, dy),
        q.p1.translate(dx, dy),
        q.p2.translate(dx, dy),
    )
    .unwrap();

    let qb = q.tight_bounds();
    let qtb = qt.tight_bounds();
    let expected_qb = Aabb::new(qb.min.translate(dx, dy), qb.max.translate(dx, dy));
    assert_aabb_approx(&qtb, &expected_qb, 1e-10, "quad_translation");
    assert_eq!(q.extrema_params().len(), qt.extrema_params().len());
    for (a, b) in q.extrema_params().iter().zip(qt.extrema_params().iter()) {
        assert_approx(*a, *b, 1e-11, "quad_translation_extrema");
    }

    let c = CubicBez::new(
        Pt::new(0.0, 0.0),
        Pt::new(4.0, 5.0),
        Pt::new(-3.0, 5.0),
        Pt::new(1.0, -2.0),
    )
    .unwrap();
    let ct = CubicBez::new(
        c.p0.translate(dx, dy),
        c.p1.translate(dx, dy),
        c.p2.translate(dx, dy),
        c.p3.translate(dx, dy),
    )
    .unwrap();

    let cb = c.tight_bounds();
    let ctb = ct.tight_bounds();
    let expected_cb = Aabb::new(cb.min.translate(dx, dy), cb.max.translate(dx, dy));
    assert_aabb_approx(&ctb, &expected_cb, 1e-10, "cubic_translation");
    assert_eq!(c.extrema_params().len(), ct.extrema_params().len());
    for (a, b) in c.extrema_params().iter().zip(ct.extrema_params().iter()) {
        assert_approx(*a, *b, 1e-11, "cubic_translation_extrema");
    }
}

// ---------------------------------------------------------------------------
// 15. Near-endpoint derivative roots and clamping
// ---------------------------------------------------------------------------

#[test]
fn endpoint_and_near_endpoint_roots_excluded_from_open_interval() {
    // Cubic with horizontal tangents exactly at t = 0 and t = 1 (p0.y == p1.y, p2.y == p3.y).
    let c_exact = CubicBez::new(
        Pt::new(0.0, 0.0),
        Pt::new(1.0, 0.0),
        Pt::new(2.0, 1.0),
        Pt::new(3.0, 1.0),
    )
    .unwrap();
    assert!(
        c_exact.extrema_params().is_empty(),
        "endpoint roots at 0 and 1 must not appear in open interval (0, 1)"
    );
    assert_aabb_approx(
        &c_exact.tight_bounds(),
        &Aabb::new(Pt::new(0.0, 0.0), Pt::new(3.0, 1.0)),
        1e-12,
        "endpoint_exact",
    );

    // Quad whose derivative root is slightly outside [0, 1] by 1e-14 (within 1e-12 -> clamped to 0, excluded).
    // y'(t) = 2 * ((d1 - d0)*t + d0) = 0 -> t = -d0 / (d1 - d0) = -1e-14
    let q_outside_near =
        QuadBez::new(Pt::new(0.0, 0.0), Pt::new(0.5, 1e-14), Pt::new(1.0, 1.0)).unwrap();
    assert!(q_outside_near.extrema_params().is_empty());

    // Quad whose derivative root is slightly inside (0, 1) by 1e-14 (within 1e-12 -> snapped to 0, excluded).
    let q_inside_near =
        QuadBez::new(Pt::new(0.0, 0.0), Pt::new(0.5, -1e-14), Pt::new(1.0, 1.0)).unwrap();
    assert!(q_inside_near.extrema_params().is_empty());

    // Quad whose derivative root is strictly outside [0, 1] beyond 1e-12 (e.g. t = -0.1) is ignored.
    let q_far_outside =
        QuadBez::new(Pt::new(0.0, 0.0), Pt::new(0.5, 0.1), Pt::new(1.0, 1.2)).unwrap();
    assert!(q_far_outside.extrema_params().is_empty());
    assert_aabb_approx(
        &q_far_outside.tight_bounds(),
        &Aabb::new(Pt::new(0.0, 0.0), Pt::new(1.0, 1.2)),
        1e-12,
        "far_outside_root",
    );
}

// ---------------------------------------------------------------------------
// 16. Derivative matches finite differences
// ---------------------------------------------------------------------------

#[test]
fn derivative_matches_central_finite_difference() {
    let h = 1e-6;
    let q = QuadBez::new(Pt::new(-1.5, 2.0), Pt::new(3.0, 7.5), Pt::new(4.2, -1.0)).unwrap();
    let c = CubicBez::new(
        Pt::new(-2.0, 1.0),
        Pt::new(1.5, -4.0),
        Pt::new(4.0, 6.0),
        Pt::new(7.5, -2.5),
    )
    .unwrap();

    for t in [0.1, 0.25, 0.5, 0.75, 0.9] {
        let qd = q.derivative(t);
        let qp = q.eval(t + h);
        let qm = q.eval(t - h);
        assert_approx(qd.x, (qp.x - qm.x) / (2.0 * h), 1e-7, "quad_fd_x");
        assert_approx(qd.y, (qp.y - qm.y) / (2.0 * h), 1e-7, "quad_fd_y");

        let cd = c.derivative(t);
        let cp = c.eval(t + h);
        let cm = c.eval(t - h);
        assert_approx(cd.x, (cp.x - cm.x) / (2.0 * h), 1e-7, "cubic_fd_x");
        assert_approx(cd.y, (cp.y - cm.y) / (2.0 * h), 1e-7, "cubic_fd_y");
    }
}

// ---------------------------------------------------------------------------
// 17. Reversed curve has identical tight bounds and mirrored extrema
// ---------------------------------------------------------------------------

#[test]
fn reversed_curve_invariance() {
    let q = QuadBez::new(Pt::new(0.0, 1.0), Pt::new(4.0, -5.0), Pt::new(2.0, 3.0)).unwrap();
    let q_rev = QuadBez::new(q.p2, q.p1, q.p0).unwrap();
    assert_aabb_approx(&q.tight_bounds(), &q_rev.tight_bounds(), 1e-12, "quad_rev");
    let e = q.extrema_params();
    let mut e_rev: Vec<f64> = q_rev
        .extrema_params()
        .into_iter()
        .map(|t| 1.0 - t)
        .collect();
    e_rev.sort_by(f64::total_cmp);
    assert_eq!(e.len(), e_rev.len());
    for (a, b) in e.iter().zip(e_rev.iter()) {
        assert_approx(*a, *b, 1e-12, "quad_rev_extrema");
    }

    let c = CubicBez::new(
        Pt::new(-1.0, 2.0),
        Pt::new(5.0, -6.0),
        Pt::new(-4.0, 7.0),
        Pt::new(3.0, 0.5),
    )
    .unwrap();
    let c_rev = CubicBez::new(c.p3, c.p2, c.p1, c.p0).unwrap();
    assert_aabb_approx(&c.tight_bounds(), &c_rev.tight_bounds(), 1e-12, "cubic_rev");
    let ce = c.extrema_params();
    let mut ce_rev: Vec<f64> = c_rev
        .extrema_params()
        .into_iter()
        .map(|t| 1.0 - t)
        .collect();
    ce_rev.sort_by(f64::total_cmp);
    assert_eq!(ce.len(), ce_rev.len());
    for (a, b) in ce.iter().zip(ce_rev.iter()) {
        assert_approx(*a, *b, 1e-12, "cubic_rev_extrema");
    }
}

// ---------------------------------------------------------------------------
// 18. Cubic with four distinct interior extrema (2 in x and 2 in y)
// ---------------------------------------------------------------------------

#[test]
fn cubic_four_distinct_interior_extrema() {
    // Asymmetric curve that loops/oscillates in both x and y with 2 x-roots and 2 y-roots.
    let c = CubicBez::new(
        Pt::new(0.0, 0.0),
        Pt::new(6.0, -5.0),
        Pt::new(-4.0, 7.0),
        Pt::new(1.0, 0.5),
    )
    .unwrap();

    let extrema = c.extrema_params();
    assert_eq!(
        extrema.len(),
        4,
        "expected 2 x-extrema and 2 y-extrema: {extrema:?}"
    );
    assert_valid_extrema_params(&extrema);

    let tight = c.tight_bounds();
    assert!(c.control_bounds().contains_aabb(&tight));
    assert_bounds_touch_cubic(&c, &tight, 1e-12);

    // Verify every extremum zeroes at least one derivative component.
    for &t in &extrema {
        let d = c.derivative(t);
        assert!(
            d.x.abs() < 1e-11 || d.y.abs() < 1e-11,
            "derivative at extremum t={t} did not vanish on either axis: {d:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// 19. Extreme coordinate scales (±1e308, ±f64::MAX, and subnormals)
// ---------------------------------------------------------------------------

#[test]
fn large_coordinate_quad_no_overflow() {
    // Worked example from review: raw differences d1 = p2 - p1 overflow f64.
    let s = 1.0e308;
    let q = QuadBez::new(Pt::new(0.0, 0.0), Pt::new(0.0, s), Pt::new(0.0, -s)).expect("finite");

    let extrema = q.extrema_params();
    assert_eq!(extrema.len(), 1);
    assert_approx(extrema[0], 1.0 / 3.0, 1e-12, "large_quad_t");

    let tight = q.tight_bounds();
    assert!(tight.is_finite());
    assert!(q.control_bounds().contains_aabb(&tight));
    assert_approx(tight.min.x, 0.0, 0.0, "large_quad_min_x");
    assert_approx(tight.max.x, 0.0, 0.0, "large_quad_max_x");
    assert_approx(tight.min.y, -s, 1e-12 * s, "large_quad_min_y");
    assert_approx(tight.max.y, s / 3.0, 1e-12 * s, "large_quad_max_y");
    assert!(
        tight.contains_point_eps(q.eval(1.0 / 3.0), 1e-12 * s),
        "eval(1/3) must lie inside tight bounds"
    );

    const SAMPLES: usize = 2000;
    for i in 0..=SAMPLES {
        let t = (i as f64) / (SAMPLES as f64);
        let p = q.eval(t);
        assert!(p.is_finite());
        assert!(
            tight.contains_point_eps(p, 1e-12 * s),
            "large quad at t={t}: point {p:?} outside tight bounds {tight:?}"
        );
    }

    // Also verify at the absolute finite boundary ±f64::MAX on both axes.
    let q_max = QuadBez::new(
        Pt::new(0.0, 0.0),
        Pt::new(f64::MAX, f64::MAX),
        Pt::new(-f64::MAX, -f64::MAX),
    )
    .expect("finite");
    let extrema_max = q_max.extrema_params();
    assert_eq!(extrema_max.len(), 1);
    assert_approx(extrema_max[0], 1.0 / 3.0, 1e-12, "f64_max_quad_t");
    let tight_max = q_max.tight_bounds();
    assert!(tight_max.is_finite());
    assert!(q_max.control_bounds().contains_aabb(&tight_max));
    assert_approx(
        tight_max.max.x,
        f64::MAX / 3.0,
        1e-12 * f64::MAX,
        "f64_max_quad_max_x",
    );
    assert_approx(
        tight_max.max.y,
        f64::MAX / 3.0,
        1e-12 * f64::MAX,
        "f64_max_quad_max_y",
    );
    for i in 0..=SAMPLES {
        let t = (i as f64) / (SAMPLES as f64);
        let p = q_max.eval(t);
        assert!(p.is_finite());
        assert!(
            tight_max.contains_point_eps(p, 1e-12 * f64::MAX),
            "f64::MAX quad at t={t}: point {p:?} outside tight bounds {tight_max:?}"
        );
    }
}

#[test]
fn large_coordinate_cubic_no_overflow() {
    // Symmetric cubic whose derivative coefficients (6*s, -6*s) overflow f64
    // starting around f64::MAX / 4, tested at both f64::MAX / 3, 1e308, and f64::MAX.
    for s in [f64::MAX / 3.0, 1.0e308, f64::MAX] {
        let c = CubicBez::new(
            Pt::new(0.0, 0.0),
            Pt::new(s, s),
            Pt::new(-s, s),
            Pt::new(0.0, 0.0),
        )
        .expect("finite");

        let extrema = c.extrema_params();
        assert_eq!(extrema.len(), 3, "scale={s:e}: extrema={extrema:?}");
        assert_valid_extrema_params(&extrema);

        let t1 = 0.5 - 3.0_f64.sqrt() / 6.0;
        let t2 = 0.5;
        let t3 = 0.5 + 3.0_f64.sqrt() / 6.0;
        assert_approx(extrema[0], t1, 1e-12, "large_cubic_t1");
        assert_approx(extrema[1], t2, 1e-12, "large_cubic_t2");
        assert_approx(extrema[2], t3, 1e-12, "large_cubic_t3");

        let tight = c.tight_bounds();
        assert!(tight.is_finite());
        assert!(c.control_bounds().contains_aabb(&tight));

        let expected_x = (3.0_f64.sqrt() / 6.0) * s;
        let expected_y = 0.75 * s;
        assert_approx(tight.min.x, -expected_x, 1e-12 * s, "large_cubic_min_x");
        assert_approx(tight.max.x, expected_x, 1e-12 * s, "large_cubic_max_x");
        assert_approx(tight.min.y, 0.0, 0.0, "large_cubic_min_y");
        assert_approx(tight.max.y, expected_y, 1e-12 * s, "large_cubic_max_y");

        const SAMPLES: usize = 2000;
        for i in 0..=SAMPLES {
            let t = (i as f64) / (SAMPLES as f64);
            let p = c.eval(t);
            assert!(p.is_finite());
            assert!(
                tight.contains_point_eps(p, 1e-12 * s),
                "large cubic (s={s:e}) at t={t}: point {p:?} outside tight bounds {tight:?}"
            );
        }
    }
}

#[test]
fn subnormal_coordinate_curves_preserve_extrema() {
    let s = 1.0e-320;

    let q = QuadBez::new(Pt::new(0.0, 0.0), Pt::new(0.0, s), Pt::new(0.0, -s)).expect("finite");
    let q_ext = q.extrema_params();
    assert_eq!(q_ext.len(), 1);
    assert_approx(q_ext[0], 1.0 / 3.0, 1e-12, "subnormal_quad_t");
    let q_tight = q.tight_bounds();
    assert!(q_tight.is_finite());
    assert!(q_tight.max.y > 0.0);

    let c = CubicBez::new(
        Pt::new(0.0, 0.0),
        Pt::new(s, s),
        Pt::new(-s, s),
        Pt::new(0.0, 0.0),
    )
    .expect("finite");
    let c_ext = c.extrema_params();
    assert_eq!(c_ext.len(), 3);
    assert_approx(c_ext[1], 0.5, 1e-12, "subnormal_cubic_t2");
    let c_tight = c.tight_bounds();
    assert!(c_tight.is_finite());
    assert!(c_tight.min.x < 0.0 && c_tight.max.x > 0.0 && c_tight.max.y > 0.0);
}
