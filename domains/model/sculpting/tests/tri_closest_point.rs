//! Comprehensive integration tests for `sculpt::tri_closest_point`.

use sculpt::tri_closest_point::{
    ClosestPoint, TriError, TriRegion, V3, barycentric, closest_point, point_in_triangle,
};

/// Deterministic linear congruential generator (Numerical Recipes constants).
struct Lcg(u64);

impl Lcg {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0
    }

    /// Uniform in `[-1.0, 1.0)`.
    fn next_signed(&mut self) -> f64 {
        let bits = self.next_u64() >> 11;
        let unit = bits as f64 / (1u64 << 53) as f64;
        2.0 * unit - 1.0
    }

    fn next_v3(&mut self, radius: f64) -> V3 {
        [
            self.next_signed() * radius,
            self.next_signed() * radius,
            self.next_signed() * radius,
        ]
    }
}

fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn add(a: V3, b: V3) -> V3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn mul(v: V3, s: f64) -> V3 {
    [v[0] * s, v[1] * s, v[2] * s]
}

fn dot(a: V3, b: V3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: V3, b: V3) -> V3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn dist_sq(a: V3, b: V3) -> f64 {
    let d = sub(a, b);
    dot(d, d)
}

fn combine(bary: [f64; 3], a: V3, b: V3, c: V3) -> V3 {
    [
        bary[0] * a[0] + bary[1] * b[0] + bary[2] * c[0],
        bary[0] * a[1] + bary[1] * b[1] + bary[2] * c[1],
        bary[0] * a[2] + bary[1] * b[2] + bary[2] * c[2],
    ]
}

fn assert_v3_near(actual: V3, expected: V3, tol: f64) {
    for i in 0..3 {
        let err = (actual[i] - expected[i]).abs();
        assert!(
            err <= tol,
            "coord {i} mismatch: actual={actual:?}, expected={expected:?}, err={err:e} > tol={tol:e}"
        );
    }
}

fn assert_closest_invariants(cp: &ClosestPoint, p: V3, a: V3, b: V3, c: V3, tol: f64) {
    for (i, &w) in cp.bary.iter().enumerate() {
        assert!(
            w.is_finite() && w >= 0.0,
            "bary[{i}] = {w} must be finite and >= 0 (cp={cp:?})"
        );
    }
    let sum = cp.bary[0] + cp.bary[1] + cp.bary[2];
    assert!(
        (sum - 1.0).abs() <= 1e-12,
        "bary sum {sum} differs from 1 by {:e}",
        (sum - 1.0).abs()
    );
    let reconstructed = combine(cp.bary, a, b, c);
    assert_v3_near(cp.point, reconstructed, tol);
    let expected_dist_sq = dist_sq(p, cp.point);
    assert!(
        (cp.dist_sq - expected_dist_sq).abs() <= tol * (1.0 + expected_dist_sq),
        "dist_sq mismatch: {} vs {}",
        cp.dist_sq,
        expected_dist_sq
    );
    assert!(cp.dist_sq >= 0.0);
}

// 1. Each vertex maps to standard basis barycentric e_i.
#[test]
fn vertices_map_to_basis_barycentrics() {
    let tris = [
        ([0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]),
        ([1.2, -3.4, 5.6], [4.1, 2.2, -1.7], [-2.5, 0.8, 3.9]),
    ];
    for (a, b, c) in tris {
        let ba = barycentric(a, a, b, c).unwrap();
        let bb = barycentric(b, a, b, c).unwrap();
        let bc = barycentric(c, a, b, c).unwrap();
        assert_v3_near(ba, [1.0, 0.0, 0.0], 1e-14);
        assert_v3_near(bb, [0.0, 1.0, 0.0], 1e-14);
        assert_v3_near(bc, [0.0, 0.0, 1.0], 1e-14);
    }
}

// 2. The centroid maps to (1/3, 1/3, 1/3) in both barycentric and closest_point.
#[test]
fn centroid_maps_to_one_third() {
    let a = [1.0, 2.0, -1.0];
    let b = [4.0, -1.0, 2.0];
    let c = [-2.0, 5.0, 3.0];
    let centroid = [
        (a[0] + b[0] + c[0]) / 3.0,
        (a[1] + b[1] + c[1]) / 3.0,
        (a[2] + b[2] + c[2]) / 3.0,
    ];
    let expected = [1.0 / 3.0, 1.0 / 3.0, 1.0 / 3.0];

    let bary = barycentric(centroid, a, b, c).unwrap();
    assert_v3_near(bary, expected, 1e-14);

    let cp = closest_point(centroid, a, b, c).unwrap();
    assert_eq!(cp.region, TriRegion::Face);
    assert_v3_near(cp.bary, expected, 1e-14);
    assert_v3_near(cp.point, centroid, 1e-14);
    assert!(cp.dist_sq <= 1e-28);
    assert_closest_invariants(&cp, centroid, a, b, c, 1e-13);
}

// 3. A point above or below the face projects orthogonally onto the face with exact distance.
#[test]
fn point_above_and_below_face_projects_with_exact_dist() {
    let a = [1.0, 0.0, 2.0];
    let b = [5.0, 1.0, 2.0];
    let c = [2.0, 4.0, 3.0];
    let n = cross(sub(b, a), sub(c, a));
    let n_len = dot(n, n).sqrt();
    let n_hat = mul(n, 1.0 / n_len);

    let target_bary = [0.2, 0.5, 0.3];
    let foot = combine(target_bary, a, b, c);

    for height in [3.75_f64, -2.25_f64] {
        let p = add(foot, mul(n_hat, height));

        let bary = barycentric(p, a, b, c).unwrap();
        assert_v3_near(bary, target_bary, 1e-12);

        let cp = closest_point(p, a, b, c).unwrap();
        assert_eq!(cp.region, TriRegion::Face);
        assert_v3_near(cp.bary, target_bary, 1e-12);
        assert_v3_near(cp.point, foot, 1e-12);
        assert!(
            (cp.dist_sq.sqrt() - height.abs()).abs() <= 1e-12,
            "dist {} vs expected {}",
            cp.dist_sq.sqrt(),
            height.abs()
        );
        assert_closest_invariants(&cp, p, a, b, c, 1e-12);
    }
}

// 4. All 7 Voronoi regions hit by hand-crafted points (both coplanar and elevated).
#[test]
fn all_seven_voronoi_regions_hit() {
    // Right triangle in XY plane: A=(0,0,0), B=(2,0,0), C=(0,2,0).
    let a = [0.0, 0.0, 0.0];
    let b = [2.0, 0.0, 0.0];
    let c = [0.0, 2.0, 0.0];

    let cases = [
        ([0.5, 0.5, 1.5], TriRegion::Face, [0.5, 0.5, 0.0]),
        ([1.0, -1.0, 0.5], TriRegion::EdgeAB, [1.0, 0.0, 0.0]),
        ([2.0, 2.0, -1.0], TriRegion::EdgeBC, [1.0, 1.0, 0.0]),
        ([-1.0, 1.0, 2.0], TriRegion::EdgeCA, [0.0, 1.0, 0.0]),
        ([-1.0, -1.0, 0.7], TriRegion::VertexA, a),
        ([3.0, -0.5, -0.3], TriRegion::VertexB, b),
        ([-0.5, 3.0, 1.2], TriRegion::VertexC, c),
    ];

    for (p, expected_region, expected_point) in cases {
        let cp = closest_point(p, a, b, c).unwrap();
        assert_eq!(cp.region, expected_region, "failed for p={p:?}");
        assert_v3_near(cp.point, expected_point, 1e-13);
        assert_closest_invariants(&cp, p, a, b, c, 1e-13);
    }
}

// 5. Closest point on every edge interior lies strictly on the segment and is orthogonal to it.
#[test]
fn edge_interior_closest_points_lie_on_segment() {
    let a = [1.0, -2.0, 0.5];
    let b = [4.0, 0.0, 1.5];
    let c = [2.0, 3.0, -1.0];
    let ab = sub(b, a);
    let bc = sub(c, b);
    let ca = sub(a, c);
    let n = cross(ab, sub(c, a));

    // Outward in-plane normals for each edge: edge × n.
    let out_ab = cross(ab, n);
    let out_bc = cross(bc, n);
    let out_ca = cross(ca, n);

    let edge_cases = [
        (a, b, out_ab, TriRegion::EdgeAB, 2usize),
        (b, c, out_bc, TriRegion::EdgeBC, 0usize),
        (c, a, out_ca, TriRegion::EdgeCA, 1usize),
    ];

    for (v0, v1, outward, expected_region, zero_bary_idx) in edge_cases {
        for &t in &[0.15, 0.5, 0.85] {
            let on_seg = add(mul(v0, 1.0 - t), mul(v1, t));
            let p = add(add(on_seg, mul(outward, 0.25)), mul(n, 0.1));
            let cp = closest_point(p, a, b, c).unwrap();

            assert_eq!(cp.region, expected_region);
            assert_eq!(cp.bary[zero_bary_idx], 0.0);
            assert_v3_near(cp.point, on_seg, 1e-12);
            // Residual (p - cp.point) must be orthogonal to edge direction (v1 - v0).
            let residual = sub(p, cp.point);
            let edge_vec = sub(v1, v0);
            assert!(
                dot(residual, edge_vec).abs() <= 1e-11,
                "residual not orthogonal to edge: dot={:e}",
                dot(residual, edge_vec)
            );
            assert_closest_invariants(&cp, p, a, b, c, 1e-12);
        }
    }
}

// 6. Vertex Voronoi regions return the exact vertex coordinates and exact basis barycentrics.
#[test]
fn vertex_regions_return_exact_vertices() {
    let a = [1.25, -2.5, 3.75];
    let b = [5.5, 1.0, -0.5];
    let c = [-1.0, 4.25, 2.0];

    // Push outward from each vertex along the bisector away from the two adjacent edges.
    let out_a = add(sub(a, b), sub(a, c));
    let out_b = add(sub(b, a), sub(b, c));
    let out_c = add(sub(c, a), sub(c, b));

    let cp_a = closest_point(add(a, out_a), a, b, c).unwrap();
    assert_eq!(cp_a.region, TriRegion::VertexA);
    assert_eq!(cp_a.point, a);
    assert_eq!(cp_a.bary, [1.0, 0.0, 0.0]);
    assert_closest_invariants(&cp_a, add(a, out_a), a, b, c, 1e-13);

    let cp_b = closest_point(add(b, out_b), a, b, c).unwrap();
    assert_eq!(cp_b.region, TriRegion::VertexB);
    assert_eq!(cp_b.point, b);
    assert_eq!(cp_b.bary, [0.0, 1.0, 0.0]);
    assert_closest_invariants(&cp_b, add(b, out_b), a, b, c, 1e-13);

    let cp_c = closest_point(add(c, out_c), a, b, c).unwrap();
    assert_eq!(cp_c.region, TriRegion::VertexC);
    assert_eq!(cp_c.point, c);
    assert_eq!(cp_c.bary, [0.0, 0.0, 1.0]);
    assert_closest_invariants(&cp_c, add(c, out_c), a, b, c, 1e-13);
}

// 7. Barycentrics sum to 1 (±1e-12) and reconstruct the orthogonal plane projection on 500 LCG points.
#[test]
fn barycentric_sum_and_projection_on_500_lcg_points() {
    let a = [-1.3, 0.7, 2.1];
    let b = [2.4, -0.9, 1.5];
    let c = [0.2, 3.1, -1.8];
    let ab = sub(b, a);
    let ac = sub(c, a);

    let mut rng = Lcg::new(0x5EED_2712_0001);
    for i in 0..500 {
        let p = rng.next_v3(20.0);
        let bary = barycentric(p, a, b, c).unwrap();
        let sum = bary[0] + bary[1] + bary[2];
        assert!(
            (sum - 1.0).abs() <= 1e-12,
            "sample {i}: bary sum = {sum}, err = {:e}",
            (sum - 1.0).abs()
        );

        // Residual (p - proj) must be perpendicular to the triangle plane.
        let proj = combine(bary, a, b, c);
        let res = sub(p, proj);
        assert!(
            dot(res, ab).abs() <= 1e-11,
            "sample {i}: residual dot ab = {:e}",
            dot(res, ab)
        );
        assert!(
            dot(res, ac).abs() <= 1e-11,
            "sample {i}: residual dot ac = {:e}",
            dot(res, ac)
        );
    }
}

// 8. Brute-force optimality check over 300 random points: closest_point dist <= every vertex,
//    dense edge sample, and dense interior sample.
#[test]
fn closest_point_brute_force_optimality_300_random_points() {
    let a = [0.5, -1.2, 0.8];
    let b = [3.7, 0.4, -0.6];
    let c = [-0.9, 2.6, 1.9];

    // Precompute dense reference samples: 3 vertices + 50 points/edge + interior lattice.
    let mut samples = Vec::new();
    samples.push(a);
    samples.push(b);
    samples.push(c);
    let edge_steps = 50;
    for k in 1..edge_steps {
        let t = k as f64 / edge_steps as f64;
        samples.push(combine([1.0 - t, t, 0.0], a, b, c));
        samples.push(combine([0.0, 1.0 - t, t], a, b, c));
        samples.push(combine([t, 0.0, 1.0 - t], a, b, c));
    }
    let grid = 16;
    for i in 1..grid {
        for j in 1..(grid - i) {
            let u = i as f64 / grid as f64;
            let v = j as f64 / grid as f64;
            let w = 1.0 - u - v;
            samples.push(combine([u, v, w], a, b, c));
        }
    }

    let mut rng = Lcg::new(0x5EED_2712_0002);
    for idx in 0..300 {
        let p = rng.next_v3(10.0);
        let cp = closest_point(p, a, b, c).unwrap();
        assert_closest_invariants(&cp, p, a, b, c, 1e-11);

        let tol = 1e-10 * (1.0 + cp.dist_sq);
        for &s in &samples {
            let sample_d2 = dist_sq(p, s);
            assert!(
                cp.dist_sq <= sample_d2 + tol,
                "sample {idx}: cp.dist_sq={} > brute_force_d2={} (p={p:?}, cp={cp:?}, s={s:?})",
                cp.dist_sq,
                sample_d2
            );
        }
    }
}

// 9. Translation invariance for barycentric and closest_point.
#[test]
fn translation_invariance() {
    let a = [0.5, 1.0, -0.5];
    let b = [2.5, -0.5, 1.0];
    let c = [-1.0, 2.0, 2.5];
    let offset = [1_234.5, -5_678.25, 9_012.75];

    let a_t = add(a, offset);
    let b_t = add(b, offset);
    let c_t = add(c, offset);

    let mut rng = Lcg::new(0x5EED_2712_0003);
    for _ in 0..50 {
        let p = rng.next_v3(6.0);
        let p_t = add(p, offset);

        let b0 = barycentric(p, a, b, c).unwrap();
        let b1 = barycentric(p_t, a_t, b_t, c_t).unwrap();
        assert_v3_near(b1, b0, 1e-10);

        let cp0 = closest_point(p, a, b, c).unwrap();
        let cp1 = closest_point(p_t, a_t, b_t, c_t).unwrap();
        assert_eq!(cp1.region, cp0.region);
        assert_v3_near(cp1.bary, cp0.bary, 1e-10);
        assert_v3_near(cp1.point, add(cp0.point, offset), 1e-9);
        assert!((cp1.dist_sq - cp0.dist_sq).abs() <= 1e-9 * (1.0 + cp0.dist_sq));
    }
}

// 10. Uniform-scale invariance of barycentrics and scaled equivalence of closest_point.
#[test]
fn uniform_scale_invariance() {
    let a = [0.3, -0.7, 1.1];
    let b = [1.8, 0.9, -0.4];
    let c = [-0.6, 1.5, 0.8];

    let mut rng = Lcg::new(0x5EED_2712_0004);
    let points: Vec<V3> = (0..40).map(|_| rng.next_v3(5.0)).collect();

    for &s in &[1e-3, 0.25, 7.5, 1e4] {
        let a_s = mul(a, s);
        let b_s = mul(b, s);
        let c_s = mul(c, s);

        for &p in &points {
            let p_s = mul(p, s);
            let bary0 = barycentric(p, a, b, c).unwrap();
            let bary1 = barycentric(p_s, a_s, b_s, c_s).unwrap();
            assert_v3_near(bary1, bary0, 1e-12);

            let cp0 = closest_point(p, a, b, c).unwrap();
            let cp1 = closest_point(p_s, a_s, b_s, c_s).unwrap();
            assert_eq!(cp1.region, cp0.region);
            assert_v3_near(cp1.bary, cp0.bary, 1e-12);
            assert_v3_near(cp1.point, mul(cp0.point, s), 1e-11 * s);
            let expected_d2 = cp0.dist_sq * s * s;
            assert!(
                (cp1.dist_sq - expected_d2).abs() <= 1e-11 * (1.0 + expected_d2),
                "scale={s}: dist_sq {} vs {}",
                cp1.dist_sq,
                expected_d2
            );
        }
    }
}

// 11. point_in_triangle: interior true, exterior false, and on-edge / near-edge with eps.
#[test]
fn point_in_triangle_interior_exterior_and_eps() {
    let a = [0.0, 0.0, 0.0];
    let b = [1.0, 0.0, 0.0];
    let c = [0.0, 1.0, 0.0];

    // Strictly interior.
    assert!(point_in_triangle([0.25, 0.25, 0.0], a, b, c, 0.0).unwrap());
    // Vertices.
    assert!(point_in_triangle(a, a, b, c, 0.0).unwrap());
    assert!(point_in_triangle(b, a, b, c, 0.0).unwrap());
    assert!(point_in_triangle(c, a, b, c, 0.0).unwrap());
    // Exactly on edge AB.
    assert!(point_in_triangle([0.5, 0.0, 0.0], a, b, c, 0.0).unwrap());
    // Clearly outside across each edge.
    assert!(!point_in_triangle([0.5, -0.1, 0.0], a, b, c, 1e-6).unwrap());
    assert!(!point_in_triangle([-0.1, 0.5, 0.0], a, b, c, 1e-6).unwrap());
    assert!(!point_in_triangle([0.6, 0.6, 0.0], a, b, c, 1e-6).unwrap());

    // Barely outside edge AB by 5e-7 in barycentric coordinate w = -5e-7.
    let near_edge = [0.5, -5e-7, 0.0];
    assert!(!point_in_triangle(near_edge, a, b, c, 0.0).unwrap());
    assert!(!point_in_triangle(near_edge, a, b, c, 1e-7).unwrap());
    assert!(point_in_triangle(near_edge, a, b, c, 1e-6).unwrap());
}

// 12. Collinear triangles (exact and below 1e-24 * scale^4 threshold) are rejected.
#[test]
fn collinear_triangle_rejected() {
    let a = [0.0, 0.0, 0.0];
    let b = [2.0, 4.0, 6.0];
    let c = [5.0, 10.0, 15.0];
    let p = [1.0, 2.0, 3.0];

    assert!(matches!(
        barycentric(p, a, b, c),
        Err(TriError::Degenerate { area2 }) if area2 == 0.0
    ));
    assert!(matches!(
        closest_point(p, a, b, c),
        Err(TriError::Degenerate { area2 }) if area2 == 0.0
    ));
    assert!(matches!(
        point_in_triangle(p, a, b, c, 1e-9),
        Err(TriError::Degenerate { area2 }) if area2 == 0.0
    ));

    // Nearly collinear: scale = 1.0, height = 1e-13 => |n|² = 1e-26 < 1e-24 * 1^4.
    let a2 = [0.0, 0.0, 0.0];
    let b2 = [1.0, 0.0, 0.0];
    let c2 = [0.5, 1e-13, 0.0];
    assert!(matches!(
        barycentric([0.5, 0.0, 0.0], a2, b2, c2),
        Err(TriError::Degenerate { area2 }) if area2 > 0.0 && area2 < 1e-12
    ));
    assert!(matches!(
        closest_point([0.5, 0.0, 0.0], a2, b2, c2),
        Err(TriError::Degenerate { .. })
    ));
}

// 13. Coincident vertices (two equal or all three equal) are rejected.
#[test]
fn coincident_vertices_rejected() {
    let v0 = [1.0, 2.0, 3.0];
    let v1 = [4.0, 5.0, 6.0];
    let p = [0.0, 0.0, 0.0];

    let degenerate_cases = [
        (v0, v0, v1), // a == b
        (v0, v1, v1), // b == c
        (v0, v1, v0), // a == c
        (v0, v0, v0), // a == b == c
    ];

    for (a, b, c) in degenerate_cases {
        assert!(matches!(
            barycentric(p, a, b, c),
            Err(TriError::Degenerate { area2 }) if area2 == 0.0
        ));
        assert!(matches!(
            closest_point(p, a, b, c),
            Err(TriError::Degenerate { area2 }) if area2 == 0.0
        ));
        assert!(matches!(
            point_in_triangle(p, a, b, c, 1e-9),
            Err(TriError::Degenerate { area2 }) if area2 == 0.0
        ));
    }
}

// 14. NaN and +/-Inf inputs are rejected across all arguments and functions.
#[test]
fn non_finite_inputs_rejected() {
    let a = [0.0, 0.0, 0.0];
    let b = [1.0, 0.0, 0.0];
    let c = [0.0, 1.0, 0.0];
    let p = [0.25, 0.25, 0.0];

    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let bad_v = [bad, 0.0, 0.0];
        let bad_v_y = [0.0, bad, 0.0];
        let bad_v_z = [0.0, 0.0, bad];

        for &bv in &[bad_v, bad_v_y, bad_v_z] {
            assert_eq!(barycentric(bv, a, b, c), Err(TriError::NonFinite));
            assert_eq!(barycentric(p, bv, b, c), Err(TriError::NonFinite));
            assert_eq!(barycentric(p, a, bv, c), Err(TriError::NonFinite));
            assert_eq!(barycentric(p, a, b, bv), Err(TriError::NonFinite));

            assert_eq!(closest_point(bv, a, b, c), Err(TriError::NonFinite));
            assert_eq!(closest_point(p, bv, b, c), Err(TriError::NonFinite));
            assert_eq!(closest_point(p, a, bv, c), Err(TriError::NonFinite));
            assert_eq!(closest_point(p, a, b, bv), Err(TriError::NonFinite));

            assert_eq!(
                point_in_triangle(bv, a, b, c, 1e-9),
                Err(TriError::NonFinite)
            );
        }

        assert_eq!(point_in_triangle(p, a, b, c, bad), Err(TriError::NonFinite));
    }
}

// 15. Very small but valid triangle (1e-6 scale) is accepted and accurate.
#[test]
fn very_small_valid_triangle_1e_6_scale_accepted() {
    let s = 1e-6;
    let a = [0.0, 0.0, 0.0];
    let b = [s, 0.0, 0.0];
    let c = [0.0, s, 0.0];

    let centroid = [s / 3.0, s / 3.0, 0.0];
    let bary = barycentric(centroid, a, b, c).unwrap();
    assert_v3_near(bary, [1.0 / 3.0, 1.0 / 3.0, 1.0 / 3.0], 1e-12);
    assert!(point_in_triangle(centroid, a, b, c, 0.0).unwrap());

    // Above face.
    let p_face = [0.25 * s, 0.25 * s, 2.0 * s];
    let cp_face = closest_point(p_face, a, b, c).unwrap();
    assert_eq!(cp_face.region, TriRegion::Face);
    assert_v3_near(cp_face.bary, [0.5, 0.25, 0.25], 1e-12);
    assert_v3_near(cp_face.point, [0.25 * s, 0.25 * s, 0.0], 1e-18);
    assert!((cp_face.dist_sq - 4.0 * s * s).abs() <= 1e-24);

    // Outside edge AB.
    let p_edge = [0.5 * s, -s, 0.0];
    let cp_edge = closest_point(p_edge, a, b, c).unwrap();
    assert_eq!(cp_edge.region, TriRegion::EdgeAB);
    assert_v3_near(cp_edge.bary, [0.5, 0.5, 0.0], 1e-12);
    assert_v3_near(cp_edge.point, [0.5 * s, 0.0, 0.0], 1e-18);
    assert!((cp_edge.dist_sq - s * s).abs() <= 1e-24);

    // Outside vertex C.
    let p_vc = [-0.5 * s, 2.0 * s, 0.0];
    let cp_vc = closest_point(p_vc, a, b, c).unwrap();
    assert_eq!(cp_vc.region, TriRegion::VertexC);
    assert_eq!(cp_vc.point, c);
}

// 16. Determinism: repeated calls produce bit-identical results.
#[test]
fn determinism_bit_identical() {
    let a = [1.1, -2.3, 0.7];
    let b = [-0.4, 3.2, -1.9];
    let c = [2.8, 0.5, 4.1];

    let mut rng = Lcg::new(0x5EED_2712_0005);
    let queries: Vec<V3> = (0..100).map(|_| rng.next_v3(8.0)).collect();

    #[derive(Debug, PartialEq, Eq)]
    struct QueryBits {
        bary: [u64; 3],
        point: [u64; 3],
        cp_bary: [u64; 3],
        region: TriRegion,
        dist_sq: u64,
        inside: bool,
    }

    let run = || -> Vec<QueryBits> {
        queries
            .iter()
            .map(|&p| {
                let b_res = barycentric(p, a, b, c).unwrap();
                let cp = closest_point(p, a, b, c).unwrap();
                let inside = point_in_triangle(p, a, b, c, 1e-9).unwrap();
                QueryBits {
                    bary: b_res.map(f64::to_bits),
                    point: cp.point.map(f64::to_bits),
                    cp_bary: cp.bary.map(f64::to_bits),
                    region: cp.region,
                    dist_sq: cp.dist_sq.to_bits(),
                    inside,
                }
            })
            .collect()
    };

    let first = run();
    let second = run();
    assert_eq!(first, second);
}

// 17. Obtuse triangle: Voronoi regions still partition space accurately and achieve global minimum.
#[test]
fn obtuse_triangle_all_regions_and_optimality() {
    // Wide obtuse angle at B: A=(0,0,0), B=(1,0.2,0), C=(2,0,0).
    let a = [0.0, 0.0, 0.0];
    let b = [1.0, 0.2, 0.0];
    let c = [2.0, 0.0, 0.0];

    let cp_b = closest_point([1.0, 1.0, 0.0], a, b, c).unwrap();
    assert_eq!(cp_b.region, TriRegion::VertexB);
    assert_eq!(cp_b.point, b);

    let cp_ca = closest_point([1.0, -1.0, 0.0], a, b, c).unwrap();
    assert_eq!(cp_ca.region, TriRegion::EdgeCA);
    assert_v3_near(cp_ca.point, [1.0, 0.0, 0.0], 1e-13);

    let cp_face = closest_point([1.0, 0.1, 2.0], a, b, c).unwrap();
    assert_eq!(cp_face.region, TriRegion::Face);
    assert_v3_near(cp_face.point, [1.0, 0.1, 0.0], 1e-13);
    assert!((cp_face.dist_sq - 4.0).abs() <= 1e-13);

    let cp_ab = closest_point([0.4, 0.5, 0.0], a, b, c).unwrap();
    assert_eq!(cp_ab.region, TriRegion::EdgeAB);
    assert_closest_invariants(&cp_ab, [0.4, 0.5, 0.0], a, b, c, 1e-13);

    let cp_bc = closest_point([1.6, 0.5, 0.0], a, b, c).unwrap();
    assert_eq!(cp_bc.region, TriRegion::EdgeBC);
    assert_closest_invariants(&cp_bc, [1.6, 0.5, 0.0], a, b, c, 1e-13);
}

// 18. Cyclic vertex permutation preserves geometry, closest point, dist_sq, and permutes bary/region.
#[test]
fn cyclic_vertex_permutation_consistency() {
    let a = [0.4, -1.1, 2.3];
    let b = [2.9, 0.7, -0.8];
    let c = [-1.5, 2.2, 1.4];

    let remap_region = |r: TriRegion| match r {
        TriRegion::Face => TriRegion::Face,
        TriRegion::VertexA => TriRegion::VertexC,
        TriRegion::VertexB => TriRegion::VertexA,
        TriRegion::VertexC => TriRegion::VertexB,
        TriRegion::EdgeAB => TriRegion::EdgeCA,
        TriRegion::EdgeBC => TriRegion::EdgeAB,
        TriRegion::EdgeCA => TriRegion::EdgeBC,
    };

    let mut rng = Lcg::new(0x5EED_2712_0006);
    for _ in 0..100 {
        let p = rng.next_v3(7.0);
        let b_abc = barycentric(p, a, b, c).unwrap();
        let b_bca = barycentric(p, b, c, a).unwrap();
        assert_v3_near(b_bca, [b_abc[1], b_abc[2], b_abc[0]], 1e-12);

        let cp_abc = closest_point(p, a, b, c).unwrap();
        let cp_bca = closest_point(p, b, c, a).unwrap();
        assert_eq!(cp_bca.region, remap_region(cp_abc.region));
        assert_v3_near(cp_bca.point, cp_abc.point, 1e-12);
        assert_v3_near(
            cp_bca.bary,
            [cp_abc.bary[1], cp_abc.bary[2], cp_abc.bary[0]],
            1e-12,
        );
        assert!((cp_bca.dist_sq - cp_abc.dist_sq).abs() <= 1e-11 * (1.0 + cp_abc.dist_sq));
    }
}

// 19. Slender but valid triangle well above threshold (sin(theta) = 1e-9, |n|^2 = 1e-18 > 1e-24)
//     does not suffer Gram determinant cancellation.
#[test]
fn slender_valid_triangle_above_threshold_accurate() {
    let a = [0.0, 0.0, 0.0];
    let b = [1.0, 0.0, 0.0];
    let c = [1.0, 1e-9, 0.0];

    let mid_bc = [1.0, 0.5e-9, 0.0];
    let bary = barycentric(mid_bc, a, b, c).unwrap();
    assert_v3_near(bary, [0.0, 0.5, 0.5], 1e-12);

    let centroid = [2.0 / 3.0, 1e-9 / 3.0, 0.0];
    let bary_c = barycentric(centroid, a, b, c).unwrap();
    assert_v3_near(bary_c, [1.0 / 3.0, 1.0 / 3.0, 1.0 / 3.0], 1e-12);

    let cp = closest_point([0.5, 0.25e-9, 1.0], a, b, c).unwrap();
    assert_closest_invariants(&cp, [0.5, 0.25e-9, 1.0], a, b, c, 1e-12);
    assert!((cp.dist_sq - 1.0).abs() <= 1e-12);
}

// 20. Large-scale triangle (1e6 scale) works cleanly without overflow or precision loss.
#[test]
fn large_scale_triangle_1e6_accepted() {
    let s = 1e6;
    let a = [0.0, 0.0, 0.0];
    let b = [s, 0.0, 0.0];
    let c = [0.0, s, 0.0];

    let p = [0.25 * s, 0.25 * s, 0.5 * s];
    let bary = barycentric(p, a, b, c).unwrap();
    assert_v3_near(bary, [0.5, 0.25, 0.25], 1e-12);

    let cp = closest_point(p, a, b, c).unwrap();
    assert_eq!(cp.region, TriRegion::Face);
    assert_v3_near(cp.bary, [0.5, 0.25, 0.25], 1e-12);
    assert_v3_near(cp.point, [0.25 * s, 0.25 * s, 0.0], 1e-6);
    assert!((cp.dist_sq - 0.25 * s * s).abs() <= 1e-6 * s);
}

// 21. Points on exact vertices return VertexA/B/C with dist_sq == 0.
#[test]
fn exact_vertex_queries_return_zero_distance() {
    let a = [1.0, 2.0, 3.0];
    let b = [4.0, -1.0, 2.0];
    let c = [-2.0, 3.0, 5.0];

    for (p, expected_region, expected_bary) in [
        (a, TriRegion::VertexA, [1.0, 0.0, 0.0]),
        (b, TriRegion::VertexB, [0.0, 1.0, 0.0]),
        (c, TriRegion::VertexC, [0.0, 0.0, 1.0]),
    ] {
        let cp = closest_point(p, a, b, c).unwrap();
        assert_eq!(cp.region, expected_region);
        assert_eq!(cp.point, p);
        assert_eq!(cp.bary, expected_bary);
        assert_eq!(cp.dist_sq, 0.0);
    }
}

// 22. Points on exact edge midpoints return EdgeAB/BC/CA with dist_sq == 0.
#[test]
fn exact_edge_midpoints_return_edge_regions() {
    let a = [0.0, 0.0, 0.0];
    let b = [2.0, 0.0, 0.0];
    let c = [0.0, 2.0, 0.0];

    let mid_ab = [1.0, 0.0, 0.0];
    let mid_bc = [1.0, 1.0, 0.0];
    let mid_ca = [0.0, 1.0, 0.0];

    let cp_ab = closest_point(mid_ab, a, b, c).unwrap();
    assert_eq!(cp_ab.region, TriRegion::EdgeAB);
    assert_v3_near(cp_ab.bary, [0.5, 0.5, 0.0], 1e-14);
    assert_eq!(cp_ab.dist_sq, 0.0);

    let cp_bc = closest_point(mid_bc, a, b, c).unwrap();
    assert_eq!(cp_bc.region, TriRegion::EdgeBC);
    assert_v3_near(cp_bc.bary, [0.0, 0.5, 0.5], 1e-14);
    assert_eq!(cp_bc.dist_sq, 0.0);

    let cp_ca = closest_point(mid_ca, a, b, c).unwrap();
    assert_eq!(cp_ca.region, TriRegion::EdgeCA);
    assert_v3_near(cp_ca.bary, [0.5, 0.0, 0.5], 1e-14);
    assert_eq!(cp_ca.dist_sq, 0.0);
}

// 23. point_in_triangle works on tilted 3D triangles and agrees with barycentric signs.
#[test]
fn point_in_triangle_tilted_3d_consistency() {
    let a = [1.5, -0.5, 2.0];
    let b = [3.0, 2.5, -1.0];
    let c = [-1.0, 1.0, 3.5];

    let mut rng = Lcg::new(0x5EED_2712_0007);
    let eps = 1e-9;
    for _ in 0..200 {
        let p = rng.next_v3(5.0);
        let bary = barycentric(p, a, b, c).unwrap();
        let expected = bary[0] >= -eps && bary[1] >= -eps && bary[2] >= -eps;
        let actual = point_in_triangle(p, a, b, c, eps).unwrap();
        assert_eq!(actual, expected);
    }
}

// 24. TriError Display and std::error::Error implementations are human-readable and non-empty.
#[test]
fn tri_error_display_and_std_error() {
    let e1: &dyn std::error::Error = &TriError::NonFinite;
    assert!(!e1.to_string().is_empty());

    let e2 = TriError::Degenerate { area2: 1e-20 };
    let e2_dyn: &dyn std::error::Error = &e2;
    let msg = e2_dyn.to_string();
    assert!(msg.contains("degenerate"), "unexpected message: {msg}");
}
