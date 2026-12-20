use std::f64::consts::TAU;
use std::time::Instant;

use adaptive_render::bounding_sphere::{Sphere, SphereError, V3, minimal, ritter, sphere_from};

/// Deterministic 64-bit LCG for test point generation.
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

    /// Uniform float in `[0.0, 1.0)`.
    fn next_unit(&mut self) -> f64 {
        ((self.next_u64() >> 11) as f64) * (1.0 / ((1_u64 << 53) as f64))
    }

    /// Uniform float in `[-1.0, 1.0)`.
    fn next_signed(&mut self) -> f64 {
        2.0 * self.next_unit() - 1.0
    }

    /// Uniform point on the unit sphere surface.
    fn next_on_unit_sphere(&mut self) -> V3 {
        let z = self.next_signed();
        let phi = self.next_unit() * TAU;
        let r_xy = (1.0 - z * z).max(0.0).sqrt();
        V3::new(r_xy * phi.cos(), r_xy * phi.sin(), z)
    }

    /// Uniform point inside the unit ball (rejection sampling).
    fn next_in_unit_ball(&mut self) -> V3 {
        loop {
            let p = V3::new(self.next_signed(), self.next_signed(), self.next_signed());
            if p.x * p.x + p.y * p.y + p.z * p.z <= 1.0 {
                return p;
            }
        }
    }

    fn shuffle<T>(&mut self, slice: &mut [T]) {
        for i in (1..slice.len()).rev() {
            let j = ((self.next_u64() >> 32) % (i as u64 + 1)) as usize;
            slice.swap(i, j);
        }
    }
}

fn assert_all_contained(sphere: &Sphere, points: &[V3]) {
    let eps = sphere.radius * 1e-9 + 1e-12;
    for (idx, &p) in points.iter().enumerate() {
        let d = sphere.center.distance(p);
        assert!(
            d <= sphere.radius * (1.0 + 1e-9) + 1e-12,
            "point {idx} ({p:?}) outside sphere {sphere:?}: dist={d}"
        );
        assert!(
            sphere.contains(p, eps),
            "Sphere::contains returned false for point {idx} ({p:?})"
        );
    }
}

fn assert_v3_near(actual: V3, expected: V3, tol: f64) {
    let d = actual.distance(expected);
    assert!(
        d <= tol,
        "V3 mismatch: actual={actual:?}, expected={expected:?}, dist={d}, tol={tol}"
    );
}

fn assert_f64_near(actual: f64, expected: f64, tol: f64) {
    let diff = (actual - expected).abs();
    assert!(
        diff <= tol,
        "f64 mismatch: actual={actual}, expected={expected}, diff={diff}, tol={tol}"
    );
}

#[test]
fn single_point() {
    let p = V3::new(3.5, -2.25, 7.125);
    let m = minimal(&[p]).expect("minimal on single point");
    let r = ritter(&[p]).expect("ritter on single point");

    assert_v3_near(m.center, p, 1e-12);
    assert_f64_near(m.radius, 0.0, 1e-12);
    assert_v3_near(r.center, p, 1e-12);
    assert_f64_near(r.radius, 0.0, 1e-12);
    assert!(m.contains(p, 0.0));
}

#[test]
fn two_points() {
    let a = V3::new(-2.0, 1.0, 3.0);
    let b = V3::new(4.0, -3.0, 7.0);
    let expected_center = V3::new(1.0, -1.0, 5.0);
    let expected_radius = 0.5 * a.distance(b);

    let m = minimal(&[a, b]).expect("minimal on two points");
    let r = ritter(&[a, b]).expect("ritter on two points");

    assert_v3_near(m.center, expected_center, 1e-12);
    assert_f64_near(m.radius, expected_radius, 1e-12);
    assert_v3_near(r.center, expected_center, 1e-12);
    assert_f64_near(r.radius, expected_radius, 1e-12);
    assert_all_contained(&m, &[a, b]);
}

#[test]
fn equilateral_triangle_circumcircle() {
    let side = 2.0;
    let h = side * 3.0_f64.sqrt() / 2.0;
    let pts = [
        V3::new(0.0, 0.0, 1.5),
        V3::new(side, 0.0, 1.5),
        V3::new(side * 0.5, h, 1.5),
    ];
    let expected_center = V3::new(side * 0.5, h / 3.0, 1.5);
    let expected_radius = side / 3.0_f64.sqrt();

    let m = minimal(&pts).expect("minimal on equilateral triangle");
    assert_v3_near(m.center, expected_center, 1e-11);
    assert_f64_near(m.radius, expected_radius, 1e-11);
    assert_all_contained(&m, &pts);

    // Direct circumsphere matches as well.
    let s = sphere_from(&pts).expect("sphere_from equilateral triangle");
    assert_v3_near(s.center, expected_center, 1e-11);
    assert_f64_near(s.radius, expected_radius, 1e-11);
}

#[test]
fn obtuse_triangle_uses_longest_edge_diameter_not_circumcircle() {
    // Obtuse angle at (0, 0.5, 0); longest edge is (-4, 0, 0) to (4, 0, 0).
    let pts = [
        V3::new(-4.0, 0.0, 0.0),
        V3::new(4.0, 0.0, 0.0),
        V3::new(0.0, 0.5, 0.0),
    ];
    let circum = sphere_from(&pts).expect("circumsphere of obtuse triangle exists");
    // Circumradius of this obtuse triangle is (16 + 0.25) / (2 * 0.5) = 16.25.
    assert!(circum.radius > 16.0, "expected large circumradius");

    // Minimal sphere must be the diameter of the longest edge: center (0,0,0), radius 4.0.
    let m = minimal(&pts).expect("minimal on obtuse triangle");
    assert_v3_near(m.center, V3::new(0.0, 0.0, 0.0), 1e-11);
    assert_f64_near(m.radius, 4.0, 1e-11);
    assert!(m.radius < circum.radius);
    assert_all_contained(&m, &pts);
}

#[test]
fn regular_tetrahedron() {
    // Vertices of a regular tetrahedron inscribed in cube [-1, 1]^3: edge = 2 * sqrt(2).
    let pts = [
        V3::new(1.0, 1.0, 1.0),
        V3::new(1.0, -1.0, -1.0),
        V3::new(-1.0, 1.0, -1.0),
        V3::new(-1.0, -1.0, 1.0),
    ];
    let edge = pts[0].distance(pts[1]);
    let expected_radius = edge * 6.0_f64.sqrt() / 4.0; // == sqrt(3)

    let m = minimal(&pts).expect("minimal on regular tetrahedron");
    assert_v3_near(m.center, V3::new(0.0, 0.0, 0.0), 1e-11);
    assert_f64_near(m.radius, expected_radius, 1e-11);
    assert_all_contained(&m, &pts);

    let s = sphere_from(&pts).expect("sphere_from regular tetrahedron");
    assert_v3_near(s.center, V3::new(0.0, 0.0, 0.0), 1e-11);
    assert_f64_near(s.radius, expected_radius, 1e-11);
}

#[test]
fn cube_corners() {
    let side = 4.0;
    let half = side * 0.5;
    let mut pts = Vec::with_capacity(8);
    for &sx in &[-half, half] {
        for &sy in &[-half, half] {
            for &sz in &[-half, half] {
                pts.push(V3::new(sx, sy, sz));
            }
        }
    }
    let expected_radius = 3.0_f64.sqrt() * 0.5 * side;

    let m = minimal(&pts).expect("minimal on cube corners");
    assert_v3_near(m.center, V3::new(0.0, 0.0, 0.0), 1e-11);
    assert_f64_near(m.radius, expected_radius, 1e-11);
    assert_all_contained(&m, &pts);
}

#[test]
fn octahedron() {
    let r_true = 3.5;
    let pts = [
        V3::new(r_true, 0.0, 0.0),
        V3::new(-r_true, 0.0, 0.0),
        V3::new(0.0, r_true, 0.0),
        V3::new(0.0, -r_true, 0.0),
        V3::new(0.0, 0.0, r_true),
        V3::new(0.0, 0.0, -r_true),
    ];

    let m = minimal(&pts).expect("minimal on octahedron");
    assert_v3_near(m.center, V3::new(0.0, 0.0, 0.0), 1e-11);
    assert_f64_near(m.radius, r_true, 1e-11);
    assert_all_contained(&m, &pts);
}

#[test]
fn points_on_sphere_surface_seeded_lcg() {
    let mut rng = Lcg::new(0x1234_5678_9ABC_DEF0);
    let true_center = V3::new(-3.25, 5.5, 1.75);
    let true_radius = 4.2;

    let mut pts: Vec<V3> = (0..500)
        .map(|_| {
            let dir = rng.next_on_unit_sphere();
            V3::new(
                true_center.x + true_radius * dir.x,
                true_center.y + true_radius * dir.y,
                true_center.z + true_radius * dir.z,
            )
        })
        .collect();
    // Include antipodal pole pairs to ensure the full sphere is uniquely determined.
    pts.push(V3::new(
        true_center.x + true_radius,
        true_center.y,
        true_center.z,
    ));
    pts.push(V3::new(
        true_center.x - true_radius,
        true_center.y,
        true_center.z,
    ));

    let m = minimal(&pts).expect("minimal on sphere surface");
    assert_v3_near(m.center, true_center, 1e-9);
    assert_f64_near(m.radius, true_radius, 1e-9);
    assert_all_contained(&m, &pts);
}

#[test]
fn points_inside_unit_ball_plus_four_on_surface() {
    let mut rng = Lcg::new(0xCAFE_BABE_DEAD_BEEF);
    // 500 points strictly inside a ball of radius 0.85, plus 4 regular-tetrahedron vertices
    // on the unit sphere surface (radius 1.0).
    let mut pts: Vec<V3> = (0..500)
        .map(|_| {
            let p = rng.next_in_unit_ball();
            V3::new(p.x * 0.85, p.y * 0.85, p.z * 0.85)
        })
        .collect();

    let inv_sqrt3 = 1.0 / 3.0_f64.sqrt();
    pts.push(V3::new(inv_sqrt3, inv_sqrt3, inv_sqrt3));
    pts.push(V3::new(inv_sqrt3, -inv_sqrt3, -inv_sqrt3));
    pts.push(V3::new(-inv_sqrt3, inv_sqrt3, -inv_sqrt3));
    pts.push(V3::new(-inv_sqrt3, -inv_sqrt3, inv_sqrt3));

    let m = minimal(&pts).expect("minimal on unit ball + 4 surface points");
    assert_v3_near(m.center, V3::new(0.0, 0.0, 0.0), 1e-10);
    assert_f64_near(m.radius, 1.0, 1e-10);
    assert_all_contained(&m, &pts);
}

#[test]
fn collinear_set() {
    let dir = V3::new(1.0, 2.0, -3.0);
    let origin = V3::new(-5.0, 4.0, 2.0);
    let pts: Vec<V3> = (-20..=30)
        .map(|t| {
            let tf = t as f64 * 0.25;
            V3::new(
                origin.x + tf * dir.x,
                origin.y + tf * dir.y,
                origin.z + tf * dir.z,
            )
        })
        .collect();

    let first = pts[0];
    let last = *pts.last().unwrap();
    let expected_center = V3::new(
        0.5 * (first.x + last.x),
        0.5 * (first.y + last.y),
        0.5 * (first.z + last.z),
    );
    let expected_radius = 0.5 * first.distance(last);

    let m = minimal(&pts).expect("minimal on collinear set");
    assert_v3_near(m.center, expected_center, 1e-10);
    assert_f64_near(m.radius, expected_radius, 1e-10);
    assert_all_contained(&m, &pts);
}

#[test]
fn coplanar_grid() {
    // 11x11 coplanar grid in the tilted plane z = 2*x - y + 3.
    let mut pts = Vec::with_capacity(121);
    for ix in -5..=5 {
        for iy in -5..=5 {
            let x = ix as f64;
            let y = iy as f64;
            let z = 2.0 * x - y + 3.0;
            pts.push(V3::new(x, y, z));
        }
    }
    let expected_center = V3::new(0.0, 0.0, 3.0);
    // Farthest corners are (±5, ∓5, ±15 + 3): dx=5, dy=-5, dz=15 -> sqrt(25+25+225) = sqrt(275).
    let expected_radius = 275.0_f64.sqrt();

    let m = minimal(&pts).expect("minimal on coplanar grid");
    assert_v3_near(m.center, expected_center, 1e-10);
    assert_f64_near(m.radius, expected_radius, 1e-10);
    assert_all_contained(&m, &pts);
}

#[test]
fn duplicates_and_all_identical() {
    // All points identical -> radius 0.
    let p = V3::new(-1.25, 2.5, -3.75);
    let identical = vec![p; 64];
    let m_id = minimal(&identical).expect("minimal on all identical");
    let r_id = ritter(&identical).expect("ritter on all identical");
    assert_v3_near(m_id.center, p, 1e-12);
    assert_f64_near(m_id.radius, 0.0, 1e-12);
    assert_v3_near(r_id.center, p, 1e-12);
    assert_f64_near(r_id.radius, 0.0, 1e-12);

    // Duplicate-heavy point cloud (tetrahedron vertices repeated many times).
    let base = [
        V3::new(1.0, 1.0, 1.0),
        V3::new(1.0, -1.0, -1.0),
        V3::new(-1.0, 1.0, -1.0),
        V3::new(-1.0, -1.0, 1.0),
    ];
    let mut dup_pts = Vec::new();
    for _ in 0..30 {
        dup_pts.extend_from_slice(&base);
    }
    let m_dup = minimal(&dup_pts).expect("minimal on duplicated tetrahedron");
    assert_v3_near(m_dup.center, V3::new(0.0, 0.0, 0.0), 1e-11);
    assert_f64_near(m_dup.radius, 3.0_f64.sqrt(), 1e-11);
    assert_all_contained(&m_dup, &dup_pts);
}

#[test]
fn permutation_invariance() {
    let mut rng = Lcg::new(0x0BAD_C0DE_1234_5678);
    let base: Vec<V3> = (0..250)
        .map(|_| {
            V3::new(
                rng.next_signed() * 10.0,
                rng.next_signed() * 7.5,
                rng.next_signed() * 12.0,
            )
        })
        .collect();

    let ref_sphere = minimal(&base).expect("minimal reference");
    assert_all_contained(&ref_sphere, &base);

    for _ in 0..10 {
        let mut perm = base.clone();
        rng.shuffle(&mut perm);
        let s = minimal(&perm).expect("minimal on permuted input");
        assert_all_contained(&s, &perm);
        assert_v3_near(s.center, ref_sphere.center, 1e-9);
        assert_f64_near(s.radius, ref_sphere.radius, 1e-9);
    }
}

#[test]
fn translation_invariance() {
    let mut rng = Lcg::new(0x7777_8888_9999_AAAA);
    let base: Vec<V3> = (0..200).map(|_| rng.next_in_unit_ball()).collect();
    let base_sphere = minimal(&base).expect("minimal base");

    let offset = V3::new(1e6, -2.5e6, 7.25e5);
    let shifted: Vec<V3> = base
        .iter()
        .map(|&p| V3::new(p.x + offset.x, p.y + offset.y, p.z + offset.z))
        .collect();
    let shifted_sphere = minimal(&shifted).expect("minimal shifted");

    let expected_center = V3::new(
        base_sphere.center.x + offset.x,
        base_sphere.center.y + offset.y,
        base_sphere.center.z + offset.z,
    );
    assert_v3_near(shifted_sphere.center, expected_center, 1e-8);
    assert_f64_near(shifted_sphere.radius, base_sphere.radius, 1e-8);
    assert_all_contained(&shifted_sphere, &shifted);
}

#[test]
fn scale_invariance() {
    let mut rng = Lcg::new(0x1357_9BDF_2468_ACE0);
    let base: Vec<V3> = (0..200).map(|_| rng.next_in_unit_ball()).collect();
    let base_sphere = minimal(&base).expect("minimal base");

    for &k in &[1e-7_f64, 0.25, 37.5, 1e7] {
        let scaled: Vec<V3> = base
            .iter()
            .map(|&p| V3::new(p.x * k, p.y * k, p.z * k))
            .collect();
        let s = minimal(&scaled).expect("minimal scaled");
        let expected_center = V3::new(
            base_sphere.center.x * k,
            base_sphere.center.y * k,
            base_sphere.center.z * k,
        );
        let expected_radius = base_sphere.radius * k;
        let tol = expected_radius * 1e-9 + 1e-12;
        assert_v3_near(s.center, expected_center, tol);
        assert_f64_near(s.radius, expected_radius, tol);
        assert_all_contained(&s, &scaled);
    }
}

#[test]
fn ritter_containment() {
    let mut rng = Lcg::new(0x55AA_55AA_F00D_1234);
    for cloud_size in [1, 2, 3, 4, 25, 500] {
        let pts: Vec<V3> = (0..cloud_size)
            .map(|_| {
                V3::new(
                    rng.next_signed() * 50.0,
                    rng.next_signed() * 20.0,
                    rng.next_signed() * 80.0,
                )
            })
            .collect();
        let r = ritter(&pts).expect("ritter containment");
        assert_all_contained(&r, &pts);
    }
}

#[test]
fn ritter_radius_at_least_minimal() {
    let mut rng = Lcg::new(0xABCD_EF01_2345_6789);
    for _ in 0..20 {
        let n = 10 + (rng.next_u64() % 200) as usize;
        let pts: Vec<V3> = (0..n)
            .map(|_| {
                V3::new(
                    rng.next_signed() * 15.0,
                    rng.next_signed() * 15.0,
                    rng.next_signed() * 15.0,
                )
            })
            .collect();
        let m = minimal(&pts).expect("minimal");
        let r = ritter(&pts).expect("ritter");
        assert_all_contained(&m, &pts);
        assert_all_contained(&r, &pts);
        assert!(
            m.radius <= r.radius + 1e-12,
            "minimal radius {} exceeded ritter radius {}",
            m.radius,
            r.radius
        );
    }
}

#[test]
fn empty_error() {
    assert_eq!(minimal(&[]), Err(SphereError::Empty));
    assert_eq!(ritter(&[]), Err(SphereError::Empty));
    assert_eq!(sphere_from(&[]), None);
}

#[test]
fn nan_error() {
    let cases = [
        vec![V3::new(f64::NAN, 0.0, 0.0)],
        vec![V3::new(0.0, 0.0, 0.0), V3::new(1.0, f64::NAN, 2.0)],
        vec![
            V3::new(1.0, 2.0, 3.0),
            V3::new(4.0, 5.0, 6.0),
            V3::new(0.0, 0.0, f64::NAN),
        ],
    ];
    for pts in &cases {
        assert_eq!(minimal(pts), Err(SphereError::NonFinite));
        assert_eq!(ritter(pts), Err(SphereError::NonFinite));
        assert_eq!(sphere_from(pts), None);
    }
}

#[test]
fn inf_error() {
    let cases = [
        vec![V3::new(f64::INFINITY, 0.0, 0.0)],
        vec![V3::new(0.0, 0.0, 0.0), V3::new(0.0, f64::NEG_INFINITY, 0.0)],
        vec![
            V3::new(1.0, 2.0, 3.0),
            V3::new(0.0, 0.0, f64::INFINITY),
            V3::new(-1.0, -2.0, -3.0),
        ],
    ];
    for pts in &cases {
        assert_eq!(minimal(pts), Err(SphereError::NonFinite));
        assert_eq!(ritter(pts), Err(SphereError::NonFinite));
        assert_eq!(sphere_from(pts), None);
    }
}

#[test]
fn ten_thousand_point_performance() {
    let mut rng = Lcg::new(0xFEED_FACE_CAFE_0001);
    let pts: Vec<V3> = (0..10_000)
        .map(|_| {
            let p = rng.next_in_unit_ball();
            V3::new(p.x * 100.0 + 12.0, p.y * 50.0 - 7.0, p.z * 75.0 + 3.0)
        })
        .collect();

    let start = Instant::now();
    let m = minimal(&pts).expect("minimal 10k");
    let elapsed = start.elapsed();

    assert!(
        elapsed.as_millis() < 200,
        "minimal(10k points) took {:?}, expected < 200ms",
        elapsed
    );
    assert_all_contained(&m, &pts);

    let r = ritter(&pts).expect("ritter 10k");
    assert_all_contained(&r, &pts);
    assert!(m.radius <= r.radius + 1e-12);
}

#[test]
fn sphere_from_degenerate_and_invalid_cardinalities() {
    // 0 and >4 points return None.
    assert_eq!(sphere_from(&[]), None);
    assert_eq!(
        sphere_from(&[
            V3::new(0.0, 0.0, 0.0),
            V3::new(1.0, 0.0, 0.0),
            V3::new(0.0, 1.0, 0.0),
            V3::new(0.0, 0.0, 1.0),
            V3::new(1.0, 1.0, 1.0),
        ]),
        None
    );

    // 3 collinear points -> None.
    assert_eq!(
        sphere_from(&[
            V3::new(0.0, 0.0, 0.0),
            V3::new(2.0, 4.0, 6.0),
            V3::new(-1.0, -2.0, -3.0),
        ]),
        None
    );

    // 4 coplanar points -> None.
    assert_eq!(
        sphere_from(&[
            V3::new(0.0, 0.0, 5.0),
            V3::new(1.0, 0.0, 5.0),
            V3::new(0.0, 1.0, 5.0),
            V3::new(1.0, 1.0, 5.0),
        ]),
        None
    );
}

#[test]
fn sphere_contains_edge_cases() {
    let s = Sphere {
        center: V3::new(1.0, 2.0, 3.0),
        radius: 5.0,
    };
    // Exact boundary point.
    let on_boundary = V3::new(6.0, 2.0, 3.0);
    assert!(s.contains(on_boundary, 0.0));
    assert!(s.contains(on_boundary, 1e-12));
    assert!(!s.contains(on_boundary, -1e-6));

    // Fail closed on NaN/Inf/negative radius.
    assert!(!s.contains(V3::new(f64::NAN, 2.0, 3.0), 1.0));
    assert!(!s.contains(V3::new(1.0, f64::INFINITY, 3.0), 1.0));
    assert!(!s.contains(V3::new(1.0, 2.0, 3.0), f64::NAN));
    assert!(!s.contains(V3::new(1.0, 2.0, 3.0), f64::INFINITY));
    assert!(!s.contains(V3::new(1.0, 2.0, 3.0), -6.0));

    let neg_r = Sphere {
        center: V3::new(0.0, 0.0, 0.0),
        radius: -1.0,
    };
    assert!(!neg_r.contains(V3::new(0.0, 0.0, 0.0), 10.0));
}

#[test]
fn ten_thousand_points_on_sphere_surface_performance_and_accuracy() {
    let mut rng = Lcg::new(0x0102_0304_0506_0708);
    let true_center = V3::new(10.0, -20.0, 30.0);
    let true_radius = 5.0;
    let pts: Vec<V3> = (0..10_000)
        .map(|_| {
            let dir = rng.next_on_unit_sphere();
            V3::new(
                true_center.x + true_radius * dir.x,
                true_center.y + true_radius * dir.y,
                true_center.z + true_radius * dir.z,
            )
        })
        .collect();

    let start = Instant::now();
    let m = minimal(&pts).expect("minimal 10k on sphere");
    let elapsed = start.elapsed();

    assert!(
        elapsed.as_millis() < 200,
        "minimal(10k sphere points) took {:?}, expected < 200ms",
        elapsed
    );
    assert_v3_near(m.center, true_center, 1e-8);
    assert_f64_near(m.radius, true_radius, 1e-8);
    assert_all_contained(&m, &pts);
}

#[test]
fn v3_distance_non_finite_fails_closed() {
    let origin = V3::default();

    // NaN on any axis with remaining deltas zero must return NaN (never 0.0).
    assert!(V3::new(f64::NAN, 0.0, 0.0).distance(origin).is_nan());
    assert!(V3::new(0.0, f64::NAN, 0.0).distance(origin).is_nan());
    assert!(V3::new(0.0, 0.0, f64::NAN).distance(origin).is_nan());
    assert!(origin.distance(V3::new(f64::NAN, 0.0, 0.0)).is_nan());
    assert!(V3::new(f64::NAN, 1.0, 2.0).distance(origin).is_nan());
    assert!(
        V3::new(f64::NAN, f64::INFINITY, 0.0)
            .distance(origin)
            .is_nan()
    );

    // Indeterminate inf - inf delta must also return NaN.
    assert!(
        V3::new(f64::INFINITY, 0.0, 0.0)
            .distance(V3::new(f64::INFINITY, 0.0, 0.0))
            .is_nan()
    );

    // Finite-to-infinite distance is +inf (never 0.0 or NaN).
    let d_inf = V3::new(f64::INFINITY, 0.0, 0.0).distance(origin);
    assert!(d_inf.is_infinite() && d_inf.is_sign_positive());
}
