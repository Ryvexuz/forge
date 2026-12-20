use std::collections::BTreeMap;
use std::f64::consts::PI;

use destruction::quickhull::{DegenerateKind, Hull, HullError, convex_hull, tolerance};

// ---------------------------------------------------------------------------
// Deterministic helpers
// ---------------------------------------------------------------------------

struct Lcg(u64);

impl Lcg {
    fn next_u64(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0
    }

    /// Uniform in `[0, 1)` from the top 53 bits.
    fn next_f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }

    fn shuffle<T>(&mut self, v: &mut [T]) {
        for i in (1..v.len()).rev() {
            let j = (self.next_u64() % (i as u64 + 1)) as usize;
            v.swap(i, j);
        }
    }
}

/// Points uniformly distributed on the unit sphere (Archimedes: uniform z, uniform azimuth).
fn sphere_points(n: usize, seed: u64) -> Vec<[f64; 3]> {
    let mut rng = Lcg(seed);
    (0..n)
        .map(|_| {
            let z = 2.0 * rng.next_f64() - 1.0;
            let phi = 2.0 * PI * rng.next_f64();
            let r = (1.0 - z * z).max(0.0).sqrt();
            [r * phi.cos(), r * phi.sin(), z]
        })
        .collect()
}

fn box_cloud(n: usize, seed: u64) -> Vec<[f64; 3]> {
    let mut rng = Lcg(seed);
    (0..n)
        .map(|_| [rng.next_f64(), rng.next_f64(), rng.next_f64()])
        .collect()
}

fn cube_corners(min: f64, max: f64) -> Vec<[f64; 3]> {
    let mut v = Vec::new();
    for x in [min, max] {
        for y in [min, max] {
            for z in [min, max] {
                v.push([x, y, z]);
            }
        }
    }
    v
}

fn grid(n: usize) -> Vec<[f64; 3]> {
    let mut v = Vec::new();
    let step = 1.0 / (n - 1) as f64;
    for i in 0..n {
        for j in 0..n {
            for k in 0..n {
                v.push([i as f64 * step, j as f64 * step, k as f64 * step]);
            }
        }
    }
    v
}

fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn close(a: f64, b: f64, tol: f64) -> bool {
    (a - b).abs() <= tol
}

/// Every directed edge appears once and its reverse appears once: closed, 2-manifold and
/// consistently oriented.
fn assert_edge_manifold(hull: &Hull) {
    let mut directed: BTreeMap<(u32, u32), usize> = BTreeMap::new();
    for f in &hull.faces {
        assert!(
            f[0] != f[1] && f[1] != f[2] && f[2] != f[0],
            "degenerate face {f:?}"
        );
        for &i in f {
            assert!(
                (i as usize) < hull.vertices.len(),
                "index out of range in {f:?}"
            );
        }
        for e in [(f[0], f[1]), (f[1], f[2]), (f[2], f[0])] {
            *directed.entry(e).or_insert(0) += 1;
        }
    }
    for (&(a, b), &count) in &directed {
        assert_eq!(count, 1, "directed edge ({a}, {b}) used {count} times");
        assert_eq!(
            directed.get(&(b, a)),
            Some(&1),
            "edge ({a}, {b}) has no opposite half"
        );
    }
}

fn assert_normals_outward(hull: &Hull) {
    let c = hull.centroid();
    for f in &hull.faces {
        let [a, b, d] = f.map(|i| hull.vertices[i as usize]);
        let n = cross(sub(b, a), sub(d, a));
        let fc = [
            (a[0] + b[0] + d[0]) / 3.0,
            (a[1] + b[1] + d[1]) / 3.0,
            (a[2] + b[2] + d[2]) / 3.0,
        ];
        assert!(dot(n, sub(fc, c)) > 0.0, "face {f:?} points inward");
    }
}

fn assert_contains_all(hull: &Hull, points: &[[f64; 3]]) {
    let eps = tolerance(points).expect("finite input");
    for (i, &p) in points.iter().enumerate() {
        assert!(hull.contains(p, eps), "input point {i} {p:?} outside hull");
    }
}

fn assert_vertices_from_input(hull: &Hull, points: &[[f64; 3]]) {
    for v in &hull.vertices {
        assert!(points.contains(v), "hull vertex {v:?} not in input");
    }
}

fn assert_canonical_order(hull: &Hull) {
    for w in hull.vertices.windows(2) {
        assert!(w[0] < w[1], "vertices not strictly sorted: {:?}", w);
    }
    for f in &hull.faces {
        assert!(
            f[0] < f[1] && f[0] < f[2],
            "face {f:?} not rotated to min index"
        );
    }
    for w in hull.faces.windows(2) {
        assert!(w[0] < w[1], "faces not strictly sorted: {:?}", w);
    }
}

/// The full output contract.
fn assert_valid(hull: &Hull, points: &[[f64; 3]]) {
    assert_edge_manifold(hull);
    assert_eq!(hull.euler_characteristic(), 2);
    assert_normals_outward(hull);
    assert_contains_all(hull, points);
    assert_vertices_from_input(hull, points);
    assert_canonical_order(hull);
    assert!(hull.volume() > 0.0);
}

// ---------------------------------------------------------------------------
// Basic shapes
// ---------------------------------------------------------------------------

#[test]
fn tetrahedron_has_four_vertices_four_faces_and_exact_volume() {
    let pts = [
        [0.0, 0.0, 0.0],
        [1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.0, 0.0, 1.0],
    ];
    let hull = convex_hull(&pts).unwrap();
    assert_eq!(hull.vertices.len(), 4);
    assert_eq!(hull.faces.len(), 4);
    assert_eq!(hull.volume(), 1.0 / 6.0);
    assert!(close(hull.surface_area(), 1.5 + 3f64.sqrt() / 2.0, 1e-14));
    assert_valid(&hull, &pts);
}

#[test]
fn tetrahedron_centroid_is_vertex_mean() {
    let pts = [
        [1.0, 2.0, 3.0],
        [4.0, 2.0, 3.0],
        [1.0, 6.0, 3.0],
        [1.0, 2.0, 8.0],
    ];
    let hull = convex_hull(&pts).unwrap();
    let c = hull.centroid();
    let expected = [7.0 / 4.0, 12.0 / 4.0, 17.0 / 4.0];
    for k in 0..3 {
        assert!(close(c[k], expected[k], 1e-12), "{c:?} vs {expected:?}");
    }
    assert!(close(hull.volume(), 3.0 * 4.0 * 5.0 / 6.0, 1e-12));
}

#[test]
fn unit_cube_from_corners() {
    let pts = cube_corners(0.0, 1.0);
    let hull = convex_hull(&pts).unwrap();
    assert_eq!(hull.vertices.len(), 8);
    assert_eq!(hull.faces.len(), 12);
    assert!(close(hull.volume(), 1.0, 1e-14));
    assert!(close(hull.surface_area(), 6.0, 1e-14));
    let c = hull.centroid();
    for k in c {
        assert!(close(k, 0.5, 1e-14));
    }
    assert_valid(&hull, &pts);
}

#[test]
fn cube_with_interior_and_face_centre_points_keeps_eight_vertices() {
    let mut pts = cube_corners(0.0, 1.0);
    // Face centres, edge midpoints and interior points.
    for k in 0..3 {
        for s in [0.0, 1.0] {
            let mut p = [0.5; 3];
            p[k] = s;
            pts.push(p);
        }
    }
    pts.push([0.5, 0.0, 0.0]);
    pts.push([1.0, 0.5, 1.0]);
    pts.push([0.5, 0.5, 0.5]);
    pts.push([0.25, 0.75, 0.1]);
    pts.push([0.9, 0.1, 0.3]);
    let hull = convex_hull(&pts).unwrap();
    assert_eq!(hull.vertices.len(), 8);
    assert_eq!(hull.faces.len(), 12);
    assert!(close(hull.volume(), 1.0, 1e-14));
    assert_valid(&hull, &pts);
}

#[test]
fn cube_grid_with_many_coplanar_points_does_not_panic() {
    for n in [3, 4, 5, 7] {
        let pts = grid(n);
        let hull = convex_hull(&pts).unwrap();
        assert_eq!(hull.vertices.len(), 8, "grid {n}");
        assert_eq!(hull.faces.len(), 12, "grid {n}");
        assert!(close(hull.volume(), 1.0, 1e-12));
        assert!(close(hull.surface_area(), 6.0, 1e-12));
        assert_valid(&hull, &pts);
    }
}

#[test]
fn octahedron() {
    let pts = [
        [1.0, 0.0, 0.0],
        [-1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.0, -1.0, 0.0],
        [0.0, 0.0, 1.0],
        [0.0, 0.0, -1.0],
        [0.0, 0.0, 0.0],
    ];
    let hull = convex_hull(&pts).unwrap();
    assert_eq!(hull.vertices.len(), 6);
    assert_eq!(hull.faces.len(), 8);
    assert!(close(hull.volume(), 4.0 / 3.0, 1e-14));
    assert!(close(hull.surface_area(), 4.0 * 3f64.sqrt(), 1e-13));
    let c = hull.centroid();
    for k in c {
        assert!(k.abs() < 1e-14);
    }
    assert_valid(&hull, &pts);
}

#[test]
fn sphere_sample_2000_points() {
    let pts = sphere_points(2000, 0x5EED);
    let hull = convex_hull(&pts).unwrap();
    assert_eq!(hull.euler_characteristic(), 2);
    // Points on a sphere are all extreme.
    assert_eq!(hull.vertices.len(), 2000);
    assert_eq!(hull.faces.len(), 2 * 2000 - 4);
    let exact = 4.0 / 3.0 * PI;
    let vol = hull.volume();
    assert!(vol < exact);
    assert!((exact - vol) / exact < 0.01, "volume {vol} vs {exact}");
    let area = hull.surface_area();
    assert!(area < 4.0 * PI && (4.0 * PI - area) / (4.0 * PI) < 0.01);
    assert_valid(&hull, &pts);
}

#[test]
fn random_box_cloud_is_valid() {
    let pts = box_cloud(1500, 42);
    let hull = convex_hull(&pts).unwrap();
    assert_valid(&hull, &pts);
    assert!(hull.volume() < 1.0 && hull.volume() > 0.9);
    assert!(hull.vertices.len() < pts.len());
}

// ---------------------------------------------------------------------------
// Invariances and determinism
// ---------------------------------------------------------------------------

#[test]
fn face_count_is_translation_and_scale_invariant() {
    let base = sphere_points(400, 7);
    let reference = convex_hull(&base).unwrap();
    for (s, t) in [
        (1.0, [0.0; 3]),
        (3.0, [10.0, -20.0, 5.0]),
        (1e-3, [-0.5, 0.25, 7.0]),
        (1e6, [1e3, 0.0, -1e4]),
    ] {
        let moved: Vec<[f64; 3]> = base
            .iter()
            .map(|p| [p[0] * s + t[0], p[1] * s + t[1], p[2] * s + t[2]])
            .collect();
        let hull = convex_hull(&moved).unwrap();
        assert_eq!(
            hull.faces.len(),
            reference.faces.len(),
            "scale {s} offset {t:?}"
        );
        assert_eq!(hull.vertices.len(), reference.vertices.len());
        assert!(close(
            hull.volume(),
            reference.volume() * s * s * s,
            1e-9 * s * s * s
        ));
        assert_valid(&hull, &moved);
    }
    let cube = convex_hull(&grid(4)).unwrap();
    let moved: Vec<[f64; 3]> = grid(4)
        .iter()
        .map(|p| [p[0] * 8.0 - 100.0, p[1] * 8.0 + 3.0, p[2] * 8.0 + 0.5])
        .collect();
    let hull = convex_hull(&moved).unwrap();
    assert_eq!(hull.faces.len(), cube.faces.len());
    assert!(close(hull.volume(), 512.0, 1e-9));
}

#[test]
fn shuffled_input_gives_identical_hull() {
    for pts in [grid(5), sphere_points(500, 99), box_cloud(800, 3)] {
        let reference = convex_hull(&pts).unwrap();
        let mut rng = Lcg(1234);
        for _ in 0..4 {
            let mut shuffled = pts.clone();
            rng.shuffle(&mut shuffled);
            assert_eq!(convex_hull(&shuffled).unwrap(), reference);
        }
    }
}

#[test]
fn repeated_runs_are_identical() {
    let pts = box_cloud(600, 17);
    assert_eq!(convex_hull(&pts).unwrap(), convex_hull(&pts).unwrap());
}

#[test]
fn output_order_is_canonical() {
    let pts = box_cloud(300, 5);
    let hull = convex_hull(&pts).unwrap();
    assert_canonical_order(&hull);
    assert_vertices_from_input(&hull, &pts);
}

// ---------------------------------------------------------------------------
// Contract checks
// ---------------------------------------------------------------------------

#[test]
fn hull_contains_every_input_point() {
    for pts in [box_cloud(1000, 8), sphere_points(700, 9), grid(6)] {
        let hull = convex_hull(&pts).unwrap();
        assert_contains_all(&hull, &pts);
    }
}

#[test]
fn edges_are_shared_by_exactly_two_opposite_faces() {
    for seed in 0..5 {
        let pts = box_cloud(200 + 50 * seed as usize, seed);
        let hull = convex_hull(&pts).unwrap();
        assert_edge_manifold(&hull);
        assert_eq!(hull.euler_characteristic(), 2);
    }
}

#[test]
fn face_normals_point_away_from_centroid() {
    for pts in [
        sphere_points(300, 21),
        box_cloud(300, 22),
        cube_corners(-2.0, 3.0),
    ] {
        let hull = convex_hull(&pts).unwrap();
        assert_normals_outward(&hull);
    }
}

#[test]
fn contains_rejects_outside_and_non_finite_points() {
    let hull = convex_hull(&cube_corners(0.0, 1.0)).unwrap();
    assert!(hull.contains([0.5, 0.5, 0.5], 0.0));
    assert!(hull.contains([1.0, 1.0, 1.0], 1e-12));
    assert!(!hull.contains([1.1, 0.5, 0.5], 1e-3));
    assert!(hull.contains([1.1, 0.5, 0.5], 0.2));
    assert!(!hull.contains([f64::NAN, 0.5, 0.5], 1.0));
    assert!(!hull.contains([0.5, 0.5, 0.5], f64::NAN));
    let empty = Hull {
        vertices: Vec::new(),
        faces: Vec::new(),
    };
    assert!(!empty.contains([0.0; 3], 1.0));
}

#[test]
fn duplicate_points_are_tolerated() {
    let mut pts = Vec::new();
    for _ in 0..5 {
        pts.extend([
            [0.0, 0.0, 0.0],
            [2.0, 0.0, 0.0],
            [0.0, 2.0, 0.0],
            [0.0, 0.0, 2.0],
        ]);
    }
    pts.push([-0.0, 0.0, -0.0]);
    pts.push([0.2, 0.2, 0.2]);
    pts.push([0.2, 0.2, 0.2]);
    let hull = convex_hull(&pts).unwrap();
    assert_eq!(hull.vertices.len(), 4);
    assert_eq!(hull.faces.len(), 4);
    assert!(close(hull.volume(), 8.0 / 6.0, 1e-14));
    assert_valid(&hull, &pts);
}

// ---------------------------------------------------------------------------
// Fail-closed validation
// ---------------------------------------------------------------------------

#[test]
fn too_few_points_is_an_error() {
    assert_eq!(convex_hull(&[]), Err(HullError::TooFewPoints));
    assert_eq!(convex_hull(&[[0.0; 3]]), Err(HullError::TooFewPoints));
    let three = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
    assert_eq!(convex_hull(&three), Err(HullError::TooFewPoints));
}

#[test]
fn nan_reports_first_bad_index() {
    let mut pts = cube_corners(0.0, 1.0);
    pts[5][1] = f64::NAN;
    pts[7][2] = f64::NAN;
    assert_eq!(convex_hull(&pts), Err(HullError::NonFinite { index: 5 }));
}

#[test]
fn infinity_reports_index() {
    let mut pts = cube_corners(0.0, 1.0);
    pts[2][0] = f64::INFINITY;
    assert_eq!(convex_hull(&pts), Err(HullError::NonFinite { index: 2 }));
    pts[2][0] = 0.0;
    pts[6][2] = f64::NEG_INFINITY;
    assert_eq!(convex_hull(&pts), Err(HullError::NonFinite { index: 6 }));
}

#[test]
fn coincident_points_are_degenerate() {
    let pts = [[1.5, -2.0, 3.0]; 6];
    assert_eq!(
        convex_hull(&pts),
        Err(HullError::Degenerate(DegenerateKind::Coincident))
    );
}

#[test]
fn collinear_points_are_degenerate() {
    let pts: Vec<[f64; 3]> = (0..10)
        .map(|i| {
            let t = i as f64;
            [1.0 + 2.0 * t, -3.0 + t, 0.5 * t]
        })
        .collect();
    assert_eq!(
        convex_hull(&pts),
        Err(HullError::Degenerate(DegenerateKind::Collinear))
    );
    // Two distinct points repeated.
    let pts = [[0.0; 3], [1.0, 1.0, 1.0], [0.0; 3], [1.0, 1.0, 1.0]];
    assert_eq!(
        convex_hull(&pts),
        Err(HullError::Degenerate(DegenerateKind::Collinear))
    );
}

#[test]
fn coplanar_points_are_degenerate() {
    let mut rng = Lcg(77);
    // The tilted plane x + 2y - z = 1.
    let pts: Vec<[f64; 3]> = (0..50)
        .map(|_| {
            let x = rng.next_f64();
            let y = rng.next_f64();
            [x, y, x + 2.0 * y - 1.0]
        })
        .collect();
    assert_eq!(
        convex_hull(&pts),
        Err(HullError::Degenerate(DegenerateKind::Coplanar))
    );
    // A unit square with a bump far below the tolerance.
    let pts = [
        [0.0, 0.0, 0.0],
        [1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [1.0, 1.0, 1e-13],
    ];
    assert_eq!(
        convex_hull(&pts),
        Err(HullError::Degenerate(DegenerateKind::Coplanar))
    );
}

#[test]
fn errors_display_meaningfully() {
    assert!(HullError::TooFewPoints.to_string().contains("four"));
    assert!(HullError::NonFinite { index: 3 }.to_string().contains('3'));
    assert!(
        HullError::Degenerate(DegenerateKind::Coplanar)
            .to_string()
            .contains("coplanar")
    );
}

// ---------------------------------------------------------------------------
// Extreme scales and malformed hulls
// ---------------------------------------------------------------------------

#[test]
fn extreme_magnitudes_do_not_overflow() {
    let huge = cube_corners(-1e300, 1e300);
    let hull = convex_hull(&huge).unwrap();
    assert_eq!(hull.vertices.len(), 8);
    assert_eq!(hull.faces.len(), 12);
    assert_edge_manifold(&hull);

    // At 1e-200 the hull is still built in the normalised frame, but volume-type products
    // (~1e-600) underflow f64, so only the topology is checked there.
    let tiny: Vec<[f64; 3]> = grid(4).iter().map(|p| p.map(|c| c * 1e-200)).collect();
    let hull = convex_hull(&tiny).unwrap();
    assert_eq!(hull.vertices.len(), 8);
    assert_eq!(hull.faces.len(), 12);
    assert_edge_manifold(&hull);
    assert_eq!(hull.euler_characteristic(), 2);

    let small: Vec<[f64; 3]> = grid(4).iter().map(|p| p.map(|c| c * 1e-90)).collect();
    let hull = convex_hull(&small).unwrap();
    assert_eq!(hull.vertices.len(), 8);
    assert_eq!(hull.faces.len(), 12);
    assert!(close(hull.volume(), 1e-270, 1e-282));
    assert_valid(&hull, &small);

    let subnormal = [
        [0.0; 3],
        [1e-310, 0.0, 0.0],
        [0.0, 1e-310, 0.0],
        [0.0, 0.0, 1e-310],
    ];
    assert_eq!(
        convex_hull(&subnormal),
        Err(HullError::Degenerate(DegenerateKind::Coincident))
    );
}

/// Corner tetrahedron `{lo, lo + span·e_x, lo + span·e_y, lo + span·e_z}` given as
/// `[lo, far]` per vertex coordinate.
fn corner_tet(lo: f64, far: f64) -> Vec<[f64; 3]> {
    vec![[lo, lo, lo], [far, lo, lo], [lo, far, lo], [lo, lo, far]]
}

/// HR-G2806: queries on hulls whose span exceeds `f64::MAX` stay finite where the true value
/// is finite, saturate (never NaN) where it is not, and `contains` rejects far-outside points.
#[test]
fn queries_on_hulls_spanning_more_than_f64_max() {
    for (lo, far) in [(-1e308, 1e308), (f64::MIN, f64::MAX)] {
        let points = corner_tet(lo, far);
        let hull = convex_hull(&points).unwrap();
        assert_eq!(hull.vertices.len(), 4);
        assert_eq!(hull.faces.len(), 4);
        assert_edge_manifold(&hull);

        // True values exceed f64::MAX: +inf, not NaN.
        assert_eq!(hull.volume(), f64::INFINITY);
        assert_eq!(hull.surface_area(), f64::INFINITY);

        // Centroid = lo + span / 4 per axis = 0.75·lo + 0.25·far.
        let expected = lo * 0.75 + far * 0.25;
        let c = hull.centroid();
        for k in 0..3 {
            assert!(close(c[k], expected, 1e-12 * expected.abs()), "{c:?}");
        }
        assert!(hull.contains(c, 0.0));
        for v in &points {
            assert!(hull.contains(*v, 0.0));
        }

        // Outside the slanted face x + y + z <= 2·lo + far.
        assert!(!hull.contains([0.0; 3], 0.0));
        assert!(!hull.contains([far; 3], 0.0));
        assert!(!hull.contains([far * 0.5, far * 0.5, 0.0], 0.0));
        let tol = tolerance(&points).unwrap();
        assert!(!hull.contains([0.0; 3], tol));
    }

    // Finite huge volume is still evaluated accurately: span 2e102, volume (2e102)^3 / 6.
    let hull = convex_hull(&corner_tet(-1e102, 1e102)).unwrap();
    assert!(close(hull.volume(), 8e306 / 6.0, 1e-12 * 8e306));
    assert!(close(
        hull.surface_area(),
        (1.5 + 0.5 * 3f64.sqrt()) * 4e204,
        1e-12 * 4e204
    ));
}

/// HR-G2806: hull values with a subnormal extent (not produced by `convex_hull`, but valid
/// `Hull` data) give finite results and a fail-closed `contains`.
#[test]
fn queries_on_subnormal_extent_hulls_stay_finite() {
    let unit = convex_hull(&corner_tet(0.0, 1.0)).unwrap();
    let tiny = Hull {
        vertices: unit
            .vertices
            .iter()
            .map(|v| v.map(|c| c * 1e-310))
            .collect(),
        faces: unit.faces.clone(),
    };
    let volume = tiny.volume();
    assert!(volume.is_finite() && volume >= 0.0, "{volume}");
    let area = tiny.surface_area();
    assert!(area.is_finite() && area >= 0.0, "{area}");

    let c = tiny.centroid();
    for k in 0..3 {
        assert!(close(c[k], 0.25e-310, 1e-323), "{c:?}");
    }
    assert!(tiny.contains(c, 0.0));
    for v in &tiny.vertices {
        assert!(tiny.contains(*v, 0.0));
    }
    assert!(!tiny.contains([1.0; 3], 0.0));
    assert!(!tiny.contains([1e-310; 3], 0.0));
    assert!(!tiny.contains([-1e-310, 0.0, 0.0], 0.0));
    assert!(!tiny.contains([1e300, 0.0, 0.0], 1.0));
    assert!(tiny.contains([1e300, 0.0, 0.0], 2e300));
}

/// HR-G2806: `tolerance` stays `1e-10 · diag` for bounding boxes wider than `f64::MAX`.
#[test]
fn tolerance_does_not_overflow_on_huge_boxes() {
    let t = tolerance(&cube_corners(-1e308, 1e308)).unwrap();
    let expected = 1e-10 * 3f64.sqrt() * 2.0 * 1e100 * 1e208;
    assert!(close(t, expected, 1e-12 * expected), "{t}");
    let t = tolerance(&cube_corners(f64::MIN, f64::MAX)).unwrap();
    let expected = 1e-10 * 3f64.sqrt() * 2.0 * f64::MAX;
    assert!(close(t, expected, 1e-12 * expected), "{t}");
}

#[test]
fn queries_on_malformed_hulls_do_not_panic() {
    let bad = Hull {
        vertices: vec![[0.0; 3], [1.0, 0.0, 0.0]],
        faces: vec![[0, 1, 7], [0, 0, 1]],
    };
    assert_eq!(bad.volume(), 0.0);
    assert_eq!(bad.surface_area(), 0.0);
    assert_eq!(bad.centroid(), [0.5, 0.0, 0.0]);
    let _ = bad.contains([0.0; 3], 0.0);
    let empty = Hull {
        vertices: Vec::new(),
        faces: Vec::new(),
    };
    assert_eq!(empty.centroid(), [0.0; 3]);
    assert_eq!(empty.euler_characteristic(), 0);
}

#[test]
fn euler_characteristic_counts_unique_edges() {
    let hull = convex_hull(&cube_corners(0.0, 1.0)).unwrap();
    // 8 - 18 + 12.
    assert_eq!(hull.euler_characteristic(), 2);
    let open = Hull {
        vertices: vec![[0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
        faces: vec![[0, 1, 2]],
    };
    // 3 - 3 + 1.
    assert_eq!(open.euler_characteristic(), 1);
}

#[test]
fn tolerance_scales_with_bounding_box() {
    let unit = tolerance(&cube_corners(0.0, 1.0)).unwrap();
    assert!(close(unit, 1e-10 * 3f64.sqrt(), 1e-24));
    let big = tolerance(&cube_corners(0.0, 1000.0)).unwrap();
    assert!(close(big / unit, 1000.0, 1e-9));
    assert_eq!(tolerance(&[]), None);
    assert_eq!(tolerance(&[[f64::NAN, 0.0, 0.0]]), None);
}

#[test]
fn near_tolerance_jitter_on_coplanar_grid_keeps_the_contract() {
    for (seed, amplitude) in [(1, 1e-13), (2, 1e-11), (3, 1e-9), (4, 1e-7)] {
        let mut rng = Lcg(seed);
        let pts: Vec<[f64; 3]> = grid(6)
            .iter()
            .map(|p| p.map(|c| c + amplitude * (2.0 * rng.next_f64() - 1.0)))
            .collect();
        let hull = convex_hull(&pts).unwrap();
        assert_valid(&hull, &pts);
        assert!(close(hull.volume(), 1.0, 1e-5), "amplitude {amplitude}");
    }
}
