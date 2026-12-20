use std::f64::consts::{FRAC_PI_2, PI};

use animation_core::dual_quat::{DqError, DualQuat, Quat, dlb, sclerp, skin_vertices};

const TOL: f64 = 1e-12;

type Mat4 = [[f64; 4]; 4];

fn assert_vec_close(a: [f64; 3], b: [f64; 3], tol: f64) {
    for i in 0..3 {
        assert!(
            (a[i] - b[i]).abs() <= tol,
            "component {i}: {a:?} vs {b:?} (tol {tol})"
        );
    }
}

fn assert_mat_close(a: &Mat4, b: &Mat4, tol: f64) {
    for c in 0..4 {
        for r in 0..4 {
            assert!(
                (a[c][r] - b[c][r]).abs() <= tol,
                "m[{c}][{r}]: {} vs {} (tol {tol})",
                a[c][r],
                b[c][r]
            );
        }
    }
}

/// Two unit dual quaternions represent the same rigid transform iff they are equal up to sign.
fn assert_same_transform(a: DualQuat, b: DualQuat, tol: f64) {
    let sign = if a.real.dot(b.real) < 0.0 { -1.0 } else { 1.0 };
    let pa = [
        a.real.w, a.real.x, a.real.y, a.real.z, a.dual.w, a.dual.x, a.dual.y, a.dual.z,
    ];
    let pb = [
        b.real.w, b.real.x, b.real.y, b.real.z, b.dual.w, b.dual.x, b.dual.y, b.dual.z,
    ];
    for i in 0..8 {
        assert!(
            (pa[i] - sign * pb[i]).abs() <= tol,
            "component {i}: {a:?} vs {b:?}"
        );
    }
}

/// Column-major product `A·B`.
fn mat_mul(a: &Mat4, b: &Mat4) -> Mat4 {
    let mut out = [[0.0; 4]; 4];
    for c in 0..4 {
        for r in 0..4 {
            out[c][r] = (0..4).map(|k| a[k][r] * b[c][k]).sum();
        }
    }
    out
}

fn mat_point(m: &Mat4, p: [f64; 3]) -> [f64; 3] {
    let mut out = [0.0; 3];
    for (r, o) in out.iter_mut().enumerate() {
        *o = m[0][r] * p[0] + m[1][r] * p[1] + m[2][r] * p[2] + m[3][r];
    }
    out
}

fn rot(axis: [f64; 3], angle: f64) -> Quat {
    Quat::from_axis_angle(axis, angle).unwrap()
}

fn rt(axis: [f64; 3], angle: f64, t: [f64; 3]) -> DualQuat {
    DualQuat::from_rotation_translation(rot(axis, angle), t).unwrap()
}

fn sample_a() -> DualQuat {
    rt([1.0, 2.0, -0.5], 1.1, [0.3, -1.2, 2.5])
}

fn sample_b() -> DualQuat {
    rt([-0.4, 0.1, 1.0], -2.3, [-4.0, 0.7, 1.9])
}

fn dist(a: [f64; 3], b: [f64; 3]) -> f64 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

// ---------------------------------------------------------------- basic transforms

#[test]
fn identity_transform_leaves_points_and_vectors_unchanged() {
    let id = DualQuat::identity();
    let p = [1.5, -2.0, 3.25];
    assert_eq!(id.transform_point(p), p);
    assert_eq!(id.transform_vector(p), p);
    let (q, t) = id.to_rotation_translation();
    assert_eq!(q, Quat::identity());
    assert_eq!(t, [0.0, 0.0, 0.0]);
    let m = id.to_mat4();
    let expected = [
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ];
    assert_mat_close(&m, &expected, 0.0);
}

#[test]
fn pure_rotation_rotates_points_and_vectors() {
    let dq = rt([0.0, 0.0, 1.0], FRAC_PI_2, [0.0; 3]);
    assert_vec_close(dq.transform_point([1.0, 0.0, 0.0]), [0.0, 1.0, 0.0], TOL);
    assert_vec_close(dq.transform_vector([0.0, 2.0, 5.0]), [-2.0, 0.0, 5.0], TOL);
    let (_, t) = dq.to_rotation_translation();
    assert_vec_close(t, [0.0; 3], TOL);
}

#[test]
fn pure_translation_moves_points_but_not_vectors() {
    let dq = DualQuat::from_translation([1.0, -2.0, 3.0]).unwrap();
    assert_vec_close(dq.transform_point([1.0, 1.0, 1.0]), [2.0, -1.0, 4.0], TOL);
    assert_vec_close(dq.transform_vector([1.0, 1.0, 1.0]), [1.0, 1.0, 1.0], TOL);
    let (q, t) = dq.to_rotation_translation();
    assert_eq!(q, Quat::identity());
    assert_vec_close(t, [1.0, -2.0, 3.0], TOL);
}

#[test]
fn rotation_then_translation_order() {
    let dq = rt([0.0, 0.0, 1.0], FRAC_PI_2, [10.0, 0.0, 0.0]);
    // Rotate (1,0,0) to (0,1,0), then translate.
    assert_vec_close(dq.transform_point([1.0, 0.0, 0.0]), [10.0, 1.0, 0.0], TOL);
}

#[test]
fn composition_matches_mat4_product() {
    let a = sample_a();
    let b = sample_b();
    let ab = a.mul(b);
    let expected = mat_mul(&a.to_mat4(), &b.to_mat4());
    assert_mat_close(&ab.to_mat4(), &expected, TOL);
    // Operator form agrees with the method; b applied first.
    assert_eq!(a * b, ab);
    let p = [0.5, -1.5, 2.0];
    assert_vec_close(
        ab.transform_point(p),
        a.transform_point(b.transform_point(p)),
        TOL,
    );
    assert_vec_close(ab.transform_point(p), mat_point(&expected, p), TOL);
}

#[test]
fn inverse_composes_to_identity() {
    let a = sample_a();
    let inv = a.inverse().unwrap();
    assert_same_transform(a * inv, DualQuat::identity(), TOL);
    assert_same_transform(inv * a, DualQuat::identity(), TOL);
    // For unit dual quaternions the conjugate is the inverse.
    assert_same_transform(a.conjugate(), inv, TOL);
    let p = [3.0, -1.0, 0.25];
    assert_vec_close(inv.transform_point(a.transform_point(p)), p, 1e-12);
}

#[test]
fn inverse_of_non_unit_dual_quat() {
    let a = sample_a();
    let scaled = DualQuat::new(a.real.scale(3.0), a.dual.scale(3.0));
    let inv = scaled.inverse().unwrap();
    assert_same_transform(scaled * inv, DualQuat::identity(), TOL);
}

#[test]
fn inverse_of_zero_real_part_is_rejected() {
    let dq = DualQuat::new(Quat::ZERO, Quat::new(0.0, 1.0, 0.0, 0.0));
    assert_eq!(dq.inverse(), Err(DqError::ZeroNorm));
    assert_eq!(dq.normalize(), Err(DqError::ZeroNorm));
}

#[test]
fn normalize_is_idempotent_and_makes_dual_orthogonal() {
    let raw = DualQuat::new(
        Quat::new(2.0, -1.0, 0.5, 3.0),
        Quat::new(0.7, 0.2, -1.3, 0.4),
    );
    let n1 = raw.normalize().unwrap();
    assert!((n1.real.norm() - 1.0).abs() <= TOL);
    assert!(n1.real.dot(n1.dual).abs() <= TOL);
    let n2 = n1.normalize().unwrap();
    assert_same_transform(n1, n2, TOL);
}

#[test]
fn normalize_rejects_non_finite() {
    let dq = DualQuat::new(Quat::new(f64::NAN, 0.0, 0.0, 0.0), Quat::ZERO);
    assert_eq!(dq.normalize(), Err(DqError::NonFinite));
    let dq = DualQuat::new(Quat::IDENTITY, Quat::new(0.0, f64::INFINITY, 0.0, 0.0));
    assert_eq!(dq.normalize(), Err(DqError::NonFinite));
}

#[test]
fn dot_of_unit_dual_quat_with_itself() {
    let a = sample_a();
    let expected = 1.0 + a.dual.dot(a.dual);
    assert!((a.dot(a) - expected).abs() <= TOL);
    assert!((a.dot(-a) + expected).abs() <= TOL);
}

// ---------------------------------------------------------------- mat4 conversion

#[test]
fn mat4_round_trip_within_1e12() {
    for dq in [
        sample_a(),
        sample_b(),
        DualQuat::identity(),
        rt([1.0, 0.0, 0.0], PI, [1.0, 2.0, 3.0]),
        rt([0.0, 1.0, 0.0], PI, [0.0; 3]),
        rt([0.0, 0.0, 1.0], PI, [-5.0, 0.0, 0.5]),
        rt([1.0, 1.0, 1.0], 3.0, [0.0, -7.0, 0.0]),
    ] {
        let m = dq.to_mat4();
        let back = DualQuat::from_mat4(&m).unwrap();
        assert_mat_close(&back.to_mat4(), &m, TOL);
        assert_same_transform(back, dq, 1e-12);
    }
}

#[test]
fn non_rigid_mat4_rejected() {
    let mut scaled = DualQuat::identity().to_mat4();
    scaled[0][0] = 2.0;
    assert_eq!(DualQuat::from_mat4(&scaled), Err(DqError::NotRigid));

    let mut sheared = sample_a().to_mat4();
    sheared[1][0] += 0.1;
    assert_eq!(DualQuat::from_mat4(&sheared), Err(DqError::NotRigid));

    let mut reflected = DualQuat::identity().to_mat4();
    reflected[2][2] = -1.0;
    assert_eq!(DualQuat::from_mat4(&reflected), Err(DqError::NotRigid));

    let mut projective = DualQuat::identity().to_mat4();
    projective[0][3] = 0.5;
    assert_eq!(DualQuat::from_mat4(&projective), Err(DqError::NotRigid));

    let mut nan = DualQuat::identity().to_mat4();
    nan[3][1] = f64::NAN;
    assert_eq!(DualQuat::from_mat4(&nan), Err(DqError::NonFinite));
}

#[test]
fn constructors_reject_bad_input() {
    assert_eq!(
        DualQuat::from_rotation_translation(Quat::ZERO, [0.0; 3]),
        Err(DqError::ZeroNorm)
    );
    assert_eq!(
        DualQuat::from_rotation_translation(Quat::IDENTITY, [0.0, f64::INFINITY, 0.0]),
        Err(DqError::NonFinite)
    );
    assert_eq!(Quat::from_axis_angle([0.0; 3], 1.0), Err(DqError::ZeroNorm));
}

// ---------------------------------------------------------------- sclerp

#[test]
fn sclerp_endpoints_are_exact() {
    let a = sample_a();
    let b = sample_b();
    let b_aligned = if a.real.dot(b.real) < 0.0 { -b } else { b };
    assert_eq!(sclerp(a, b, 0.0).unwrap(), a.normalize().unwrap());
    assert_eq!(sclerp(a, b, 1.0).unwrap(), b_aligned.normalize().unwrap());
    // Near the endpoints the interpolation is continuous.
    assert_same_transform(sclerp(a, b, 1e-9).unwrap(), a, 1e-8);
    assert_same_transform(sclerp(a, b, 1.0 - 1e-9).unwrap(), b, 1e-8);
}

#[test]
fn sclerp_midpoint_of_180_degree_screw() {
    // Screw: 180° about the axis through (1,0,0) parallel to z, advancing 2 along z.
    // Maps the origin to (2,0,2).
    let a = DualQuat::identity();
    let b = rt([0.0, 0.0, 1.0], PI, [2.0, 0.0, 2.0]);
    assert_vec_close(b.transform_point([0.0; 3]), [2.0, 0.0, 2.0], TOL);
    let mid = sclerp(a, b, 0.5).unwrap();
    // Halfway: 90° about the same axis and 1 along it.
    let (q, _) = mid.to_rotation_translation();
    assert_same_transform(
        DualQuat::from_rotation_translation(q, [0.0; 3]).unwrap(),
        rt([0.0, 0.0, 1.0], FRAC_PI_2, [0.0; 3]),
        TOL,
    );
    assert_vec_close(mid.transform_point([0.0; 3]), [1.0, -1.0, 1.0], TOL);
    assert_vec_close(mid.transform_point([1.0, 0.0, 0.0]), [1.0, 0.0, 1.0], TOL);
    // Applying the midpoint twice reproduces the full screw.
    assert_same_transform(mid * mid, b, TOL);
}

#[test]
fn sclerp_takes_shortest_path_for_antipodal_input() {
    let a = sample_a();
    let b = sample_b();
    for t in [0.0, 0.25, 0.5, 0.8, 1.0] {
        let pos = sclerp(a, b, t).unwrap();
        let neg = sclerp(a, -b, t).unwrap();
        assert_same_transform(pos, neg, TOL);
    }
    // Rotation of 350° about z is the same orientation as -10°: the shortest path rotates by
    // -5° at the midpoint, not +175°.
    let c = rt([0.0, 0.0, 1.0], 350f64.to_radians(), [0.0; 3]);
    assert!(DualQuat::identity().real.dot(c.real) < 0.0);
    let mid = sclerp(DualQuat::identity(), c, 0.5).unwrap();
    assert_same_transform(
        mid,
        rt([0.0, 0.0, 1.0], (-5f64).to_radians(), [0.0; 3]),
        TOL,
    );
}

#[test]
fn sclerp_has_constant_speed_along_screw() {
    let a = sample_a();
    let b = sample_b();
    let n = 8;
    let samples: Vec<DualQuat> = (0..=n)
        .map(|i| sclerp(a, b, f64::from(i) / f64::from(n)).unwrap())
        .collect();
    let first_step = samples[0].conjugate() * samples[1];
    let probe = [0.4, -0.3, 1.7];
    let first_arc = dist(
        samples[0].transform_point(probe),
        samples[1].transform_point(probe),
    );
    for w in samples.windows(2) {
        let step = w[0].conjugate() * w[1];
        assert_same_transform(step, first_step, 1e-11);
        let arc = dist(w[0].transform_point(probe), w[1].transform_point(probe));
        assert!((arc - first_arc).abs() <= 1e-11, "{arc} vs {first_arc}");
    }
    // The steps compose back to the full motion.
    let mut acc = samples[0];
    for _ in 0..n {
        acc = acc * first_step;
    }
    assert_same_transform(acc, samples[n as usize], 1e-11);
}

#[test]
fn sclerp_pure_translation_fallback() {
    let a = DualQuat::from_translation([1.0, 2.0, 3.0]).unwrap();
    let b = DualQuat::from_translation([5.0, -2.0, 3.0]).unwrap();
    let mid = sclerp(a, b, 0.25).unwrap();
    let (q, t) = mid.to_rotation_translation();
    assert_eq!(q, Quat::identity());
    assert_vec_close(t, [2.0, 1.0, 3.0], TOL);
}

#[test]
fn sclerp_rejects_non_finite_t() {
    let a = sample_a();
    assert_eq!(sclerp(a, a, f64::NAN), Err(DqError::NonFinite));
    assert_eq!(sclerp(a, a, f64::INFINITY), Err(DqError::NonFinite));
}

// ---------------------------------------------------------------- dlb

#[test]
fn dlb_single_weight_equals_input() {
    let a = sample_a();
    let blended = dlb(&[(a, 0.37)]).unwrap();
    assert_same_transform(blended, a, TOL);
}

#[test]
fn dlb_of_opposite_sign_equivalent_dual_quats() {
    let a = sample_a();
    // Without hemisphere alignment a + (-a) would cancel to zero.
    let blended = dlb(&[(a, 0.5), (-a, 0.5)]).unwrap();
    assert_same_transform(blended, a, TOL);
    let blended = dlb(&[(-a, 0.2), (a, 0.8)]).unwrap();
    assert_same_transform(blended, a, TOL);
}

#[test]
fn dlb_two_rotations_blend_to_halfway() {
    let a = DualQuat::identity();
    let b = rt([0.0, 1.0, 0.0], FRAC_PI_2, [0.0; 3]);
    let blended = dlb(&[(a, 1.0), (b, 1.0)]).unwrap();
    assert_same_transform(blended, rt([0.0, 1.0, 0.0], FRAC_PI_2 / 2.0, [0.0; 3]), TOL);
}

#[test]
fn dlb_rejects_bad_input() {
    let a = sample_a();
    assert_eq!(dlb(&[]), Err(DqError::EmptyBlend));
    assert_eq!(
        dlb(&[(a, 0.0), (a, 0.0)]),
        Err(DqError::WeightSumNotPositive { vertex: None })
    );
    assert_eq!(
        dlb(&[(a, 1.0), (a, -0.5)]),
        Err(DqError::InvalidWeight { index: 1 })
    );
    assert_eq!(
        dlb(&[(a, f64::NAN)]),
        Err(DqError::InvalidWeight { index: 0 })
    );
}

// ---------------------------------------------------------------- skinning

#[test]
fn skinning_rest_pose_with_identity_joints_is_noop() {
    let rest = [[0.0, 0.0, 0.0], [1.0, -2.0, 3.5], [-0.25, 7.0, 0.125]];
    let joints = [DualQuat::identity(); 3];
    let influences = [
        [(0, 1.0), (0, 0.0), (0, 0.0), (0, 0.0)],
        [(0, 0.3), (1, 0.3), (2, 0.4), (0, 0.0)],
        [(2, 0.5), (1, 0.5), (0, 0.0), (0, 0.0)],
    ];
    let mut out = [[9.0; 3]; 3];
    skin_vertices(&rest, &joints, &influences, &mut out).unwrap();
    for (o, r) in out.iter().zip(&rest) {
        assert_vec_close(*o, *r, TOL);
    }
}

#[test]
fn skinning_single_joint_matches_rigid_transform() {
    let a = sample_a();
    let rest = [[1.0, 2.0, 3.0], [-4.0, 0.5, 0.0]];
    let influences = [[(0, 1.0), (0, 0.0), (0, 0.0), (0, 0.0)]; 2];
    let mut out = [[0.0; 3]; 2];
    skin_vertices(&rest, &[a], &influences, &mut out).unwrap();
    for (o, r) in out.iter().zip(&rest) {
        assert_vec_close(*o, a.transform_point(*r), TOL);
    }
}

#[test]
fn candy_wrapper_twist_preserves_radius() {
    // A cylinder of radius 1 along x, bound to two joints at x = 0 and x = 1. Joint 1 twists
    // 180° about the bone axis.
    let joints = [DualQuat::identity(), rt([1.0, 0.0, 0.0], PI, [0.0; 3])];
    let mut rest = Vec::new();
    let mut influences = Vec::new();
    for i in 0..=10 {
        let x = f64::from(i) / 10.0;
        for k in 0..8 {
            let phi = f64::from(k) * PI / 4.0;
            rest.push([x, phi.cos(), phi.sin()]);
            let w1 = x as f32;
            influences.push([(0, 1.0 - w1), (1, w1), (0, 0.0), (0, 0.0)]);
        }
    }
    let mut out = vec![[0.0; 3]; rest.len()];
    skin_vertices(&rest, &joints, &influences, &mut out).unwrap();
    let mut lbs_min_radius = f64::INFINITY;
    for ((p, infl), o) in rest.iter().zip(&influences).zip(&out) {
        let radius = (o[1] * o[1] + o[2] * o[2]).sqrt();
        assert!(
            (radius - 1.0).abs() <= 1e-12,
            "DLB radius {radius} at {p:?}"
        );
        assert!(
            (o[0] - p[0]).abs() <= 1e-12,
            "DLB moved along the bone: {o:?}"
        );

        // Linear blend skinning collapses towards the axis.
        let w0 = f64::from(infl[0].1);
        let w1 = f64::from(infl[1].1);
        let p0 = joints[0].transform_point(*p);
        let p1 = joints[1].transform_point(*p);
        let lbs = [
            w0 * p0[0] + w1 * p1[0],
            w0 * p0[1] + w1 * p1[1],
            w0 * p0[2] + w1 * p1[2],
        ];
        lbs_min_radius = lbs_min_radius.min((lbs[1] * lbs[1] + lbs[2] * lbs[2]).sqrt());
    }
    assert!(
        lbs_min_radius < 1e-6,
        "LBS should collapse, got {lbs_min_radius}"
    );
}

#[test]
fn skinning_hemisphere_alignment_of_joints() {
    let a = sample_a();
    let rest = [[1.0, 1.0, 1.0]];
    let influences = [[(0, 0.5), (1, 0.5), (0, 0.0), (0, 0.0)]];
    let mut out = [[0.0; 3]];
    skin_vertices(&rest, &[a, -a], &influences, &mut out).unwrap();
    assert_vec_close(out[0], a.transform_point(rest[0]), TOL);
}

#[test]
fn skinning_influence_index_error() {
    let rest = [[0.0; 3], [1.0, 0.0, 0.0]];
    let joints = [DualQuat::identity(); 2];
    let influences = [
        [(0, 1.0), (0, 0.0), (0, 0.0), (0, 0.0)],
        [(1, 0.5), (2, 0.5), (0, 0.0), (0, 0.0)],
    ];
    let mut out = [[7.0; 3]; 2];
    assert_eq!(
        skin_vertices(&rest, &joints, &influences, &mut out),
        Err(DqError::JointIndexOutOfRange {
            vertex: 1,
            joint: 2,
            joint_count: 2
        })
    );
    // Validation happens before any write.
    assert_eq!(out, [[7.0; 3]; 2]);
}

#[test]
fn skinning_zero_weight_error() {
    let rest = [[0.0; 3]];
    let joints = [DualQuat::identity()];
    let influences = [[(0, 0.0); 4]];
    let mut out = [[0.0; 3]];
    assert_eq!(
        skin_vertices(&rest, &joints, &influences, &mut out),
        Err(DqError::WeightSumNotPositive { vertex: Some(0) })
    );
    let influences = [[(0, -1.0), (0, 2.0), (0, 0.0), (0, 0.0)]];
    assert_eq!(
        skin_vertices(&rest, &joints, &influences, &mut out),
        Err(DqError::InvalidWeight { index: 0 })
    );
    let influences = [[(0, f32::NAN), (0, 1.0), (0, 0.0), (0, 0.0)]];
    assert_eq!(
        skin_vertices(&rest, &joints, &influences, &mut out),
        Err(DqError::InvalidWeight { index: 0 })
    );
}

#[test]
fn skinning_weights_are_renormalized() {
    let joints = [
        DualQuat::identity(),
        rt([0.0, 1.0, 0.0], FRAC_PI_2, [0.0, 2.0, 0.0]),
    ];
    let rest = [[1.0, 0.0, 0.0]];
    let unit = [[(0, 0.25), (1, 0.75), (0, 0.0), (0, 0.0)]];
    let scaled = [[(0, 2.5), (1, 7.5), (0, 0.0), (0, 0.0)]];
    let mut out_unit = [[0.0; 3]];
    let mut out_scaled = [[0.0; 3]];
    skin_vertices(&rest, &joints, &unit, &mut out_unit).unwrap();
    skin_vertices(&rest, &joints, &scaled, &mut out_scaled).unwrap();
    assert_vec_close(out_unit[0], out_scaled[0], TOL);
    let expected = dlb(&[(joints[0], 0.25), (joints[1], 0.75)])
        .unwrap()
        .transform_point(rest[0]);
    assert_vec_close(out_unit[0], expected, TOL);
}

#[test]
fn skinning_length_mismatch_and_invalid_inputs() {
    let joints = [DualQuat::identity()];
    let infl = [(0u16, 1.0f32), (0, 0.0), (0, 0.0), (0, 0.0)];
    let mut out = [[0.0; 3]; 2];
    assert_eq!(
        skin_vertices(&[[0.0; 3]; 2], &joints, &[infl], &mut out),
        Err(DqError::LengthMismatch {
            rest: 2,
            influences: 1,
            out: 2
        })
    );
    let mut out1 = [[0.0; 3]];
    assert_eq!(
        skin_vertices(&[[f64::NAN, 0.0, 0.0]], &joints, &[infl], &mut out1),
        Err(DqError::InvalidVertex { vertex: 0 })
    );
    let bad_joint = DualQuat::new(Quat::ZERO, Quat::ZERO);
    assert_eq!(
        skin_vertices(&[[0.0; 3]], &[bad_joint], &[infl], &mut out1),
        Err(DqError::InvalidJoint { joint: 0 })
    );
    // Empty mesh is a valid no-op.
    assert_eq!(skin_vertices(&[], &joints, &[], &mut []), Ok(()));
}

#[test]
fn deterministic_repeated_evaluation() {
    let a = sample_a();
    let b = sample_b();
    let r1 = (
        sclerp(a, b, 0.37).unwrap(),
        dlb(&[(a, 0.3), (b, 0.7)]).unwrap(),
    );
    let r2 = (
        sclerp(a, b, 0.37).unwrap(),
        dlb(&[(a, 0.3), (b, 0.7)]).unwrap(),
    );
    assert_eq!(r1, r2);
}

// HR-G2204 regressions.

#[test]
fn from_axis_angle_rejects_overflowing_axis_length() {
    assert_eq!(
        Quat::from_axis_angle([1e200, 0.0, 0.0], PI),
        Err(DqError::NonFinite)
    );
    assert_eq!(
        Quat::from_axis_angle([f64::MAX, f64::MAX, 0.0], FRAC_PI_2),
        Err(DqError::NonFinite)
    );
}

#[test]
fn from_rotation_translation_huge_translation_stays_finite() {
    let q = Quat::from_axis_angle([0.0, 0.0, 1.0], FRAC_PI_2).unwrap();
    let t = [1.5e308, 1.5e308, 0.0];
    let dq = DualQuat::from_rotation_translation(q, t).unwrap();
    assert!(dq.is_finite(), "{dq:?}");
    let back = dq.translation();
    for i in 0..3 {
        assert!(
            (back[i] - t[i]).abs() <= 1e-12 * 1.5e308,
            "{back:?} vs {t:?}"
        );
    }

    let m: Mat4 = [
        [0.0, 1.0, 0.0, 0.0],
        [-1.0, 0.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [1.5e308, 1.5e308, 0.0, 1.0],
    ];
    assert!(DualQuat::from_mat4(&m).unwrap().is_finite());
}

#[test]
fn inverse_rejects_overflowing_dual_part() {
    let dq = DualQuat::new(
        Quat::new(1e-10, 0.0, 0.0, 0.0),
        Quat::new(0.0, 1e290, 0.0, 0.0),
    );
    assert_eq!(dq.inverse(), Err(DqError::NonFinite));
}

#[test]
fn skin_vertices_late_blend_failure_leaves_out_untouched() {
    let joints = [
        DualQuat::IDENTITY,
        DualQuat::new(Quat::new(0.0, 1.0, 0.0, 0.0), Quat::ZERO),
        DualQuat::new(Quat::new(0.0, -1.0, 0.0, 0.0), Quat::ZERO),
    ];
    let rest = [[1.0, 2.0, 3.0], [4.0, 5.0, 6.0]];
    let influences = [
        [(0, 1.0), (0, 0.0), (0, 0.0), (0, 0.0)],
        [(0, 1e-13), (1, 1.0), (2, 1.0), (0, 0.0)],
    ];
    let sentinel = [[-7.0, -8.0, -9.0], [-10.0, -11.0, -12.0]];
    let mut out = sentinel;
    assert_eq!(
        skin_vertices(&rest, &joints, &influences, &mut out),
        Err(DqError::ZeroNorm)
    );
    assert_eq!(out, sentinel);
}
