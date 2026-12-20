use sculpt::tri_quality::{QualityError, TriQuality, is_degenerate, mesh_report, triangle_quality};

fn assert_close(actual: f64, expected: f64, tol: f64, label: &str) {
    assert!(
        actual.is_finite() && (actual - expected).abs() <= tol,
        "{label}: expected {expected:?} (+/- {tol:e}), got {actual:?} (diff {:e})",
        (actual - expected).abs()
    );
}

fn assert_no_nan(q: &TriQuality) {
    assert!(!q.area.is_nan(), "area is NaN");
    assert!(!q.min_angle_deg.is_nan(), "min_angle_deg is NaN");
    assert!(!q.max_angle_deg.is_nan(), "max_angle_deg is NaN");
    assert!(!q.aspect_ratio.is_nan(), "aspect_ratio is NaN");
    assert!(!q.radius_ratio.is_nan(), "radius_ratio is NaN");
    assert!(!q.edge_ratio.is_nan(), "edge_ratio is NaN");
}

struct Lcg(u64);

impl Lcg {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0
    }

    /// Deterministic uniform value in `[-1.0, 1.0)`.
    fn next_signed(&mut self) -> f64 {
        let bits = self.next_u64() >> 11;
        let unit = (bits as f64) / ((1u64 << 53) as f64);
        unit * 2.0 - 1.0
    }

    fn next_point(&mut self, scale: f64) -> [f64; 3] {
        [
            self.next_signed() * scale,
            self.next_signed() * scale,
            self.next_signed() * scale,
        ]
    }
}

fn equilateral(side: f64) -> ([f64; 3], [f64; 3], [f64; 3]) {
    (
        [0.0, 0.0, 0.0],
        [side, 0.0, 0.0],
        [0.5 * side, 0.5 * 3.0_f64.sqrt() * side, 0.0],
    )
}

fn vec_sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn vec_dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn vec_cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn vec_norm(v: [f64; 3]) -> f64 {
    vec_dot(v, v).sqrt()
}

fn direct_angle_deg(u: [f64; 3], v: [f64; 3]) -> f64 {
    vec_norm(vec_cross(u, v)).atan2(vec_dot(u, v)).to_degrees()
}

/// Rotate point `p` around unit axis `k` by `theta` radians (Rodrigues' formula).
fn rotate_axis_angle(p: [f64; 3], axis: [f64; 3], theta: f64) -> [f64; 3] {
    let n = vec_norm(axis);
    let k = [axis[0] / n, axis[1] / n, axis[2] / n];
    let c = theta.cos();
    let s = theta.sin();
    let kxp = vec_cross(k, p);
    let kdp = vec_dot(k, p);
    [
        p[0] * c + kxp[0] * s + k[0] * kdp * (1.0 - c),
        p[1] * c + kxp[1] * s + k[1] * kdp * (1.0 - c),
        p[2] * c + kxp[2] * s + k[2] * kdp * (1.0 - c),
    ]
}

#[test]
fn equilateral_triangle_metrics() {
    let (a, b, c) = equilateral(1.0);
    let q = triangle_quality(a, b, c).expect("equilateral should succeed");
    assert_no_nan(&q);
    assert_close(q.area, 3.0_f64.sqrt() / 4.0, 1e-14, "area");
    assert_close(q.min_angle_deg, 60.0, 1e-12, "min_angle");
    assert_close(q.max_angle_deg, 60.0, 1e-12, "max_angle");
    assert_close(q.aspect_ratio, 1.0, 1e-14, "aspect_ratio");
    assert_close(q.radius_ratio, 1.0, 1e-14, "radius_ratio");
    assert_close(q.edge_ratio, 1.0, 1e-14, "edge_ratio");
    assert!(!is_degenerate(&q, 1e-12));
}

#[test]
fn right_isosceles_known_values() {
    let a = [0.0, 0.0, 0.0];
    let b = [1.0, 0.0, 0.0];
    let c = [0.0, 1.0, 0.0];
    let q = triangle_quality(a, b, c).expect("right isosceles should succeed");
    assert_no_nan(&q);

    let sqrt2 = 2.0_f64.sqrt();
    let expected_radius_ratio = 2.0 * (sqrt2 - 1.0);
    let expected_aspect_ratio = (sqrt2 + 1.0) / 3.0_f64.sqrt();

    assert_close(q.area, 0.5, 1e-15, "area");
    assert_close(q.min_angle_deg, 45.0, 1e-12, "min_angle");
    assert_close(q.max_angle_deg, 90.0, 1e-12, "max_angle");
    assert_close(q.radius_ratio, expected_radius_ratio, 1e-14, "radius_ratio");
    assert_close(q.aspect_ratio, expected_aspect_ratio, 1e-14, "aspect_ratio");
    assert_close(q.edge_ratio, sqrt2, 1e-14, "edge_ratio");
    assert!(!is_degenerate(&q, 1e-12));
}

#[test]
fn triangle_30_60_90_known_values() {
    let sqrt3 = 3.0_f64.sqrt();
    let a = [0.0, 0.0, 0.0];
    let b = [sqrt3, 0.0, 0.0];
    let c = [0.0, 1.0, 0.0];
    let q = triangle_quality(a, b, c).expect("30-60-90 should succeed");
    assert_no_nan(&q);

    assert_close(q.area, sqrt3 / 2.0, 1e-14, "area");
    assert_close(q.min_angle_deg, 30.0, 1e-12, "min_angle");
    assert_close(q.max_angle_deg, 90.0, 1e-12, "max_angle");
    assert_close(q.radius_ratio, sqrt3 - 1.0, 1e-14, "radius_ratio");
    assert_close(q.aspect_ratio, 1.0 + 1.0 / sqrt3, 1e-14, "aspect_ratio");
    assert_close(q.edge_ratio, 2.0, 1e-14, "edge_ratio");
}

#[test]
fn obtuse_120_30_30_known_values() {
    let sqrt3 = 3.0_f64.sqrt();
    let a = [0.0, 0.0, 0.0];
    let b = [1.0, 0.0, 0.0];
    let c = [-0.5, 0.5 * sqrt3, 0.0];
    let q = triangle_quality(a, b, c).expect("120-30-30 should succeed");
    assert_no_nan(&q);

    // Sides: 1, 1, sqrt(3); area = sqrt(3)/4; r_in = sqrt(3)/(2*(2+sqrt(3))); R_circ = 1.
    let r_in = sqrt3 / (2.0 * (2.0 + sqrt3));
    let expected_rr = 2.0 * r_in;
    let expected_ar = sqrt3 / (2.0 * sqrt3 * r_in);

    assert_close(q.area, sqrt3 / 4.0, 1e-14, "area");
    assert_close(q.min_angle_deg, 30.0, 1e-12, "min_angle");
    assert_close(q.max_angle_deg, 120.0, 1e-12, "max_angle");
    assert_close(q.radius_ratio, expected_rr, 1e-14, "radius_ratio");
    assert_close(q.aspect_ratio, expected_ar, 1e-14, "aspect_ratio");
    assert_close(q.edge_ratio, sqrt3, 1e-14, "edge_ratio");
}

#[test]
fn needle_triangles_approach_zero_quality() {
    let widths = [1e-1, 1e-2, 1e-4, 1e-6, 1e-9];
    let mut prev_rr = 1.0;
    let mut prev_ar = 1.0;

    for &w in &widths {
        let q = triangle_quality([0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [1.0, w, 0.0])
            .expect("needle should succeed");
        assert_no_nan(&q);
        assert!(q.radius_ratio > 0.0 && q.radius_ratio < prev_rr);
        assert!(q.aspect_ratio.is_finite() && q.aspect_ratio > prev_ar);
        assert!(q.min_angle_deg > 0.0 && q.min_angle_deg < 10.0);
        assert_close(q.max_angle_deg, 90.0, 1e-6, "needle right angle");
        prev_rr = q.radius_ratio;
        prev_ar = q.aspect_ratio;
    }
    assert!(prev_rr < 1e-8, "needle radius_ratio should approach 0");
}

#[test]
fn cap_triangles_approach_zero_quality() {
    let heights = [1e-1, 1e-2, 1e-4, 1e-6, 1e-8];
    let mut prev_rr = 1.0;
    let mut prev_max_ang = 60.0;

    for &h in &heights {
        let q = triangle_quality([0.0, 0.0, 0.0], [0.5, h, 0.0], [1.0, 0.0, 0.0])
            .expect("cap should succeed");
        assert_no_nan(&q);
        assert!(q.radius_ratio > 0.0 && q.radius_ratio < prev_rr);
        assert!(q.max_angle_deg > prev_max_ang && q.max_angle_deg < 180.0);
        assert!(q.min_angle_deg > 0.0);
        assert!(q.aspect_ratio.is_finite());
        prev_rr = q.radius_ratio;
        prev_max_ang = q.max_angle_deg;
    }
    assert!(prev_rr < 1e-14, "cap radius_ratio should approach 0");
    assert!(prev_max_ang > 179.999, "cap max angle should approach 180");
}

#[test]
fn collinear_degenerate_axis_and_3d_no_nan() {
    let cases = [
        ([0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [2.0, 0.0, 0.0], 2.0),
        ([0.0, 0.0, 0.0], [1.0, 1.0, 1.0], [4.0, 4.0, 4.0], 4.0),
        ([0.1, 0.2, 0.3], [0.4, 0.8, 1.2], [0.7, 1.4, 2.1], 2.0),
        (
            [0.1, 0.2, 0.3],
            [0.1 + 0.3 * 1.7, 0.2 - 0.3 * 2.3, 0.3 + 0.3 * 0.7],
            [0.1 + 1.7, 0.2 - 2.3, 0.3 + 0.7],
            1.0 / 0.3,
        ),
    ];

    for (i, &(a, b, c, expected_er)) in cases.iter().enumerate() {
        let q = triangle_quality(a, b, c).expect("collinear should return Ok");
        assert_no_nan(&q);
        assert_eq!(q.area, 0.0, "case {i} area");
        assert_eq!(q.radius_ratio, 0.0, "case {i} radius_ratio");
        assert!(
            q.aspect_ratio.is_infinite() && q.aspect_ratio.is_sign_positive(),
            "case {i} aspect_ratio should be +inf"
        );
        assert_eq!(q.min_angle_deg, 0.0, "case {i} min_angle_deg");
        assert_eq!(q.max_angle_deg, 180.0, "case {i} max_angle_deg");
        assert_close(q.edge_ratio, expected_er, 1e-12, "collinear edge_ratio");
        assert!(is_degenerate(&q, 1e-12));
        assert!(is_degenerate(&q, 0.0));
    }
}

#[test]
fn coincident_vertices_degenerate_no_nan() {
    // Two vertices coincide.
    let q2 = triangle_quality([1.0, 2.0, 3.0], [1.0, 2.0, 3.0], [4.0, 6.0, 3.0])
        .expect("two coincident vertices should return Ok");
    assert_no_nan(&q2);
    assert_eq!(q2.area, 0.0);
    assert_eq!(q2.radius_ratio, 0.0);
    assert!(q2.aspect_ratio.is_infinite() && q2.aspect_ratio.is_sign_positive());
    assert!(q2.edge_ratio.is_infinite() && q2.edge_ratio.is_sign_positive());
    assert_eq!(q2.min_angle_deg, 0.0);
    assert_eq!(q2.max_angle_deg, 180.0);
    assert!(is_degenerate(&q2, 0.0));

    // All three vertices coincide.
    let q3 = triangle_quality([5.0, -2.0, 1.0], [5.0, -2.0, 1.0], [5.0, -2.0, 1.0])
        .expect("all coincident vertices should return Ok");
    assert_no_nan(&q3);
    assert_eq!(q3.area, 0.0);
    assert_eq!(q3.radius_ratio, 0.0);
    assert!(q3.aspect_ratio.is_infinite() && q3.aspect_ratio.is_sign_positive());
    assert!(q3.edge_ratio.is_infinite() && q3.edge_ratio.is_sign_positive());
    assert_eq!(q3.min_angle_deg, 0.0);
    assert_eq!(q3.max_angle_deg, 180.0);
    assert!(is_degenerate(&q3, 0.0));
}

#[test]
fn tiny_area_below_threshold_is_degenerate() {
    // Tiny equilateral with side 1e-155 -> area ~ 4.33e-311 <= 1e-300.
    let (a, b, c) = equilateral(1e-155);
    let q_tiny = triangle_quality(a, b, c).expect("tiny triangle should return Ok");
    assert_no_nan(&q_tiny);
    assert!(q_tiny.area <= 1e-300);
    assert_eq!(q_tiny.radius_ratio, 0.0);
    assert!(q_tiny.aspect_ratio.is_infinite() && q_tiny.aspect_ratio.is_sign_positive());
    assert!(is_degenerate(&q_tiny, 0.0));

    // Extremely flat triangle with height 1e-305 -> area <= 1e-300 and collinear.
    let q_flat = triangle_quality([0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.5, 1e-305, 0.0])
        .expect("flat triangle should return Ok");
    assert_no_nan(&q_flat);
    assert_eq!(q_flat.radius_ratio, 0.0);
    assert!(q_flat.aspect_ratio.is_infinite() && q_flat.aspect_ratio.is_sign_positive());
    assert_eq!(q_flat.min_angle_deg, 0.0);
    assert_eq!(q_flat.max_angle_deg, 180.0);
    assert!(is_degenerate(&q_flat, 0.0));
}

#[test]
fn angle_sum_180_over_random_lcg_triangles() {
    let mut rng = Lcg::new(0x5EED_C0DE_2812_0001);
    for idx in 0..500 {
        let a = rng.next_point(10.0);
        let b = rng.next_point(10.0);
        let c = rng.next_point(10.0);
        let q = triangle_quality(a, b, c).expect("random finite triangle should succeed");
        assert_no_nan(&q);

        // Compute the three angles independently to verify sum = 180 deg and min/max agreement.
        let ang_a = direct_angle_deg(vec_sub(b, a), vec_sub(c, a));
        let ang_b = direct_angle_deg(vec_sub(c, b), vec_sub(a, b));
        let ang_c = direct_angle_deg(vec_sub(a, c), vec_sub(b, c));
        let mut angles = [ang_a, ang_b, ang_c];
        angles.sort_by(f64::total_cmp);

        assert_close(angles[0] + angles[1] + angles[2], 180.0, 1e-11, "angle sum");
        assert_close(q.min_angle_deg, angles[0], 1e-11, "min angle");
        assert_close(q.max_angle_deg, angles[2], 1e-11, "max angle");

        // Implied middle angle from TriQuality alone satisfies min <= mid <= max and sums to 180.
        let mid = 180.0 - q.min_angle_deg - q.max_angle_deg;
        assert!(
            mid + 1e-11 >= q.min_angle_deg && mid - 1e-11 <= q.max_angle_deg,
            "tri {idx}: implied mid {mid} outside [{}, {}]",
            q.min_angle_deg,
            q.max_angle_deg
        );
        assert!(q.radius_ratio >= 0.0 && q.radius_ratio <= 1.0);
        assert!(q.aspect_ratio >= 1.0);
        assert!(q.edge_ratio >= 1.0);
    }
}

#[test]
fn translation_invariance() {
    let a = [0.25, -1.5, 0.75];
    let b = [2.75, 0.5, -0.25];
    let c = [-0.5, 3.0, 1.25];
    let base = triangle_quality(a, b, c).unwrap();

    for offset in [
        [100.0, -250.0, 75.0],
        [-1e4, 2.5e4, -3.5e4],
        [0.123, 0.456, 0.789],
    ] {
        let ta = [a[0] + offset[0], a[1] + offset[1], a[2] + offset[2]];
        let tb = [b[0] + offset[0], b[1] + offset[1], b[2] + offset[2]];
        let tc = [c[0] + offset[0], c[1] + offset[1], c[2] + offset[2]];
        let q = triangle_quality(ta, tb, tc).unwrap();

        assert_close(q.area, base.area, 1e-10, "translated area");
        assert_close(q.min_angle_deg, base.min_angle_deg, 1e-10, "translated min");
        assert_close(q.max_angle_deg, base.max_angle_deg, 1e-10, "translated max");
        assert_close(q.aspect_ratio, base.aspect_ratio, 1e-10, "translated ar");
        assert_close(q.radius_ratio, base.radius_ratio, 1e-10, "translated rr");
        assert_close(q.edge_ratio, base.edge_ratio, 1e-10, "translated er");
    }
}

#[test]
fn rotation_and_reflection_invariance() {
    let a = [0.3, -0.7, 1.1];
    let b = [2.4, 0.2, -0.6];
    let c = [-0.8, 1.9, 0.5];
    let base = triangle_quality(a, b, c).unwrap();

    let axes_angles = [
        ([1.0, 0.0, 0.0], 0.7),
        ([0.0, 1.0, 0.0], 1.9),
        ([1.0, 2.0, -3.0], 2.45),
        ([-2.0, 0.5, 1.5], -1.23),
    ];

    for &(axis, theta) in &axes_angles {
        let ra = rotate_axis_angle(a, axis, theta);
        let rb = rotate_axis_angle(b, axis, theta);
        let rc = rotate_axis_angle(c, axis, theta);
        let q = triangle_quality(ra, rb, rc).unwrap();

        assert_close(q.area, base.area, 1e-13, "rotated area");
        assert_close(q.min_angle_deg, base.min_angle_deg, 1e-11, "rotated min");
        assert_close(q.max_angle_deg, base.max_angle_deg, 1e-11, "rotated max");
        assert_close(q.aspect_ratio, base.aspect_ratio, 1e-13, "rotated ar");
        assert_close(q.radius_ratio, base.radius_ratio, 1e-13, "rotated rr");
        assert_close(q.edge_ratio, base.edge_ratio, 1e-13, "rotated er");
    }

    // Reflection across YZ plane (negate x).
    let q_ref = triangle_quality(
        [-a[0], a[1], a[2]],
        [-b[0], b[1], b[2]],
        [-c[0], c[1], c[2]],
    )
    .unwrap();
    assert_close(q_ref.area, base.area, 1e-14, "reflected area");
    assert_close(
        q_ref.min_angle_deg,
        base.min_angle_deg,
        1e-12,
        "reflected min",
    );
    assert_close(
        q_ref.max_angle_deg,
        base.max_angle_deg,
        1e-12,
        "reflected max",
    );
    assert_close(q_ref.aspect_ratio, base.aspect_ratio, 1e-14, "reflected ar");
    assert_close(q_ref.radius_ratio, base.radius_ratio, 1e-14, "reflected rr");
    assert_close(q_ref.edge_ratio, base.edge_ratio, 1e-14, "reflected er");
}

#[test]
fn uniform_scale_invariance() {
    let a = [0.0, 0.0, 0.0];
    let b = [1.5, 0.25, -0.5];
    let c = [0.4, 2.1, 0.9];
    let base = triangle_quality(a, b, c).unwrap();

    for &s in &[1e-6, 1e-3, 0.25, 7.5, 1e3, 1e6] {
        let sa = [a[0] * s, a[1] * s, a[2] * s];
        let sb = [b[0] * s, b[1] * s, b[2] * s];
        let sc = [c[0] * s, c[1] * s, c[2] * s];
        let q = triangle_quality(sa, sb, sc).unwrap();

        let rel_area_err = (q.area - base.area * s * s).abs() / (base.area * s * s);
        assert!(
            rel_area_err < 1e-13,
            "scale {s}: rel_area_err={rel_area_err:e}"
        );
        assert_close(q.min_angle_deg, base.min_angle_deg, 1e-11, "scaled min");
        assert_close(q.max_angle_deg, base.max_angle_deg, 1e-11, "scaled max");
        assert_close(q.aspect_ratio, base.aspect_ratio, 1e-13, "scaled ar");
        assert_close(q.radius_ratio, base.radius_ratio, 1e-13, "scaled rr");
        assert_close(q.edge_ratio, base.edge_ratio, 1e-13, "scaled er");
    }
}

#[test]
fn vertex_permutation_invariance() {
    let v = [[0.2, 0.1, -0.3], [1.9, -0.4, 0.8], [-0.5, 1.7, 0.6]];
    let base = triangle_quality(v[0], v[1], v[2]).unwrap();
    let perms = [
        [0, 1, 2],
        [0, 2, 1],
        [1, 0, 2],
        [1, 2, 0],
        [2, 0, 1],
        [2, 1, 0],
    ];
    for p in perms {
        let q = triangle_quality(v[p[0]], v[p[1]], v[p[2]]).unwrap();
        assert_close(q.area, base.area, 1e-14, "perm area");
        assert_close(q.min_angle_deg, base.min_angle_deg, 1e-12, "perm min");
        assert_close(q.max_angle_deg, base.max_angle_deg, 1e-12, "perm max");
        assert_close(q.aspect_ratio, base.aspect_ratio, 1e-14, "perm ar");
        assert_close(q.radius_ratio, base.radius_ratio, 1e-14, "perm rr");
        assert_close(q.edge_ratio, base.edge_ratio, 1e-14, "perm er");
    }
}

#[test]
fn edge_ratio_known_triangles() {
    // 3-4-5 right triangle -> edge_ratio = 5 / 3.
    let q345 = triangle_quality([0.0, 0.0, 0.0], [3.0, 0.0, 0.0], [0.0, 4.0, 0.0]).unwrap();
    assert_close(q345.edge_ratio, 5.0 / 3.0, 1e-14, "3-4-5 edge_ratio");
    assert_close(q345.area, 6.0, 1e-14, "3-4-5 area");

    // 5-12-13 right triangle -> edge_ratio = 13 / 5.
    let q51213 = triangle_quality([0.0, 0.0, 0.0], [5.0, 0.0, 0.0], [0.0, 12.0, 0.0]).unwrap();
    assert_close(q51213.edge_ratio, 13.0 / 5.0, 1e-14, "5-12-13 edge_ratio");

    // Elongated triangle with base 0.01 and legs ~ 10.0 -> edge_ratio ~ 1000.
    let q_long = triangle_quality([0.0, 0.0, 0.0], [0.01, 0.0, 0.0], [0.005, 10.0, 0.0]).unwrap();
    let expected = (10.0_f64.hypot(0.005)) / 0.01;
    assert_close(q_long.edge_ratio, expected, 1e-11, "long edge_ratio");
}

#[test]
fn is_degenerate_threshold_and_fail_closed() {
    let q = triangle_quality([0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]).unwrap();
    assert_eq!(q.area, 0.5);

    assert!(!is_degenerate(&q, 0.0));
    assert!(!is_degenerate(&q, 0.499_999));
    assert!(is_degenerate(&q, 0.5));
    assert!(is_degenerate(&q, 1.0));

    // Non-finite eps_area fails closed without panicking.
    assert!(is_degenerate(&q, f64::NAN));
    assert!(is_degenerate(&q, f64::INFINITY));
    assert!(is_degenerate(&q, f64::NEG_INFINITY));

    // Manually crafted non-finite TriQuality fails closed.
    let bad = TriQuality {
        area: f64::NAN,
        ..q
    };
    assert!(is_degenerate(&bad, 0.0));
}

#[test]
fn mesh_report_counts_mean_min_and_histogram() {
    let (e0, e1, e2) = equilateral(1.0);
    let sqrt3 = 3.0_f64.sqrt();
    let positions = vec![
        // Tri 0: equilateral -> radius_ratio = 1.0 (bin 9)
        e0,
        e1,
        e2,
        // Tri 1: right isosceles -> radius_ratio = 2*(sqrt(2)-1) ~= 0.8284 (bin 8)
        [0.0, 0.0, 1.0],
        [1.0, 0.0, 1.0],
        [0.0, 1.0, 1.0],
        // Tri 2: 30-60-90 -> radius_ratio = sqrt(3)-1 ~= 0.7321 (bin 7)
        [0.0, 0.0, 2.0],
        [sqrt3, 0.0, 2.0],
        [0.0, 1.0, 2.0],
        // Tri 3: collinear degenerate -> radius_ratio = 0.0 (bin 0)
        [0.0, 0.0, 3.0],
        [1.0, 0.0, 3.0],
        [2.0, 0.0, 3.0],
    ];
    let tris = vec![[0, 1, 2], [3, 4, 5], [6, 7, 8], [9, 10, 11]];

    let report = mesh_report(&positions, &tris, 1e-12).expect("valid mesh should succeed");
    assert_eq!(report.count, 4);
    assert_eq!(report.degenerate, 1);
    assert_eq!(report.worst_index, Some(3));
    assert_eq!(report.min_radius_ratio, 0.0);

    let expected_mean = (1.0 + 2.0 * (2.0_f64.sqrt() - 1.0) + (sqrt3 - 1.0) + 0.0) / 4.0;
    assert_close(report.mean_radius_ratio, expected_mean, 1e-14, "mean_rr");

    assert_eq!(report.histogram, [1, 0, 0, 0, 0, 0, 0, 1, 1, 1]);
    let hist_sum: usize = report.histogram.iter().sum();
    assert_eq!(hist_sum, report.count);
}

#[test]
fn mesh_report_histogram_all_ten_bins_and_sum() {
    // Isosceles triangles (0,0,0), (1,0,0), (0.5, h, 0) sweep radius_ratio continuously from 0 to 1
    // as h goes from 0 to sqrt(3)/2. Sample densely and verify all 10 bins are populated and sum == count.
    let h_eq = 0.5 * 3.0_f64.sqrt();
    let mut positions = Vec::new();
    let mut tris = Vec::new();

    let steps = 200usize;
    for i in 0..=steps {
        let t = (i as f64) / (steps as f64);
        let h = h_eq * t;
        let base = positions.len() as u32;
        positions.push([0.0, 0.0, 0.0]);
        positions.push([1.0, 0.0, 0.0]);
        positions.push([0.5, h, 0.0]);
        tris.push([base, base + 1, base + 2]);
    }

    let report = mesh_report(&positions, &tris, 1e-12).unwrap();
    assert_eq!(report.count, steps + 1);
    assert_eq!(report.degenerate, 1); // i = 0 has h = 0 (collinear)
    assert_eq!(report.worst_index, Some(0));
    assert_eq!(report.min_radius_ratio, 0.0);

    let hist_sum: usize = report.histogram.iter().sum();
    assert_eq!(hist_sum, report.count);
    for (bin, &cnt) in report.histogram.iter().enumerate() {
        assert!(cnt > 0, "expected bin {bin} to be populated");
    }
}

#[test]
fn mesh_report_worst_index_tie_break_lowest_index() {
    let (e0, e1, e2) = equilateral(1.0);
    // Identical right-isosceles triangles at indices 1, 3, and 4 (equilateral at 0 and 2).
    let positions = vec![
        e0,
        e1,
        e2,
        [0.0, 0.0, 1.0],
        [1.0, 0.0, 1.0],
        [0.0, 1.0, 1.0],
    ];
    let tris = vec![
        [0, 1, 2], // equilateral (1.0)
        [3, 4, 5], // right isosceles (~0.8284) -- lowest worst index!
        [0, 1, 2], // equilateral (1.0)
        [3, 4, 5], // right isosceles (tied)
        [3, 4, 5], // right isosceles (tied)
    ];

    let report = mesh_report(&positions, &tris, 1e-12).unwrap();
    assert_eq!(report.count, 5);
    assert_eq!(report.degenerate, 0);
    assert_eq!(report.worst_index, Some(1));

    // Also test tie-breaking among multiple degenerate triangles (radius_ratio == 0.0).
    let deg_positions = vec![
        e0,
        e1,
        e2,
        [0.0, 0.0, 0.0],
        [1.0, 0.0, 0.0],
        [2.0, 0.0, 0.0],
    ];
    let deg_tris = vec![
        [0, 1, 2], // equilateral
        [0, 1, 2], // equilateral
        [3, 4, 5], // degenerate -- index 2 wins tie!
        [3, 4, 5], // degenerate -- index 3
        [3, 3, 3], // degenerate -- index 4
    ];
    let deg_report = mesh_report(&deg_positions, &deg_tris, 1e-12).unwrap();
    assert_eq!(deg_report.degenerate, 3);
    assert_eq!(deg_report.worst_index, Some(2));
    assert_eq!(deg_report.min_radius_ratio, 0.0);
}

#[test]
fn mesh_report_repeated_vertex_index_treated_as_degenerate() {
    let (e0, e1, e2) = equilateral(1.0);
    let positions = vec![e0, e1, e2];
    let tris = vec![[0, 1, 2], [0, 0, 1]];

    let report = mesh_report(&positions, &tris, 1e-12).unwrap();
    assert_eq!(report.count, 2);
    assert_eq!(report.degenerate, 1);
    assert_eq!(report.worst_index, Some(1));
    assert_eq!(report.min_radius_ratio, 0.0);
    assert_close(report.mean_radius_ratio, 0.5, 1e-14, "mean_rr");
    assert_eq!(report.histogram[0], 1);
    assert_eq!(report.histogram[9], 1);
}

#[test]
fn error_non_finite_triangle_quality_indices() {
    let ok = [0.0, 0.0, 0.0];
    let ok2 = [1.0, 0.0, 0.0];
    let ok3 = [0.0, 1.0, 0.0];

    for bad_val in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        for axis in 0..3 {
            let mut v = ok;
            v[axis] = bad_val;
            assert_eq!(
                triangle_quality(v, ok2, ok3),
                Err(QualityError::NonFinite { index: 0 })
            );
            assert_eq!(
                triangle_quality(ok, v, ok3),
                Err(QualityError::NonFinite { index: 1 })
            );
            assert_eq!(
                triangle_quality(ok, ok2, v),
                Err(QualityError::NonFinite { index: 2 })
            );
        }
    }

    // Verify Display and std::error::Error implementation.
    let err: Box<dyn std::error::Error> = Box::new(QualityError::NonFinite { index: 2 });
    assert!(err.to_string().contains('2'));
}

#[test]
fn error_non_finite_mesh_report_vertex_index() {
    let positions = vec![
        [0.0, 0.0, 0.0],
        [1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.0, f64::NAN, 0.0],
    ];
    let tris = vec![[0, 1, 2]];
    assert_eq!(
        mesh_report(&positions, &tris, 1e-12),
        Err(QualityError::NonFinite { index: 3 })
    );

    let inf_positions = vec![
        [0.0, 0.0, 0.0],
        [f64::NEG_INFINITY, 0.0, 0.0],
        [0.0, 1.0, 0.0],
    ];
    assert_eq!(
        mesh_report(&inf_positions, &tris, 1e-12),
        Err(QualityError::NonFinite { index: 1 })
    );

    // Overflowing area / edge lengths with finite coords also fails closed with vertex index.
    let huge_positions = vec![[0.0, 0.0, 0.0], [1e308, 0.0, 0.0], [-1e308, 1e308, 0.0]];
    let err = mesh_report(&huge_positions, &[[0, 1, 2]], 1e-12).unwrap_err();
    assert!(matches!(err, QualityError::NonFinite { index } if index < 3));
}

#[test]
fn error_index_out_of_bounds_mesh_report() {
    let positions = vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];

    assert_eq!(
        mesh_report(&positions, &[[0, 1, 2], [0, 1, 3]], 1e-12),
        Err(QualityError::IndexOutOfBounds { tri: 1 })
    );

    assert_eq!(
        mesh_report(&positions, &[[u32::MAX, 0, 1]], 1e-12),
        Err(QualityError::IndexOutOfBounds { tri: 0 })
    );

    // Empty positions with non-empty tris gives IndexOutOfBounds { tri: 0 }.
    assert_eq!(
        mesh_report(&[], &[[0, 1, 2]], 1e-12),
        Err(QualityError::IndexOutOfBounds { tri: 0 })
    );

    let msg = QualityError::IndexOutOfBounds { tri: 7 }.to_string();
    assert!(msg.contains('7'));
}

#[test]
fn error_empty_mesh() {
    assert_eq!(mesh_report(&[], &[], 1e-12), Err(QualityError::EmptyMesh));

    let positions = vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
    assert_eq!(
        mesh_report(&positions, &[], 1e-12),
        Err(QualityError::EmptyMesh)
    );

    let msg = QualityError::EmptyMesh.to_string();
    assert!(!msg.is_empty());
}

#[test]
fn determinism_single_and_mesh_report() {
    let mut rng = Lcg::new(0xDEAD_BEEF_CAFE_2812);
    let mut positions = Vec::with_capacity(120);
    for _ in 0..120 {
        positions.push(rng.next_point(5.0));
    }
    let mut tris = Vec::with_capacity(80);
    for i in 0..80 {
        let a = ((i * 3) % 120) as u32;
        let b = ((i * 3 + 1) % 120) as u32;
        let c = ((i * 3 + 2) % 120) as u32;
        tris.push([a, b, c]);
    }

    let first_tri = triangle_quality(positions[0], positions[1], positions[2]).unwrap();
    let first_report = mesh_report(&positions, &tris, 1e-12).unwrap();

    for _ in 0..10 {
        let repeat_tri = triangle_quality(positions[0], positions[1], positions[2]).unwrap();
        let repeat_report = mesh_report(&positions, &tris, 1e-12).unwrap();
        assert_eq!(repeat_tri, first_tri);
        assert_eq!(repeat_report, first_report);
    }

    let hist_sum: usize = first_report.histogram.iter().sum();
    assert_eq!(hist_sum, first_report.count);
    assert!(first_report.worst_index.is_some());
}
