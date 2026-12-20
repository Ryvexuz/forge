use std::f64::consts::{FRAC_PI_2, FRAC_PI_3, PI};

use render::frustum::{
    Aabb, Containment, DepthRange, Frustum, FrustumError, PLANE_FAR, PLANE_NEAR, Plane, Sphere,
    look_at_rh, mul_mat4, perspective_rh,
};

fn standard_frustum() -> Frustum {
    Frustum::from_perspective(
        FRAC_PI_2,
        1.0,
        1.0,
        100.0,
        [0.0, 0.0, 0.0],
        [0.0, 0.0, -1.0],
        [0.0, 1.0, 0.0],
    )
    .expect("standard perspective frustum should be valid")
}

fn approx_eq(a: f64, b: f64, eps: f64) -> bool {
    (a - b).abs() <= eps
}

fn vec3_approx_eq(a: [f64; 3], b: [f64; 3], eps: f64) -> bool {
    approx_eq(a[0], b[0], eps) && approx_eq(a[1], b[1], eps) && approx_eq(a[2], b[2], eps)
}

fn assert_planes_approx_eq(a: &Frustum, b: &Frustum, eps: f64) {
    for i in 0..6 {
        assert!(
            vec3_approx_eq(a.planes[i].n, b.planes[i].n, eps),
            "plane {i} normal mismatch: {:?} vs {:?}",
            a.planes[i].n,
            b.planes[i].n
        );
        assert!(
            approx_eq(a.planes[i].d, b.planes[i].d, eps),
            "plane {i} offset mismatch: {} vs {}",
            a.planes[i].d,
            b.planes[i].d
        );
    }
}

fn ortho_rh_gl(left: f64, right: f64, bottom: f64, top: f64, near: f64, far: f64) -> [f64; 16] {
    let rml = right - left;
    let tmb = top - bottom;
    let fmn = far - near;
    [
        2.0 / rml,
        0.0,
        0.0,
        0.0,
        0.0,
        2.0 / tmb,
        0.0,
        0.0,
        0.0,
        0.0,
        -2.0 / fmn,
        0.0,
        -(right + left) / rml,
        -(top + bottom) / tmb,
        -(far + near) / fmn,
        1.0,
    ]
}

fn frustum_off_center_zo(
    left: f64,
    right: f64,
    bottom: f64,
    top: f64,
    near: f64,
    far: f64,
) -> [f64; 16] {
    let rml = right - left;
    let tmb = top - bottom;
    let fmn = far - near;
    [
        2.0 * near / rml,
        0.0,
        0.0,
        0.0,
        0.0,
        2.0 * near / tmb,
        0.0,
        0.0,
        (right + left) / rml,
        (top + bottom) / tmb,
        -far / fmn,
        -1.0,
        0.0,
        0.0,
        -far * near / fmn,
        0.0,
    ]
}

// 1. Box strictly in front of camera inside frustum is Inside.
#[test]
fn box_in_front_is_inside() {
    let f = standard_frustum();
    let aabb = Aabb::new([-1.0, -1.0, -12.0], [1.0, 1.0, -8.0]).unwrap();
    assert_eq!(f.test_aabb(&aabb).unwrap(), Containment::Inside);
}

// 2. Box behind the camera is Outside.
#[test]
fn box_behind_camera_is_outside() {
    let f = standard_frustum();
    let aabb = Aabb::new([-1.0, -1.0, 2.0], [1.0, 1.0, 10.0]).unwrap();
    assert_eq!(f.test_aabb(&aabb).unwrap(), Containment::Outside);
}

// 3. Box strictly beyond the far plane is Outside.
#[test]
fn box_beyond_far_plane_is_outside() {
    let f = standard_frustum();
    let aabb = Aabb::new([-5.0, -5.0, -120.0], [5.0, 5.0, -101.0]).unwrap();
    assert_eq!(f.test_aabb(&aabb).unwrap(), Containment::Outside);
}

// 4. Box between camera eye and near plane is Outside.
#[test]
fn box_in_front_of_near_plane_is_outside() {
    let f = standard_frustum();
    let aabb = Aabb::new([-0.1, -0.1, -0.9], [0.1, 0.1, -0.2]).unwrap();
    assert_eq!(f.test_aabb(&aabb).unwrap(), Containment::Outside);
}

// 5. Boxes outside each lateral plane (Left, Right, Bottom, Top) are Outside.
#[test]
fn box_outside_each_lateral_plane() {
    let f = standard_frustum();
    // At z = -10 with 90-degree fov and aspect 1, frustum spans [-10, 10] in X and Y.
    let left_out = Aabb::new([-20.0, -1.0, -12.0], [-13.0, 1.0, -8.0]).unwrap();
    let right_out = Aabb::new([13.0, -1.0, -12.0], [20.0, 1.0, -8.0]).unwrap();
    let bottom_out = Aabb::new([-1.0, -20.0, -12.0], [1.0, -13.0, -8.0]).unwrap();
    let top_out = Aabb::new([-1.0, 13.0, -12.0], [1.0, 20.0, -8.0]).unwrap();

    assert_eq!(f.test_aabb(&left_out).unwrap(), Containment::Outside);
    assert_eq!(f.test_aabb(&right_out).unwrap(), Containment::Outside);
    assert_eq!(f.test_aabb(&bottom_out).unwrap(), Containment::Outside);
    assert_eq!(f.test_aabb(&top_out).unwrap(), Containment::Outside);
}

// 6. Boxes straddling each of the 6 planes return Intersecting.
#[test]
fn box_straddling_each_plane_is_intersecting() {
    let f = standard_frustum();

    let straddle_near = Aabb::new([-0.2, -0.2, -2.0], [0.2, 0.2, -0.5]).unwrap();
    let straddle_far = Aabb::new([-1.0, -1.0, -105.0], [1.0, 1.0, -95.0]).unwrap();
    let straddle_left = Aabb::new([-12.0, -1.0, -11.0], [-8.0, 1.0, -9.0]).unwrap();
    let straddle_right = Aabb::new([8.0, -1.0, -11.0], [12.0, 1.0, -9.0]).unwrap();
    let straddle_bottom = Aabb::new([-1.0, -12.0, -11.0], [1.0, -8.0, -9.0]).unwrap();
    let straddle_top = Aabb::new([-1.0, 8.0, -11.0], [1.0, 12.0, -9.0]).unwrap();

    for (label, aabb) in [
        ("near", straddle_near),
        ("far", straddle_far),
        ("left", straddle_left),
        ("right", straddle_right),
        ("bottom", straddle_bottom),
        ("top", straddle_top),
    ] {
        assert_eq!(
            f.test_aabb(&aabb).unwrap(),
            Containment::Intersecting,
            "box straddling {label} plane should be Intersecting"
        );
    }
}

// 7. A huge box completely containing the frustum is never culled (returns Intersecting).
#[test]
fn box_enclosing_entire_frustum_is_intersecting() {
    let f = standard_frustum();
    let huge = Aabb::new([-1000.0, -1000.0, -1000.0], [1000.0, 1000.0, 1000.0]).unwrap();
    assert_eq!(f.test_aabb(&huge).unwrap(), Containment::Intersecting);
}

// 8. Sphere signed-distance classification: Inside, Intersecting, Outside.
#[test]
fn sphere_inside_intersecting_outside() {
    let f = standard_frustum();

    let inside = Sphere::new([0.0, 0.0, -20.0], 2.0).unwrap();
    let straddle_near = Sphere::new([0.0, 0.0, -1.5], 1.0).unwrap();
    let straddle_far = Sphere::new([0.0, 0.0, -100.5], 1.0).unwrap();
    let straddle_right = Sphere::new([10.5, 0.0, -10.0], 1.0).unwrap();
    let behind = Sphere::new([0.0, 0.0, 5.0], 1.0).unwrap();
    let far_right = Sphere::new([25.0, 0.0, -10.0], 1.0).unwrap();

    assert_eq!(f.test_sphere(&inside).unwrap(), Containment::Inside);
    assert_eq!(
        f.test_sphere(&straddle_near).unwrap(),
        Containment::Intersecting
    );
    assert_eq!(
        f.test_sphere(&straddle_far).unwrap(),
        Containment::Intersecting
    );
    assert_eq!(
        f.test_sphere(&straddle_right).unwrap(),
        Containment::Intersecting
    );
    assert_eq!(f.test_sphere(&behind).unwrap(), Containment::Outside);
    assert_eq!(f.test_sphere(&far_right).unwrap(), Containment::Outside);
}

// 9. Zero-radius sphere matches test_point behavior.
#[test]
fn sphere_zero_radius_matches_point() {
    let f = standard_frustum();
    let pts = [
        [0.0, 0.0, -10.0],
        [0.0, 0.0, 0.0],
        [5.0, 5.0, -20.0],
        [15.0, 0.0, -10.0],
        [0.0, 0.0, -101.0],
    ];
    for p in pts {
        let s = Sphere::new(p, 0.0).unwrap();
        let expected = if f.test_point(p) {
            Containment::Inside
        } else {
            Containment::Outside
        };
        assert_eq!(f.test_sphere(&s).unwrap(), expected);
    }
}

// 10. test_point for interior, boundary, exterior, and non-finite inputs.
#[test]
fn point_inside_outside_and_non_finite() {
    let f = standard_frustum();
    assert!(f.test_point([0.0, 0.0, -10.0]));
    assert!(f.test_point([0.0, 0.0, -1.0])); // on near plane
    assert!(f.test_point([0.0, 0.0, -100.0])); // on far plane
    assert!(!f.test_point([0.0, 0.0, 0.0])); // camera eye
    assert!(!f.test_point([0.0, 0.0, -0.999]));
    assert!(!f.test_point([0.0, 0.0, -100.001]));
    assert!(!f.test_point([10.1, 0.0, -10.0]));
    assert!(!f.test_point([f64::NAN, 0.0, -10.0]));
    assert!(!f.test_point([0.0, f64::INFINITY, -10.0]));
    assert!(!f.test_point([0.0, 0.0, f64::NEG_INFINITY]));
}

// 11. GL [-1, 1] and D3D/wgpu [0, 1] projections yield equivalent frustums and culling results.
#[test]
fn gl_vs_zero_to_one_equivalence() {
    let view = look_at_rh([3.0, 4.0, 5.0], [-2.0, 1.0, -8.0], [0.0, 1.0, 0.0]).unwrap();
    let proj_gl = perspective_rh(
        FRAC_PI_3,
        16.0 / 9.0,
        0.5,
        250.0,
        DepthRange::NegativeOneToOne,
    )
    .unwrap();
    let proj_zo = perspective_rh(FRAC_PI_3, 16.0 / 9.0, 0.5, 250.0, DepthRange::ZeroToOne).unwrap();

    let f_gl =
        Frustum::from_view_proj(mul_mat4(proj_gl, view), DepthRange::NegativeOneToOne).unwrap();
    let f_zo = Frustum::from_view_proj(mul_mat4(proj_zo, view), DepthRange::ZeroToOne).unwrap();

    assert_planes_approx_eq(&f_gl, &f_zo, 1e-9);

    let c_gl = f_gl.corners();
    let c_zo = f_zo.corners();
    for i in 0..8 {
        assert!(vec3_approx_eq(c_gl[i], c_zo[i], 1e-9));
    }

    let boxes: Vec<Aabb> = (-4..=4)
        .map(|i| {
            let x = i as f64 * 3.0;
            Aabb::new([x - 1.0, -1.0, -10.0], [x + 1.0, 2.0, -2.0]).unwrap()
        })
        .collect();
    assert_eq!(f_gl.cull_aabbs(&boxes), f_zo.cull_aabbs(&boxes));
}

// 12. Reversed-Z [0, 1] extraction matches standard ZeroToOne (including near/far plane order and corners).
#[test]
fn reversed_z_zero_to_one_equivalence() {
    let view = look_at_rh([-5.0, 2.0, 10.0], [1.0, 0.0, -4.0], [0.1, 1.0, 0.0]).unwrap();
    let proj_zo = perspective_rh(1.1, 4.0 / 3.0, 0.25, 500.0, DepthRange::ZeroToOne).unwrap();
    let proj_rzo =
        perspective_rh(1.1, 4.0 / 3.0, 0.25, 500.0, DepthRange::ReversedZeroToOne).unwrap();

    let f_zo = Frustum::from_view_proj(mul_mat4(proj_zo, view), DepthRange::ZeroToOne).unwrap();
    let f_rzo =
        Frustum::from_view_proj(mul_mat4(proj_rzo, view), DepthRange::ReversedZeroToOne).unwrap();

    assert_planes_approx_eq(&f_zo, &f_rzo, 1e-9);
    // Also verify analytic from_perspective matches ReversedZeroToOne matrix extraction tightly.
    let f_direct = Frustum::from_perspective(
        1.1,
        4.0 / 3.0,
        0.25,
        500.0,
        [-5.0, 2.0, 10.0],
        [1.0, 0.0, -4.0],
        [0.1, 1.0, 0.0],
    )
    .unwrap();
    assert_planes_approx_eq(&f_direct, &f_rzo, 1e-12);

    let c_zo = f_zo.corners();
    let c_rzo = f_rzo.corners();
    for i in 0..8 {
        assert!(
            vec3_approx_eq(c_zo[i], c_rzo[i], 1e-9),
            "corner {i} mismatch: {:?} vs {:?}",
            c_zo[i],
            c_rzo[i]
        );
    }

    // Verify planes[PLANE_NEAR] is genuinely near and planes[PLANE_FAR] is genuinely far.
    let near_pt = c_rzo[0];
    let far_pt = c_rzo[4];
    assert!(f_rzo.planes[PLANE_NEAR].signed_distance(near_pt).abs() <= 1e-9);
    assert!(f_rzo.planes[PLANE_FAR].signed_distance(far_pt).abs() <= 1e-9);
    assert!(f_rzo.planes[PLANE_NEAR].signed_distance(far_pt) > 100.0);
    assert!(f_rzo.planes[PLANE_FAR].signed_distance(near_pt) > 100.0);
}

// 13. Reversed-Z GL [-1, 1] extraction matches standard GL.
#[test]
fn reversed_z_negative_one_to_one_equivalence() {
    let view = look_at_rh([0.0, 3.0, 6.0], [0.0, 0.0, -5.0], [0.0, 1.0, 0.0]).unwrap();
    let proj_gl = perspective_rh(FRAC_PI_3, 1.5, 0.5, 120.0, DepthRange::NegativeOneToOne).unwrap();
    let proj_rgl = perspective_rh(
        FRAC_PI_3,
        1.5,
        0.5,
        120.0,
        DepthRange::ReversedNegativeOneToOne,
    )
    .unwrap();

    let f_gl =
        Frustum::from_view_proj(mul_mat4(proj_gl, view), DepthRange::NegativeOneToOne).unwrap();
    let f_rgl = Frustum::from_view_proj(
        mul_mat4(proj_rgl, view),
        DepthRange::ReversedNegativeOneToOne,
    )
    .unwrap();

    assert_planes_approx_eq(&f_gl, &f_rgl, 1e-9);
}

// 14. Corner reconstruction matches analytic perspective corners and obeys <= 1e-9 plane invariant.
#[test]
fn corner_reconstruction_and_plane_invariant() {
    let f = Frustum::from_perspective(
        FRAC_PI_2,
        2.0,
        1.0,
        10.0,
        [0.0, 0.0, 0.0],
        [0.0, 0.0, -1.0],
        [0.0, 1.0, 0.0],
    )
    .unwrap();

    // At near = 1 (fov_y = 90 deg, aspect = 2): half_h = 1, half_w = 2.
    // At far = 10: half_h = 10, half_w = 20.
    let expected = [
        [-2.0, -1.0, -1.0],
        [2.0, -1.0, -1.0],
        [2.0, 1.0, -1.0],
        [-2.0, 1.0, -1.0],
        [-20.0, -10.0, -10.0],
        [20.0, -10.0, -10.0],
        [20.0, 10.0, -10.0],
        [-20.0, 10.0, -10.0],
    ];
    let corners = f.corners();
    for i in 0..8 {
        assert!(
            vec3_approx_eq(corners[i], expected[i], 1e-12),
            "corner {i}: got {:?}, expected {:?}",
            corners[i],
            expected[i]
        );
    }

    for (ci, c) in corners.iter().enumerate() {
        for (pi, plane) in f.planes.iter().enumerate() {
            let d = plane.signed_distance(*c);
            assert!(
                d >= -1e-9,
                "corner {ci} violated plane {pi} invariant: signed_distance = {d}"
            );
        }
    }
}

// 15. Orthographic projection matrix extracts exact planes and corners.
#[test]
fn corner_reconstruction_orthographic() {
    let m = ortho_rh_gl(-4.0, 6.0, -3.0, 5.0, 2.0, 22.0);
    let f = Frustum::from_view_proj(m, DepthRange::NegativeOneToOne).unwrap();
    let expected = [
        [-4.0, -3.0, -2.0],
        [6.0, -3.0, -2.0],
        [6.0, 5.0, -2.0],
        [-4.0, 5.0, -2.0],
        [-4.0, -3.0, -22.0],
        [6.0, -3.0, -22.0],
        [6.0, 5.0, -22.0],
        [-4.0, 5.0, -22.0],
    ];
    let corners = f.corners();
    for i in 0..8 {
        assert!(vec3_approx_eq(corners[i], expected[i], 1e-12));
        for plane in &f.planes {
            assert!(plane.signed_distance(corners[i]) >= -1e-9);
        }
    }
    assert_eq!(
        f.test_aabb(&Aabb::new([-3.0, -2.0, -20.0], [5.0, 4.0, -3.0]).unwrap())
            .unwrap(),
        Containment::Inside
    );
    assert_eq!(
        f.test_aabb(&Aabb::new([7.0, 0.0, -10.0], [9.0, 1.0, -5.0]).unwrap())
            .unwrap(),
        Containment::Outside
    );
}

// 16. Arbitrarily rotated and translated camera frustum satisfies corner & containment checks.
#[test]
fn rotated_and_translated_camera_frustum() {
    let eye = [10.0, 20.0, -15.0];
    let target = [13.0, 18.0, -11.0]; // forward = (3, -2, 4) / sqrt(29)
    let up = [0.2, 1.0, -0.1];
    let f = Frustum::from_perspective(FRAC_PI_3, 1.6, 1.0, 50.0, eye, target, up).unwrap();

    // All 8 corners lie on or inside every plane within 1e-9.
    let corners = f.corners();
    for c in corners {
        for plane in &f.planes {
            assert!(plane.signed_distance(c) >= -1e-9);
        }
    }

    // Center of frustum is strictly inside.
    let mut center = [0.0; 3];
    for c in corners {
        center[0] += c[0] / 8.0;
        center[1] += c[1] / 8.0;
        center[2] += c[2] / 8.0;
    }
    assert!(f.test_point(center));
    let small_box = Aabb::new(
        [center[0] - 0.5, center[1] - 0.5, center[2] - 0.5],
        [center[0] + 0.5, center[1] + 0.5, center[2] + 0.5],
    )
    .unwrap();
    assert_eq!(f.test_aabb(&small_box).unwrap(), Containment::Inside);

    // A box behind the eye (opposite to view direction) is Outside.
    let behind_center = [eye[0] - 6.0, eye[1] + 4.0, eye[2] - 8.0];
    let behind_box = Aabb::new(
        [
            behind_center[0] - 0.5,
            behind_center[1] - 0.5,
            behind_center[2] - 0.5,
        ],
        [
            behind_center[0] + 0.5,
            behind_center[1] + 0.5,
            behind_center[2] + 0.5,
        ],
    )
    .unwrap();
    assert_eq!(f.test_aabb(&behind_box).unwrap(), Containment::Outside);
}

// 17. Batch cull returns visible indices in strict ascending order and handles empty/invalid entries.
#[test]
fn batch_cull_aabbs_ordering_and_filtering() {
    let f = standard_frustum();
    assert!(f.cull_aabbs(&[]).is_empty());

    let boxes = [
        Aabb::new([-1.0, -1.0, 5.0], [1.0, 1.0, 10.0]).unwrap(), // 0: Outside (behind)
        Aabb::new([-1.0, -1.0, -12.0], [1.0, 1.0, -8.0]).unwrap(), // 1: Inside
        Aabb::new([-1.0, -1.0, -120.0], [1.0, 1.0, -110.0]).unwrap(), // 2: Outside (far)
        Aabb::new([-0.5, -0.5, -2.0], [0.5, 0.5, -0.5]).unwrap(), // 3: Intersecting (near)
        Aabb {
            min: [5.0, 0.0, -10.0],
            max: [1.0, 1.0, -8.0],
        }, // 4: Invalid (inverted) -> skipped
        Aabb::new([-2.0, -2.0, -50.0], [2.0, 2.0, -40.0]).unwrap(), // 5: Inside
        Aabb::new([40.0, 40.0, -12.0], [50.0, 50.0, -8.0]).unwrap(), // 6: Outside (right/top)
        Aabb::new([8.0, -1.0, -11.0], [12.0, 1.0, -9.0]).unwrap(), // 7: Intersecting (right)
    ];

    let visible = f.cull_aabbs(&boxes);
    assert_eq!(visible, vec![1, 3, 5, 7]);
}

// 18. Conservative AABB invariant: never culls a visible box, and Inside implies all 8 corners inside.
#[test]
fn conservative_aabb_invariant_many_boxes() {
    let f = Frustum::from_perspective(
        1.0,
        1.4,
        1.0,
        40.0,
        [4.0, -3.0, 7.0],
        [-2.0, 1.0, -10.0],
        [0.0, 1.0, 0.2],
    )
    .unwrap();

    // Deterministic xorshift64 PRNG so test is 100% reproducible across platforms.
    let mut state: u64 = 0x5EED_CAFE_1234_5678;
    let mut next_f64 = || -> f64 {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state as f64) / (u64::MAX as f64)
    };

    let mut inside_count = 0usize;
    let mut intersecting_count = 0usize;
    let mut outside_count = 0usize;

    for _ in 0..500 {
        let cx = next_f64() * 60.0 - 30.0;
        let cy = next_f64() * 60.0 - 30.0;
        let cz = next_f64() * 60.0 - 45.0;
        let hx = next_f64() * 4.0 + 0.1;
        let hy = next_f64() * 4.0 + 0.1;
        let hz = next_f64() * 4.0 + 0.1;
        let aabb = Aabb::new([cx - hx, cy - hy, cz - hz], [cx + hx, cy + hy, cz + hz]).unwrap();

        let result = f.test_aabb(&aabb).unwrap();
        let box_corners = [
            [aabb.min[0], aabb.min[1], aabb.min[2]],
            [aabb.max[0], aabb.min[1], aabb.min[2]],
            [aabb.min[0], aabb.max[1], aabb.min[2]],
            [aabb.max[0], aabb.max[1], aabb.min[2]],
            [aabb.min[0], aabb.min[1], aabb.max[2]],
            [aabb.max[0], aabb.min[1], aabb.max[2]],
            [aabb.min[0], aabb.max[1], aabb.max[2]],
            [aabb.max[0], aabb.max[1], aabb.max[2]],
        ];

        let any_corner_inside = box_corners.iter().any(|&p| f.test_point(p));
        let center_inside = f.test_point([cx, cy, cz]);

        if any_corner_inside || center_inside {
            assert_ne!(
                result,
                Containment::Outside,
                "conservative test culled a visible box: {aabb:?}"
            );
        }
        if result == Containment::Inside {
            for c in box_corners {
                assert!(
                    f.test_point(c),
                    "Inside box had a corner outside frustum: {c:?}"
                );
            }
            inside_count += 1;
        } else if result == Containment::Intersecting {
            intersecting_count += 1;
        } else {
            outside_count += 1;
        }
    }

    assert!(inside_count > 0);
    assert!(intersecting_count > 0);
    assert!(outside_count > 0);
}

// 19. Deterministic results across repeated constructions and calls.
#[test]
fn deterministic_results_across_calls() {
    let f1 = Frustum::from_perspective(
        1.2,
        1.77,
        0.1,
        500.0,
        [1.0, 2.0, 3.0],
        [-4.0, 0.5, -12.0],
        [0.0, 1.0, 0.0],
    )
    .unwrap();
    let f2 = Frustum::from_perspective(
        1.2,
        1.77,
        0.1,
        500.0,
        [1.0, 2.0, 3.0],
        [-4.0, 0.5, -12.0],
        [0.0, 1.0, 0.0],
    )
    .unwrap();

    assert_eq!(f1, f2);
    assert_eq!(f1.corners(), f2.corners());

    let boxes: Vec<Aabb> = (0..32)
        .map(|i| {
            let v = i as f64 - 16.0;
            Aabb::new([v, -2.0, -20.0], [v + 1.5, 2.0, -5.0]).unwrap()
        })
        .collect();
    assert_eq!(f1.cull_aabbs(&boxes), f2.cull_aabbs(&boxes));
}

// 20. Rejects non-finite matrices (NaN, +Inf, -Inf).
#[test]
fn rejects_non_finite_matrix() {
    let proj = perspective_rh(FRAC_PI_2, 1.0, 1.0, 100.0, DepthRange::ZeroToOne).unwrap();
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let mut m = proj;
        m[7] = bad;
        assert_eq!(
            Frustum::from_view_proj(m, DepthRange::ZeroToOne),
            Err(FrustumError::NonFiniteMatrix)
        );
    }
}

// 21. Rejects degenerate planes (|n| < 1e-12), including zero matrix and sub-epsilon scaled matrix.
#[test]
fn rejects_degenerate_planes() {
    let zero = [0.0; 16];
    assert!(matches!(
        Frustum::from_view_proj(zero, DepthRange::NegativeOneToOne),
        Err(FrustumError::DegeneratePlane { .. })
    ));

    // Tiny matrix whose plane normals have |n| ~ 1e-13 < 1e-12.
    let mut tiny = perspective_rh(FRAC_PI_2, 1.0, 1.0, 10.0, DepthRange::ZeroToOne).unwrap();
    for v in &mut tiny {
        *v *= 1e-13;
    }
    assert!(matches!(
        Frustum::from_view_proj(tiny, DepthRange::ZeroToOne),
        Err(FrustumError::DegeneratePlane { .. })
    ));

    // Infinite far reversed-Z matrix has row2 = [0, 0, 0, near], so far plane has |n| = 0.
    let inf_rev_z = [
        1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, -1.0, 0.0, 0.0, 0.1, 0.0,
    ];
    assert_eq!(
        Frustum::from_view_proj(inf_rev_z, DepthRange::ReversedZeroToOne),
        Err(FrustumError::DegeneratePlane { index: PLANE_FAR })
    );
}

// 22. Rejects fov_y outside (0, pi) and non-finite fov_y.
#[test]
fn rejects_invalid_fov_y() {
    for bad_fov in [0.0, -0.1, PI, PI + 0.5, f64::NAN, f64::INFINITY] {
        let err = Frustum::from_perspective(
            bad_fov,
            1.0,
            1.0,
            100.0,
            [0.0, 0.0, 0.0],
            [0.0, 0.0, -1.0],
            [0.0, 1.0, 0.0],
        );
        assert_eq!(err, Err(FrustumError::InvalidFovY), "fov={bad_fov}");
    }
}

// 23. Rejects aspect <= 0 and non-finite aspect.
#[test]
fn rejects_invalid_aspect() {
    for bad_aspect in [0.0, -1.5, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let err = Frustum::from_perspective(
            FRAC_PI_2,
            bad_aspect,
            1.0,
            100.0,
            [0.0, 0.0, 0.0],
            [0.0, 0.0, -1.0],
            [0.0, 1.0, 0.0],
        );
        assert_eq!(err, Err(FrustumError::InvalidAspect), "aspect={bad_aspect}");
    }
}

// 24. Rejects near <= 0 and far <= near (and non-finite values).
#[test]
fn rejects_invalid_near_and_far() {
    for bad_near in [0.0, -1.0, f64::NAN, f64::INFINITY] {
        let err = Frustum::from_perspective(
            FRAC_PI_2,
            1.0,
            bad_near,
            100.0,
            [0.0, 0.0, 0.0],
            [0.0, 0.0, -1.0],
            [0.0, 1.0, 0.0],
        );
        assert_eq!(err, Err(FrustumError::InvalidNear), "near={bad_near}");
    }

    for bad_far in [1.0, 0.5, -10.0, f64::NAN, f64::INFINITY] {
        let err = Frustum::from_perspective(
            FRAC_PI_2,
            1.0,
            1.0,
            bad_far,
            [0.0, 0.0, 0.0],
            [0.0, 0.0, -1.0],
            [0.0, 1.0, 0.0],
        );
        assert_eq!(err, Err(FrustumError::InvalidFar), "far={bad_far}");
    }
}

// 25. Rejects eye == target (exact and nearly coincident).
#[test]
fn rejects_eye_equals_target() {
    let err = Frustum::from_perspective(
        FRAC_PI_2,
        1.0,
        1.0,
        100.0,
        [2.0, 3.0, 4.0],
        [2.0, 3.0, 4.0],
        [0.0, 1.0, 0.0],
    );
    assert_eq!(err, Err(FrustumError::EyeEqualsTarget));

    let err_near = Frustum::from_perspective(
        FRAC_PI_2,
        1.0,
        1.0,
        100.0,
        [2.0, 3.0, 4.0],
        [2.0 + 1e-14, 3.0, 4.0],
        [0.0, 1.0, 0.0],
    );
    assert_eq!(err_near, Err(FrustumError::EyeEqualsTarget));
}

// 26. Rejects up vector parallel, antiparallel, or zero relative to view direction.
#[test]
fn rejects_up_parallel_to_view() {
    for bad_up in [[0.0, 0.0, -1.0], [0.0, 0.0, 5.0], [0.0, 0.0, 0.0]] {
        let err = Frustum::from_perspective(
            FRAC_PI_2,
            1.0,
            1.0,
            100.0,
            [0.0, 0.0, 0.0],
            [0.0, 0.0, -1.0],
            bad_up,
        );
        assert_eq!(err, Err(FrustumError::UpParallelToView), "up={bad_up:?}");
    }
}

// 27. Rejects inverted and non-finite AABBs in both Aabb::new and Frustum::test_aabb.
#[test]
fn rejects_inverted_and_non_finite_aabb() {
    let f = standard_frustum();

    let inverted_cases = [
        ([2.0, 0.0, -10.0], [1.0, 1.0, -5.0]),
        ([0.0, 2.0, -10.0], [1.0, 1.0, -5.0]),
        ([0.0, 0.0, -5.0], [1.0, 1.0, -10.0]),
    ];
    for (min, max) in inverted_cases {
        assert_eq!(Aabb::new(min, max), Err(FrustumError::InvertedAabb));
        let raw = Aabb { min, max };
        assert!(!raw.is_valid());
        assert_eq!(f.test_aabb(&raw), Err(FrustumError::InvertedAabb));
    }

    assert_eq!(
        Aabb::new([f64::NAN, 0.0, -10.0], [1.0, 1.0, -5.0]),
        Err(FrustumError::NonFiniteValue)
    );
    let raw_nan = Aabb {
        min: [0.0, 0.0, -10.0],
        max: [f64::INFINITY, 1.0, -5.0],
    };
    assert_eq!(f.test_aabb(&raw_nan), Err(FrustumError::NonFiniteValue));

    // Zero-thickness (point) AABB is valid.
    let point_aabb = Aabb::new([0.0, 0.0, -10.0], [0.0, 0.0, -10.0]).unwrap();
    assert_eq!(f.test_aabb(&point_aabb).unwrap(), Containment::Inside);
}

// 28. Rejects negative-radius and non-finite spheres.
#[test]
fn rejects_invalid_sphere() {
    let f = standard_frustum();

    assert_eq!(
        Sphere::new([0.0, 0.0, -10.0], -0.1),
        Err(FrustumError::NegativeRadius)
    );
    assert_eq!(
        f.test_sphere(&Sphere {
            center: [0.0, 0.0, -10.0],
            radius: -1.0,
        }),
        Err(FrustumError::NegativeRadius)
    );
    assert_eq!(
        Sphere::new([f64::NAN, 0.0, -10.0], 1.0),
        Err(FrustumError::NonFiniteValue)
    );
    assert_eq!(
        Sphere::new([0.0, 0.0, -10.0], f64::INFINITY),
        Err(FrustumError::NonFiniteValue)
    );
}

// 29. Extracted planes are normalized (|n| == 1 within 1e-12) and Plane::new rejects degenerate normals.
#[test]
fn plane_normalization_invariant() {
    let f = Frustum::from_perspective(
        1.1,
        16.0 / 9.0,
        0.2,
        250.0,
        [5.0, -2.0, 8.0],
        [0.0, 1.0, -10.0],
        [0.0, 1.0, 0.0],
    )
    .unwrap();

    for (i, p) in f.planes.iter().enumerate() {
        let len = (p.n[0] * p.n[0] + p.n[1] * p.n[1] + p.n[2] * p.n[2]).sqrt();
        assert!(
            approx_eq(len, 1.0, 1e-12),
            "plane {i} normal not unit length: {len}"
        );
    }

    let p = Plane::new([0.0, 3.0, 4.0], -10.0).unwrap();
    assert!(vec3_approx_eq(p.n, [0.0, 0.6, 0.8], 1e-12));
    assert!(approx_eq(p.d, -2.0, 1e-12));

    assert!(matches!(
        Plane::new([1e-13, 0.0, 0.0], 1.0),
        Err(FrustumError::DegeneratePlane { .. })
    ));
    assert_eq!(
        Plane::new([f64::NAN, 1.0, 0.0], 0.0),
        Err(FrustumError::NonFiniteValue)
    );
}

// 30. Asymmetric off-center frustum extracts accurate corners and containment.
#[test]
fn asymmetric_off_center_frustum() {
    // Near plane at z = -2 spanning x in [-1, 3], y in [-2, 1]; far at z = -20 (10x scale).
    let proj = frustum_off_center_zo(-1.0, 3.0, -2.0, 1.0, 2.0, 20.0);
    let f = Frustum::from_view_proj(proj, DepthRange::ZeroToOne).unwrap();

    let expected = [
        [-1.0, -2.0, -2.0],
        [3.0, -2.0, -2.0],
        [3.0, 1.0, -2.0],
        [-1.0, 1.0, -2.0],
        [-10.0, -20.0, -20.0],
        [30.0, -20.0, -20.0],
        [30.0, 10.0, -20.0],
        [-10.0, 10.0, -20.0],
    ];
    let corners = f.corners();
    for i in 0..8 {
        assert!(
            vec3_approx_eq(corners[i], expected[i], 1e-11),
            "asymmetric corner {i}: got {:?}, expected {:?}",
            corners[i],
            expected[i]
        );
        for plane in &f.planes {
            assert!(plane.signed_distance(corners[i]) >= -1e-9);
        }
    }

    // Point on positive-X side (shifted right) is inside, mirror on negative-X side is outside.
    assert!(f.test_point([10.0, -2.0, -10.0]));
    assert!(!f.test_point([-10.0, -2.0, -10.0]));
}
