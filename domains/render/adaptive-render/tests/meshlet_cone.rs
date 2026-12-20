//! Integration tests for `adaptive_render::meshlet_cone`.

use adaptive_render::meshlet_cone::{
    ConeError, NEVER_CULLABLE_COS, NormalCone, build_cone, is_backfacing, triangle_normal,
};

const EPS: f32 = 1e-6;

fn approx(a: f32, b: f32, tol: f32) -> bool {
    (a - b).abs() <= tol
}

fn approx3(a: [f32; 3], b: [f32; 3], tol: f32) -> bool {
    (0..3).all(|k| approx(a[k], b[k], tol))
}

fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// Brute-force: every non-degenerate triangle has `dot(n, eye - v) < 0` for all its vertices.
fn all_backfacing(positions: &[[f32; 3]], triangles: &[[u32; 3]], eye: [f32; 3]) -> bool {
    triangles.iter().all(|t| {
        let [a, b, c] = t.map(|i| positions[i as usize]);
        match triangle_normal(a, b, c) {
            Some(n) => [a, b, c].iter().all(|&v| dot(n, sub(eye, v)) < 0.0),
            None => true,
        }
    })
}

/// Deterministic 64-bit LCG (Knuth MMIX constants).
struct Lcg(u64);

impl Lcg {
    fn next_u32(&mut self) -> u32 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) as u32
    }

    /// Uniform in `[-1, 1)`.
    fn unit(&mut self) -> f32 {
        (f64::from(self.next_u32()) / f64::from(1u32 << 31) - 1.0) as f32
    }
}

fn normalize(v: [f32; 3]) -> [f32; 3] {
    let l = dot(v, v).sqrt();
    [v[0] / l, v[1] / l, v[2] / l]
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

/// A 3x3-vertex height-field patch facing `+z` (8 triangles, CCW from above).
fn grid_patch(heights: [f32; 9]) -> (Vec<[f32; 3]>, Vec<[u32; 3]>) {
    let mut positions = Vec::new();
    for j in 0..3 {
        for i in 0..3 {
            positions.push([i as f32, j as f32, heights[j * 3 + i]]);
        }
    }
    let mut triangles = Vec::new();
    for j in 0..2u32 {
        for i in 0..2u32 {
            let v0 = j * 3 + i;
            let v1 = v0 + 1;
            let v2 = v0 + 3;
            let v3 = v2 + 1;
            triangles.push([v0, v1, v3]);
            triangles.push([v0, v3, v2]);
        }
    }
    (positions, triangles)
}

/// Unit-cube corner cluster: faces x = 1, y = 1 and z = 1 with outward normals.
fn cube_corner() -> (Vec<[f32; 3]>, Vec<[u32; 3]>) {
    let positions = vec![
        [1.0, 0.0, 0.0],
        [1.0, 1.0, 0.0],
        [1.0, 1.0, 1.0],
        [1.0, 0.0, 1.0],
        [0.0, 1.0, 0.0],
        [0.0, 1.0, 1.0],
        [0.0, 0.0, 1.0],
    ];
    let triangles = vec![
        // x = 1, normal +x
        [0, 1, 2],
        [0, 2, 3],
        // y = 1, normal +y
        [1, 4, 5],
        [1, 5, 2],
        // z = 1, normal +z
        [3, 2, 5],
        [3, 5, 6],
    ];
    (positions, triangles)
}

fn single() -> (Vec<[f32; 3]>, Vec<[u32; 3]>) {
    (
        vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
        vec![[0, 1, 2]],
    )
}

#[test]
fn triangle_normal_is_unit_and_ccw() {
    let n = triangle_normal([0.0, 0.0, 0.0], [2.0, 0.0, 0.0], [0.0, 3.0, 0.0]).unwrap();
    assert_eq!(n, [0.0, 0.0, 1.0]);
    let r = triangle_normal([0.0, 0.0, 0.0], [0.0, 3.0, 0.0], [2.0, 0.0, 0.0]).unwrap();
    assert_eq!(r, [0.0, 0.0, -1.0]);
}

#[test]
fn triangle_normal_rejects_zero_area_and_non_finite() {
    assert_eq!(
        triangle_normal([0.0; 3], [1.0, 1.0, 1.0], [2.0, 2.0, 2.0]),
        None
    );
    assert_eq!(triangle_normal([0.0; 3], [0.0; 3], [0.0; 3]), None);
    assert_eq!(
        triangle_normal([0.0; 3], [1e-7, 0.0, 0.0], [0.0, 1e-7, 0.0]),
        None
    );
    assert_eq!(
        triangle_normal([f32::NAN, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]),
        None
    );
}

#[test]
fn single_triangle_cone_is_exact() {
    let (p, t) = single();
    let cone = build_cone(&p, &t).unwrap();
    assert_eq!(cone.axis, [0.0, 0.0, 1.0]);
    assert_eq!(cone.cos_half_angle, 1.0);
    assert!(approx(cone.apex[2], 0.0, 1e-5));
    assert!(
        cone.apex[2] <= 0.0,
        "apex must not be in front of the plane"
    );
}

#[test]
fn flat_coplanar_patch_has_tight_cone() {
    let (p, t) = grid_patch([0.0; 9]);
    let cone = build_cone(&p, &t).unwrap();
    assert!(approx3(cone.axis, [0.0, 0.0, 1.0], EPS));
    assert_eq!(cone.cos_half_angle, 1.0);
    assert!(approx3(cone.apex, [1.0, 1.0, 0.0], 1e-5));
    assert!(is_backfacing(&cone, [1.0, 1.0, -5.0]));
    assert!(!is_backfacing(&cone, [1.0, 1.0, 5.0]));
}

#[test]
fn cube_face_cluster_cone() {
    let (p, t) = cube_corner();
    let cone = build_cone(&p, &t).unwrap();
    let diag = 1.0 / 3.0f32.sqrt();
    assert!(approx3(cone.axis, [diag; 3], EPS));
    assert!(approx(cone.cos_half_angle, diag, EPS));
    assert!(cone.cos_half_angle <= diag);
    let eye = [-10.0, -10.0, -10.0];
    assert!(is_backfacing(&cone, eye));
    assert!(all_backfacing(&p, &t, eye));
    assert!(!is_backfacing(&cone, [5.0, 5.0, 5.0]));
    // Behind two faces but in front of z = 1: must not cull.
    assert!(!is_backfacing(&cone, [-10.0, -10.0, 3.0]));
}

/// Appends a small triangle tangent to the unit sphere at `n`, wound so its normal is `n`.
fn push_tangent_triangle(
    n: [f32; 3],
    positions: &mut Vec<[f32; 3]>,
    triangles: &mut Vec<[u32; 3]>,
) {
    let n = normalize(n);
    let helper = if n[0].abs() < 0.9 {
        [1.0, 0.0, 0.0]
    } else {
        [0.0, 1.0, 0.0]
    };
    let u = normalize(cross(helper, n));
    let v = cross(n, u);
    let base = positions.len() as u32;
    positions.push(n);
    positions.push([n[0] + 0.1 * u[0], n[1] + 0.1 * u[1], n[2] + 0.1 * u[2]]);
    positions.push([n[0] + 0.1 * v[0], n[1] + 0.1 * v[1], n[2] + 0.1 * v[2]]);
    triangles.push([base, base + 1, base + 2]);
}

#[test]
fn hemisphere_fan_is_never_cullable() {
    // A dome: one cap triangle facing +z and a ring of eight triangles facing slightly below
    // the horizon, so the normals span more than a hemisphere around their mean (+z).
    let mut positions = Vec::new();
    let mut triangles = Vec::new();
    push_tangent_triangle([0.0, 0.0, 1.0], &mut positions, &mut triangles);
    for k in 0..8 {
        let a = k as f32 * std::f32::consts::TAU / 8.0;
        push_tangent_triangle([a.cos(), a.sin(), -0.1], &mut positions, &mut triangles);
    }
    let n = triangle_normal(positions[0], positions[1], positions[2]).unwrap();
    assert!(approx3(n, [0.0, 0.0, 1.0], EPS));
    let cone = build_cone(&positions, &triangles).unwrap();
    assert!(approx3(cone.axis, [0.0, 0.0, 1.0], 1e-5));
    assert_eq!(cone.cos_half_angle, NEVER_CULLABLE_COS);
    assert!(!cone.is_cullable());
    let mut rng = Lcg(7);
    for _ in 0..200 {
        let eye = [rng.unit() * 50.0, rng.unit() * 50.0, rng.unit() * 50.0];
        assert!(!is_backfacing(&cone, eye));
    }
    assert!(!is_backfacing(&cone, [0.0, 0.0, -1000.0]));
}

#[test]
fn exact_hemisphere_is_never_cullable() {
    // Five cube-like faces (+x, -x, +y, -y, +z): side normals are exactly 90 degrees off axis.
    let mut positions = Vec::new();
    let mut triangles = Vec::new();
    for n in [
        [1.0, 0.0, 0.0],
        [-1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.0, -1.0, 0.0],
        [0.0, 0.0, 1.0],
    ] {
        push_tangent_triangle(n, &mut positions, &mut triangles);
    }
    let cone = build_cone(&positions, &triangles).unwrap();
    assert!(approx3(cone.axis, [0.0, 0.0, 1.0], EPS));
    assert_eq!(cone.cos_half_angle, NEVER_CULLABLE_COS);
    assert!(!is_backfacing(&cone, [0.0, 0.0, -1000.0]));
}

#[test]
fn opposite_normals_are_never_cullable() {
    let positions = vec![
        [0.0, 0.0, 0.0],
        [1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.0, 0.0, 1.0],
        [0.0, 1.0, 1.0],
        [1.0, 0.0, 1.0],
    ];
    let triangles = vec![[0, 1, 2], [3, 4, 5]];
    match build_cone(&positions, &triangles) {
        Ok(cone) => {
            assert_eq!(cone.cos_half_angle, NEVER_CULLABLE_COS);
            for eye in [[0.2, 0.2, -10.0], [0.2, 0.2, 10.0], [0.2, 0.2, 0.5]] {
                assert!(!is_backfacing(&cone, eye));
            }
        }
        Err(e) => assert_eq!(e, ConeError::ZeroAxis),
    }
}

#[test]
fn eye_in_front_is_not_culled() {
    let (p, t) = grid_patch([0.0, 0.1, 0.0, 0.1, 0.2, 0.1, 0.0, 0.1, 0.0]);
    let cone = build_cone(&p, &t).unwrap();
    assert!(cone.is_cullable());
    for eye in [[1.0, 1.0, 10.0], [1.0, 1.0, 0.5], [-3.0, 4.0, 2.0]] {
        assert!(!is_backfacing(&cone, eye));
    }
}

#[test]
fn eye_behind_is_culled() {
    let (p, t) = grid_patch([0.0, 0.1, 0.0, 0.1, 0.2, 0.1, 0.0, 0.1, 0.0]);
    let cone = build_cone(&p, &t).unwrap();
    for eye in [[1.0, 1.0, -10.0], [1.5, 0.5, -3.0], [1.0, 1.0, -100.0]] {
        assert!(is_backfacing(&cone, eye), "eye {eye:?}");
        assert!(all_backfacing(&p, &t, eye));
    }
}

#[test]
fn eye_on_apex_plane_is_not_culled() {
    let (p, t) = grid_patch([0.0, 0.1, 0.0, 0.1, 0.2, 0.1, 0.0, 0.1, 0.0]);
    let cone = build_cone(&p, &t).unwrap();
    // Build a vector perpendicular to the axis.
    let helper = if cone.axis[0].abs() < 0.9 {
        [1.0, 0.0, 0.0]
    } else {
        [0.0, 1.0, 0.0]
    };
    let perp = normalize(cross(cone.axis, helper));
    for dist in [0.5f32, 2.0, 50.0] {
        let eye = [
            cone.apex[0] + perp[0] * dist,
            cone.apex[1] + perp[1] * dist,
            cone.apex[2] + perp[2] * dist,
        ];
        assert!(!is_backfacing(&cone, eye));
    }
    assert!(!is_backfacing(&cone, cone.apex), "eye exactly at apex");
}

#[test]
fn eye_on_triangle_plane_is_not_culled() {
    let (p, t) = single();
    let cone = build_cone(&p, &t).unwrap();
    assert!(!is_backfacing(&cone, [5.0, 5.0, 0.0]));
    assert!(!is_backfacing(&cone, [0.2, 0.2, 0.0]));
}

#[test]
fn brute_force_agreement_over_seeded_cases() {
    let mut rng = Lcg(0x5eed_c0de);
    let mut culled = 0usize;
    for case in 0..200 {
        let bump = 0.05 + 0.6 * (case as f32 / 200.0);
        let mut heights = [0.0f32; 9];
        for h in &mut heights {
            *h = rng.unit() * bump;
        }
        let (local, triangles) = grid_patch(heights);
        // Random orthonormal frame and translation.
        let z = normalize([rng.unit(), rng.unit(), rng.unit() + 1e-3]);
        let helper = if z[0].abs() < 0.9 {
            [1.0, 0.0, 0.0]
        } else {
            [0.0, 1.0, 0.0]
        };
        let x = normalize(cross(helper, z));
        let y = cross(z, x);
        let offset = [rng.unit() * 20.0, rng.unit() * 20.0, rng.unit() * 20.0];
        let positions: Vec<[f32; 3]> = local
            .iter()
            .map(|l| {
                let mut out = offset;
                for k in 0..3 {
                    out[k] += x[k] * l[0] + y[k] * l[1] + z[k] * l[2];
                }
                out
            })
            .collect();
        let cone = build_cone(&positions, &triangles).unwrap();
        for e in 0..40 {
            let eye = if e % 2 == 0 {
                [
                    offset[0] + rng.unit() * 30.0,
                    offset[1] + rng.unit() * 30.0,
                    offset[2] + rng.unit() * 30.0,
                ]
            } else {
                let dist = 1.0 + 20.0 * (rng.unit() + 1.0);
                [
                    offset[0] - z[0] * dist + rng.unit() * 3.0,
                    offset[1] - z[1] * dist + rng.unit() * 3.0,
                    offset[2] - z[2] * dist + rng.unit() * 3.0,
                ]
            };
            if is_backfacing(&cone, eye) {
                culled += 1;
                assert!(
                    all_backfacing(&positions, &triangles, eye),
                    "case {case}: cone {cone:?} culled eye {eye:?} that sees a front face"
                );
            }
        }
    }
    assert!(culled > 1000, "culling should trigger often, got {culled}");
}

#[test]
fn cyclic_winding_rotation_is_invariant() {
    let (p, t) = cube_corner();
    let rotated: Vec<[u32; 3]> = t.iter().map(|&[a, b, c]| [b, c, a]).collect();
    let a = build_cone(&p, &t).unwrap();
    let b = build_cone(&p, &rotated).unwrap();
    assert!(approx3(a.axis, b.axis, EPS));
    assert!(approx(a.cos_half_angle, b.cos_half_angle, EPS));
    assert!(approx3(a.apex, b.apex, 1e-5));
}

#[test]
fn reversed_winding_flips_axis() {
    let (p, t) = cube_corner();
    let flipped: Vec<[u32; 3]> = t.iter().map(|&[a, b, c]| [a, c, b]).collect();
    let a = build_cone(&p, &t).unwrap();
    let b = build_cone(&p, &flipped).unwrap();
    assert!(approx3(a.axis, b.axis.map(|c| -c), EPS));
    assert!(approx(a.cos_half_angle, b.cos_half_angle, EPS));
    // The original back side is now the front.
    assert!(is_backfacing(&b, [10.0, 10.0, 10.0]));
    assert!(!is_backfacing(&b, [-10.0, -10.0, -10.0]));
}

#[test]
fn translation_invariance() {
    let (p, t) = grid_patch([0.0, 0.2, -0.1, 0.1, 0.3, 0.0, -0.2, 0.1, 0.05]);
    let shift = [12.5f32, -7.25, 3.0];
    let moved: Vec<[f32; 3]> = p
        .iter()
        .map(|v| [v[0] + shift[0], v[1] + shift[1], v[2] + shift[2]])
        .collect();
    let a = build_cone(&p, &t).unwrap();
    let b = build_cone(&moved, &t).unwrap();
    assert!(approx3(a.axis, b.axis, EPS));
    assert!(approx(a.cos_half_angle, b.cos_half_angle, EPS));
    let expected = [
        a.apex[0] + shift[0],
        a.apex[1] + shift[1],
        a.apex[2] + shift[2],
    ];
    assert!(
        approx3(expected, b.apex, 1e-3),
        "{expected:?} vs {:?}",
        b.apex
    );
}

#[test]
fn uniform_scale_invariance() {
    let (p, t) = grid_patch([0.0, 0.2, -0.1, 0.1, 0.3, 0.0, -0.2, 0.1, 0.05]);
    let a = build_cone(&p, &t).unwrap();
    for s in [0.5f32, 2.5, 40.0] {
        let scaled: Vec<[f32; 3]> = p.iter().map(|v| v.map(|c| c * s)).collect();
        let b = build_cone(&scaled, &t).unwrap();
        assert!(approx3(a.axis, b.axis, EPS));
        assert!(approx(a.cos_half_angle, b.cos_half_angle, EPS));
        assert!(approx3(a.apex.map(|c| c * s), b.apex, 1e-4 * s));
    }
}

#[test]
fn rejects_nan_and_inf_positions() {
    let (mut p, t) = single();
    p[1][2] = f32::NAN;
    assert_eq!(build_cone(&p, &t), Err(ConeError::NonFinite { index: 1 }));
    p[1][2] = 0.0;
    p[2][0] = f32::INFINITY;
    assert_eq!(build_cone(&p, &t), Err(ConeError::NonFinite { index: 2 }));
    p[2][0] = f32::NEG_INFINITY;
    assert_eq!(build_cone(&p, &t), Err(ConeError::NonFinite { index: 2 }));
}

#[test]
fn rejects_empty_triangle_list() {
    let (p, _) = single();
    assert_eq!(build_cone(&p, &[]), Err(ConeError::Empty));
    assert_eq!(build_cone(&[], &[]), Err(ConeError::Empty));
}

#[test]
fn rejects_out_of_range_indices() {
    let (p, _) = single();
    assert_eq!(
        build_cone(&p, &[[0, 1, 2], [0, 1, 3]]),
        Err(ConeError::IndexOutOfRange { index: 1 })
    );
    assert_eq!(
        build_cone(&p, &[[u32::MAX, 1, 2]]),
        Err(ConeError::IndexOutOfRange { index: 0 })
    );
    assert_eq!(
        build_cone(&[], &[[0, 0, 0]]),
        Err(ConeError::IndexOutOfRange { index: 0 })
    );
}

#[test]
fn degenerate_triangles_are_skipped() {
    let mut p = single().0;
    p.push([2.0, 2.0, 0.0]);
    p.push([4.0, 4.0, 7.0]);
    // Collinear (0,1,1)... and repeated-index triangles mixed with one valid triangle.
    let t = vec![[0, 0, 1], [0, 3, 3], [0, 1, 2], [4, 4, 4]];
    let cone = build_cone(&p, &t).unwrap();
    let reference = build_cone(&p, &[[0, 1, 2]]).unwrap();
    assert_eq!(cone, reference);
}

#[test]
fn all_degenerate_is_an_error() {
    let p = vec![[0.0, 0.0, 0.0], [1.0, 1.0, 1.0], [2.0, 2.0, 2.0]];
    assert_eq!(
        build_cone(&p, &[[0, 1, 2], [1, 1, 2]]),
        Err(ConeError::DegenerateTriangle { index: 0 })
    );
}

#[test]
fn result_is_independent_of_triangle_order() {
    let (p, t) = grid_patch([0.0, 0.2, -0.1, 0.1, 0.3, 0.0, -0.2, 0.1, 0.05]);
    let a = build_cone(&p, &t).unwrap();
    let mut reversed = t.clone();
    reversed.reverse();
    let mut shuffled = t.clone();
    shuffled.rotate_left(3);
    shuffled.swap(0, 5);
    for order in [reversed, shuffled] {
        let b = build_cone(&p, &order).unwrap();
        assert!(approx3(a.axis, b.axis, EPS));
        assert!(approx(a.cos_half_angle, b.cos_half_angle, EPS));
        assert!(approx3(a.apex, b.apex, EPS));
    }
}

#[test]
fn output_is_deterministic() {
    let (p, t) = cube_corner();
    let a = build_cone(&p, &t).unwrap();
    for _ in 0..10 {
        let b = build_cone(&p, &t).unwrap();
        assert_eq!(a.axis.map(f32::to_bits), b.axis.map(f32::to_bits));
        assert_eq!(a.cos_half_angle.to_bits(), b.cos_half_angle.to_bits());
        assert_eq!(a.apex.map(f32::to_bits), b.apex.map(f32::to_bits));
    }
}

#[test]
fn apex_lies_behind_every_triangle_plane() {
    let (p, t) = grid_patch([0.0, 0.3, -0.2, 0.25, -0.1, 0.0, -0.3, 0.2, 0.1]);
    let cone = build_cone(&p, &t).unwrap();
    assert!(cone.is_cullable());
    for tri in &t {
        let [a, b, c] = tri.map(|i| p[i as usize]);
        let n = triangle_normal(a, b, c).unwrap();
        for v in [a, b, c] {
            assert!(dot(n, sub(cone.apex, v)) <= 0.0);
        }
        assert!(dot(n, cone.axis) >= cone.cos_half_angle);
    }
}

#[test]
fn invalid_cones_and_eyes_never_cull() {
    let (p, t) = single();
    let cone = build_cone(&p, &t).unwrap();
    let behind = [0.2, 0.2, -5.0];
    assert!(is_backfacing(&cone, behind));
    assert!(!is_backfacing(&cone, [f32::NAN, 0.0, -5.0]));
    assert!(!is_backfacing(&cone, [0.0, 0.0, f32::NEG_INFINITY]));
    let mut bad = cone;
    bad.cos_half_angle = f32::NAN;
    assert!(!is_backfacing(&bad, behind));
    bad.cos_half_angle = 1.5;
    assert!(!is_backfacing(&bad, behind));
    let mut bad = cone;
    bad.axis = [0.0; 3];
    assert!(!is_backfacing(&bad, behind));
    let mut bad = cone;
    bad.apex = [f32::INFINITY, 0.0, 0.0];
    assert!(!is_backfacing(&bad, behind));
}

#[test]
fn normal_cone_new_validates() {
    assert_eq!(
        NormalCone::new([0.0; 3], 0.5, [0.0; 3]),
        Err(ConeError::ZeroAxis)
    );
    assert_eq!(
        NormalCone::new([f32::NAN, 0.0, 1.0], 0.5, [0.0; 3]),
        Err(ConeError::NonFinite { index: 0 })
    );
    assert_eq!(
        NormalCone::new([0.0, 0.0, 1.0], f32::INFINITY, [0.0; 3]),
        Err(ConeError::NonFinite { index: 1 })
    );
    assert_eq!(
        NormalCone::new([0.0, 0.0, 1.0], 0.5, [0.0, f32::NAN, 0.0]),
        Err(ConeError::NonFinite { index: 2 })
    );
    let cone = NormalCone::new([0.0, 0.0, 2.0], -0.3, [0.0; 3]).unwrap();
    assert_eq!(cone.axis, [0.0, 0.0, 1.0]);
    assert_eq!(cone.cos_half_angle, NEVER_CULLABLE_COS);
    assert!(!is_backfacing(&cone, [0.0, 0.0, -10.0]));
}

fn to_f64(v: [f32; 3]) -> [f64; 3] {
    v.map(f64::from)
}

fn sub64(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn dot64(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// `f64` unit normal of the `f32` triangle `(a, b, c)`.
fn normal64(a: [f32; 3], b: [f32; 3], c: [f32; 3]) -> Option<[f64; 3]> {
    let (a, b, c) = (to_f64(a), to_f64(b), to_f64(c));
    let (e1, e2) = (sub64(b, a), sub64(c, a));
    let n = [
        e1[1] * e2[2] - e1[2] * e2[1],
        e1[2] * e2[0] - e1[0] * e2[2],
        e1[0] * e2[1] - e1[1] * e2[0],
    ];
    let l = dot64(n, n).sqrt();
    (l > 1e-6).then(|| [n[0] / l, n[1] / l, n[2] / l])
}

/// Largest `f64` plane distance `dot(n, p - v)` over every vertex of every triangle.
fn max_plane_distance(positions: &[[f32; 3]], triangles: &[[u32; 3]], p: [f32; 3]) -> f64 {
    let mut worst = f64::NEG_INFINITY;
    for t in triangles {
        let [a, b, c] = t.map(|i| positions[i as usize]);
        if let Some(n) = normal64(a, b, c) {
            for v in [a, b, c] {
                worst = worst.max(dot64(n, sub64(to_f64(p), to_f64(v))));
            }
        }
    }
    worst
}

/// HR-G2601 reproducer: a wide (`min_dot ~ 0.0049`) cone whose `f64` apex was behind every
/// plane but whose `f32`-rounded apex landed in front of `tri1`, culling a visible eye.
#[test]
fn wide_cone_rounded_apex_stays_behind_planes() {
    let positions = vec![
        [-0.0, -3.015_778_5, 4.892_263],
        [0.455_530_08, -3.246_393, 4.750_103_5],
        [-0.270_907, -3.402_184_7, 4.651_016_7],
        [0.0, 3.015_778_5, -4.892_263],
        [-0.455_530_08, 3.246_393, -4.750_103_5],
        [-0.270_907, 2.626_647, -5.129_088],
    ];
    let triangles = vec![[0, 1, 2], [3, 4, 5]];
    let cone = build_cone(&positions, &triangles).unwrap();
    assert!(
        max_plane_distance(&positions, &triangles, cone.apex) <= 0.0,
        "stored apex {:?} is in front of a triangle plane",
        cone.apex
    );
    let eye = [-599.544_07, -858.171_14, -529.009_6];
    assert!(max_plane_distance(&positions, &triangles, eye) > 0.0);
    assert!(
        !is_backfacing(&cone, eye),
        "cone {cone:?} culled eye {eye:?} that sees a front face"
    );
}

/// Rotated two-triangle meshlets with `min_dot` in `0.005..=0.02`: the stored `f32` apex must
/// lie behind every plane, and every cull must be confirmed by an `f64` brute force.
#[test]
fn rotated_wide_cones_never_false_cull() {
    let mut rng = Lcg(0x0601_c0de);
    let mut culled = 0usize;
    for &min_dot in &[0.005f32, 0.0075, 0.01, 0.015, 0.02] {
        let s = (1.0 - min_dot * min_dot).sqrt();
        for case in 0..300 {
            let axis = normalize([rng.unit(), rng.unit(), rng.unit() + 1e-3]);
            let helper = if axis[0].abs() < 0.9 {
                [1.0, 0.0, 0.0]
            } else {
                [0.0, 1.0, 0.0]
            };
            let u = normalize(cross(helper, axis));
            let mut positions = Vec::new();
            let mut triangles = Vec::new();
            for sign in [1.0f32, -1.0] {
                let n: [f32; 3] = std::array::from_fn(|k| min_dot * axis[k] + sign * s * u[k]);
                let base = positions.len();
                push_tangent_triangle(n, &mut positions, &mut triangles);
                // Scale the tangent triangle out to radius ~5, like the reproducer.
                for p in &mut positions[base..] {
                    *p = p.map(|c| c * 5.0);
                }
            }
            let cone = build_cone(&positions, &triangles).unwrap();
            if !cone.is_cullable() {
                continue;
            }
            assert!(
                max_plane_distance(&positions, &triangles, cone.apex) <= 0.0,
                "min_dot {min_dot} case {case}: apex {:?} in front of a plane",
                cone.apex
            );
            // Eyes jittered around the apex and deep inside the anti-cone.
            let scale = cone.apex.iter().fold(1.0f32, |m, c| m.max(c.abs()));
            for e in 0..20 {
                let back = scale * (e as f32) * 0.05;
                let jitter = scale * 1e-4;
                let eye: [f32; 3] = std::array::from_fn(|k| {
                    cone.apex[k] - cone.axis[k] * back + rng.unit() * jitter
                });
                if is_backfacing(&cone, eye) {
                    culled += 1;
                    assert!(
                        max_plane_distance(&positions, &triangles, eye) < 0.0,
                        "min_dot {min_dot} case {case}: cone {cone:?} culled eye {eye:?}"
                    );
                }
            }
        }
    }
    assert!(
        culled > 0,
        "wide cones should still cull deep anti-cone eyes"
    );
}
