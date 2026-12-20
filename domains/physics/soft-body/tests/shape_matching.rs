use soft_body::shape_matching::{
    M3, Mode, ShapeMatchBody, ShapeMatchError, V3, center_of_mass, polar_rotation,
};

const IDENTITY: M3 = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

fn mul(a: &M3, b: &M3) -> M3 {
    let mut out = [[0.0; 3]; 3];
    for r in 0..3 {
        for c in 0..3 {
            out[r][c] = (0..3).map(|k| a[r][k] * b[k][c]).sum();
        }
    }
    out
}

fn transpose(a: &M3) -> M3 {
    let mut out = [[0.0; 3]; 3];
    for r in 0..3 {
        for c in 0..3 {
            out[c][r] = a[r][c];
        }
    }
    out
}

fn det(a: &M3) -> f64 {
    a[0][0] * (a[1][1] * a[2][2] - a[1][2] * a[2][1])
        - a[0][1] * (a[1][0] * a[2][2] - a[1][2] * a[2][0])
        + a[0][2] * (a[1][0] * a[2][1] - a[1][1] * a[2][0])
}

fn mul_v(a: &M3, v: &V3) -> V3 {
    [
        a[0][0] * v[0] + a[0][1] * v[1] + a[0][2] * v[2],
        a[1][0] * v[0] + a[1][1] * v[1] + a[1][2] * v[2],
        a[2][0] * v[0] + a[2][1] * v[1] + a[2][2] * v[2],
    ]
}

fn assert_mat_close(a: &M3, b: &M3, tol: f64) {
    for r in 0..3 {
        for c in 0..3 {
            assert!(
                (a[r][c] - b[r][c]).abs() <= tol,
                "entry [{r}][{c}]: {} vs {} (tol {tol})\n{a:?}\n{b:?}",
                a[r][c],
                b[r][c]
            );
        }
    }
}

fn assert_pts_close(a: &[V3], b: &[V3], tol: f64) {
    assert_eq!(a.len(), b.len());
    for (i, (p, q)) in a.iter().zip(b).enumerate() {
        for k in 0..3 {
            assert!(
                (p[k] - q[k]).abs() <= tol,
                "point {i} axis {k}: {} vs {} (tol {tol})",
                p[k],
                q[k]
            );
        }
    }
}

/// Rotation about a unit axis by `angle` (Rodrigues).
fn axis_angle(axis: V3, angle: f64) -> M3 {
    let n = (axis[0] * axis[0] + axis[1] * axis[1] + axis[2] * axis[2]).sqrt();
    let [x, y, z] = [axis[0] / n, axis[1] / n, axis[2] / n];
    let (s, c) = angle.sin_cos();
    let t = 1.0 - c;
    [
        [t * x * x + c, t * x * y - s * z, t * x * z + s * y],
        [t * x * y + s * z, t * y * y + c, t * y * z - s * x],
        [t * x * z - s * y, t * y * z + s * x, t * z * z + c],
    ]
}

fn dist(a: &V3, b: &V3) -> f64 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

fn assert_same_shape(a: &[V3], b: &[V3], tol: f64) {
    for i in 0..a.len() {
        for j in (i + 1)..a.len() {
            let da = dist(&a[i], &a[j]);
            let db = dist(&b[i], &b[j]);
            assert!(
                (da - db).abs() <= tol,
                "pair ({i},{j}): {da} vs {db} (tol {tol})"
            );
        }
    }
}

/// Unit cube corners, offset so the centre is not at the origin.
fn cube() -> Vec<V3> {
    let mut pts = Vec::new();
    for &x in &[0.0, 1.0] {
        for &y in &[0.0, 1.0] {
            for &z in &[0.0, 1.0] {
                pts.push([x + 0.5, y - 0.25, z + 2.0]);
            }
        }
    }
    pts
}

/// An irregular, non-coplanar cloud with non-uniform masses.
fn cloud() -> (Vec<V3>, Vec<f64>) {
    let pts = vec![
        [0.0, 0.0, 0.0],
        [1.2, 0.1, -0.3],
        [0.2, 0.9, 0.4],
        [-0.1, 0.3, 1.1],
        [0.7, 0.8, 0.9],
        [-0.6, -0.4, 0.2],
    ];
    let masses = vec![1.0, 2.0, 0.5, 1.5, 0.75, 3.0];
    (pts, masses)
}

fn transform(pts: &[V3], t: &M3, offset: V3) -> Vec<V3> {
    pts.iter()
        .map(|p| {
            let q = mul_v(t, p);
            [q[0] + offset[0], q[1] + offset[1], q[2] + offset[2]]
        })
        .collect()
}

// 1
#[test]
fn polar_of_identity_is_identity() {
    let r = polar_rotation(&IDENTITY).unwrap();
    assert_mat_close(&r, &IDENTITY, 1e-14);
}

// 2
#[test]
fn polar_of_pure_rotation_returns_it() {
    let rot = axis_angle([0.3, -0.5, 0.8], 1.234);
    let r = polar_rotation(&rot).unwrap();
    assert_mat_close(&r, &rot, 1e-12);
}

// 3
#[test]
fn polar_of_rotation_times_spd_returns_rotation() {
    let rot = axis_angle([1.0, 2.0, -0.5], -0.77);
    let s: M3 = [[3.0, 0.5, -0.2], [0.5, 2.0, 0.3], [-0.2, 0.3, 0.7]];
    let a = mul(&rot, &s);
    let r = polar_rotation(&a).unwrap();
    assert_mat_close(&r, &rot, 1e-12);
}

// 4
#[test]
fn reflection_input_yields_proper_rotation() {
    let reflect: M3 = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, -1.0]];
    let r = polar_rotation(&reflect).unwrap();
    assert!((det(&r) - 1.0).abs() <= 1e-12, "det = {}", det(&r));
    assert_mat_close(&mul(&r, &transpose(&r)), &IDENTITY, 1e-12);

    // diag(3, 2, -1): the smallest singular direction is z, so flipping it
    // gives the identity.
    let a: M3 = [[3.0, 0.0, 0.0], [0.0, 2.0, 0.0], [0.0, 0.0, -1.0]];
    let r = polar_rotation(&a).unwrap();
    assert_mat_close(&r, &IDENTITY, 1e-12);

    // A rotated reflection still yields det +1 and the rotation that flips
    // only the weakest direction.
    let rot = axis_angle([0.2, 0.4, 1.0], 0.6);
    let a = mul(&rot, &[[4.0, 0.0, 0.0], [0.0, 2.5, 0.0], [0.0, 0.0, -0.5]]);
    let r = polar_rotation(&a).unwrap();
    assert!((det(&r) - 1.0).abs() <= 1e-12);
    assert_mat_close(&r, &rot, 1e-12);
}

// 5
#[test]
fn singular_matrix_is_degenerate() {
    let a: M3 = [[1.0, 2.0, 3.0], [2.0, 4.0, 6.0], [0.0, 1.0, 1.0]];
    assert_eq!(polar_rotation(&a), Err(ShapeMatchError::Degenerate));
    assert_eq!(
        polar_rotation(&[[0.0; 3]; 3]),
        Err(ShapeMatchError::Degenerate)
    );
}

// 6
#[test]
fn non_finite_matrix_is_rejected() {
    let mut a = IDENTITY;
    a[1][2] = f64::NAN;
    assert!(matches!(
        polar_rotation(&a),
        Err(ShapeMatchError::NonFinite { .. })
    ));
    a[1][2] = f64::INFINITY;
    assert!(matches!(
        polar_rotation(&a),
        Err(ShapeMatchError::NonFinite { .. })
    ));
}

// 7
#[test]
fn polar_result_is_orthonormal_for_ten_matrices() {
    let mats: [M3; 10] = [
        [[2.0, 0.1, 0.0], [0.0, 1.0, 0.3], [0.2, 0.0, 0.5]],
        [[1.0, 2.0, 3.0], [4.0, 5.0, 6.0], [7.0, 8.0, 10.0]],
        [[-1.0, 0.5, 0.2], [0.3, -2.0, 0.1], [0.0, 0.4, 3.0]],
        [[0.01, 0.0, 0.0], [0.0, 100.0, 0.0], [0.0, 0.0, 1.0]],
        [[1.0, 1.0, 0.0], [0.0, 1.0, 1.0], [1.0, 0.0, 1.0]],
        [[5.0, -3.0, 2.0], [1.0, 4.0, -6.0], [2.0, 2.0, 2.0]],
        [[0.0, 1.0, 0.0], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0]],
        [[1e6, 2e5, 0.0], [0.0, 3e5, 1e4], [1e3, 0.0, 7e5]],
        [[1e-6, 2e-7, 0.0], [3e-7, 1e-6, 1e-7], [0.0, 4e-7, 2e-6]],
        [[0.3, -0.7, 0.2], [0.9, 0.1, -0.4], [-0.2, 0.5, 0.8]],
    ];
    for (i, a) in mats.iter().enumerate() {
        let r = polar_rotation(a).unwrap_or_else(|e| panic!("matrix {i}: {e}"));
        assert_mat_close(&mul(&r, &transpose(&r)), &IDENTITY, 1e-12);
        assert!((det(&r) - 1.0).abs() <= 1e-12, "matrix {i} det {}", det(&r));
    }
}

// 8
#[test]
fn center_of_mass_is_mass_weighted() {
    let pts = [[0.0, 0.0, 0.0], [4.0, 0.0, 0.0], [0.0, 6.0, -3.0]];
    let masses = [1.0, 3.0, 2.0];
    let c = center_of_mass(&pts, &masses).unwrap();
    let expected = [12.0 / 6.0, 12.0 / 6.0, -6.0 / 6.0];
    for k in 0..3 {
        assert!((c[k] - expected[k]).abs() <= 1e-12);
    }
    assert_eq!(center_of_mass(&[], &[]), Err(ShapeMatchError::Empty));
}

// 9
#[test]
fn zero_or_invalid_mass_is_rejected() {
    let pts = vec![[0.0; 3], [1.0, 0.0, 0.0]];
    assert_eq!(
        center_of_mass(&pts, &[1.0, 0.0]),
        Err(ShapeMatchError::InvalidMass { index: 1 })
    );
    assert_eq!(
        ShapeMatchBody::new(pts.clone(), vec![-1.0, 1.0]),
        Err(ShapeMatchError::InvalidMass { index: 0 })
    );
    assert_eq!(
        ShapeMatchBody::new(pts, vec![1.0, f64::NAN]),
        Err(ShapeMatchError::InvalidMass { index: 1 })
    );
}

// 10
#[test]
fn rest_positions_give_rest_goals() {
    let (pts, masses) = cloud();
    let body = ShapeMatchBody::new(pts.clone(), masses).unwrap();
    let g = body.goals(&pts, Mode::Rigid).unwrap();
    assert_pts_close(&g, &pts, 1e-12);
    let g = body.goals(&pts, Mode::Linear { beta: 0.5 }).unwrap();
    assert_pts_close(&g, &pts, 1e-12);
}

// 11
#[test]
fn translated_cloud_goals_equal_current() {
    let (pts, masses) = cloud();
    let body = ShapeMatchBody::new(pts.clone(), masses).unwrap();
    let moved = transform(&pts, &IDENTITY, [3.0, -7.5, 0.25]);
    let g = body.goals(&moved, Mode::Rigid).unwrap();
    assert_pts_close(&g, &moved, 1e-12);
}

// 12
#[test]
fn rotated_cloud_goals_equal_current() {
    let (pts, masses) = cloud();
    let body = ShapeMatchBody::new(pts.clone(), masses).unwrap();
    let rot = axis_angle([-0.4, 0.9, 0.2], 2.1);
    let moved = transform(&pts, &rot, [1.0, 2.0, 3.0]);
    let g = body.goals(&moved, Mode::Rigid).unwrap();
    assert_pts_close(&g, &moved, 1e-12);
    let g = body.goals(&moved, Mode::Linear { beta: 1.0 }).unwrap();
    assert_pts_close(&g, &moved, 1e-12);
}

// 13
#[test]
fn squashed_cube_rigid_goals_restore_edges() {
    let rest = cube();
    let body = ShapeMatchBody::new(rest.clone(), vec![1.0; 8]).unwrap();
    let squash: M3 = [[1.3, 0.0, 0.0], [0.0, 1.1, 0.0], [0.0, 0.0, 0.4]];
    let squashed = transform(&rest, &squash, [0.0, 0.0, -0.5]);
    let g = body.goals(&squashed, Mode::Rigid).unwrap();
    assert_same_shape(&g, &rest, 1e-12);
    // The goal centroid follows the current centroid.
    let gc = center_of_mass(&g, body.masses()).unwrap();
    let sc = center_of_mass(&squashed, body.masses()).unwrap();
    for k in 0..3 {
        assert!((gc[k] - sc[k]).abs() <= 1e-12);
    }
}

// 14
#[test]
fn linear_beta_zero_equals_rigid() {
    let (pts, masses) = cloud();
    let body = ShapeMatchBody::new(pts.clone(), masses).unwrap();
    let deform: M3 = [[1.2, 0.3, 0.0], [-0.1, 0.8, 0.2], [0.05, 0.0, 1.1]];
    let current = transform(&pts, &deform, [0.5, 0.5, 0.5]);
    let rigid = body.goals(&current, Mode::Rigid).unwrap();
    let linear = body.goals(&current, Mode::Linear { beta: 0.0 }).unwrap();
    assert_pts_close(&linear, &rigid, 1e-12);
}

// 15
#[test]
fn linear_beta_one_reproduces_affine_shear() {
    let (pts, masses) = cloud();
    let body = ShapeMatchBody::new(pts.clone(), masses).unwrap();
    // Simple shear has det = 1, so A/∛det(A) = A and goals reproduce it.
    let shear: M3 = [[1.0, 0.6, -0.2], [0.0, 1.0, 0.35], [0.0, 0.0, 1.0]];
    let sheared = transform(&pts, &shear, [-2.0, 0.5, 4.0]);
    let g = body.goals(&sheared, Mode::Linear { beta: 1.0 }).unwrap();
    assert_pts_close(&g, &sheared, 1e-12);
    // The rigid fit cannot reproduce a shear.
    let rigid = body.goals(&sheared, Mode::Rigid).unwrap();
    let max_err = rigid
        .iter()
        .zip(&sheared)
        .map(|(a, b)| dist(a, b))
        .fold(0.0, f64::max);
    assert!(max_err > 1e-2, "rigid fit unexpectedly exact: {max_err}");
}

// 16
#[test]
fn linear_mode_on_coplanar_points_is_degenerate() {
    let pts = vec![
        [0.0, 0.0, 1.0],
        [1.0, 0.0, 1.0],
        [0.0, 1.0, 1.0],
        [1.0, 1.0, 1.0],
        [0.5, 2.0, 1.0],
    ];
    let body = ShapeMatchBody::new(pts.clone(), vec![1.0; 5]).unwrap();
    assert_eq!(
        body.goals(&pts, Mode::Linear { beta: 0.5 }),
        Err(ShapeMatchError::Degenerate)
    );
    // Rigid mode handles the coplanar (non-collinear) case, even rotated
    // out of plane.
    let rot = axis_angle([1.0, 0.3, 0.0], 0.9);
    let moved = transform(&pts, &rot, [0.1, 0.2, 0.3]);
    let g = body.goals(&moved, Mode::Rigid).unwrap();
    assert_pts_close(&g, &moved, 1e-12);
}

// 17
#[test]
fn rigid_mode_on_collinear_points_is_degenerate() {
    let pts = vec![
        [0.0, 0.0, 0.0],
        [1.0, 1.0, 1.0],
        [2.0, 2.0, 2.0],
        [-3.0, -3.0, -3.0],
    ];
    let body = ShapeMatchBody::new(pts.clone(), vec![1.0, 2.0, 1.0, 0.5]).unwrap();
    assert_eq!(
        body.goals(&pts, Mode::Rigid),
        Err(ShapeMatchError::Degenerate)
    );
    let single = ShapeMatchBody::new(vec![[1.0, 2.0, 3.0]], vec![1.0]).unwrap();
    assert_eq!(
        single.goals(&[[1.0, 2.0, 3.0]], Mode::Rigid),
        Err(ShapeMatchError::Degenerate)
    );
}

// 18
#[test]
fn step_with_alpha_one_restores_rest_shape() {
    let rest = cube();
    let body = ShapeMatchBody::new(rest.clone(), vec![1.0; 8]).unwrap();
    let mut x = rest.clone();
    x[0] = [x[0][0] - 0.3, x[0][1] + 0.2, x[0][2] + 0.1];
    x[5] = [x[5][0] + 0.25, x[5][1], x[5][2] - 0.4];
    let mut v = vec![[0.0; 3]; 8];
    body.step(&mut x, &mut v, 0.01, 1.0, [0.0; 3], Mode::Rigid)
        .unwrap();
    assert_same_shape(&x, &rest, 1e-9);

    // Starting at rest with zero velocity, the shape stays put.
    let mut x2 = rest.clone();
    let mut v2 = vec![[0.0; 3]; 8];
    for _ in 0..10 {
        body.step(&mut x2, &mut v2, 0.01, 1.0, [0.0; 3], Mode::Rigid)
            .unwrap();
    }
    assert_pts_close(&x2, &rest, 1e-9);

    // With a softer alpha the deviation from the rest shape shrinks over
    // quasi-static steps (velocity reset each step).
    let mut x3 = rest.clone();
    x3[3] = [x3[3][0] + 0.5, x3[3][1] - 0.5, x3[3][2]];
    let deviation = |pts: &[V3]| {
        let g = body.goals(pts, Mode::Rigid).unwrap();
        g.iter()
            .zip(pts)
            .map(|(a, b)| dist(a, b))
            .fold(0.0, f64::max)
    };
    let initial = deviation(&x3);
    for _ in 0..40 {
        let mut v3 = vec![[0.0; 3]; 8];
        body.step(&mut x3, &mut v3, 0.01, 0.3, [0.0; 3], Mode::Rigid)
            .unwrap();
    }
    let final_dev = deviation(&x3);
    assert!(final_dev < 1e-5 * initial, "{initial} -> {final_dev}");
}

// 19
#[test]
fn step_conserves_linear_momentum_without_external_force() {
    let (rest, masses) = cloud();
    let body = ShapeMatchBody::new(rest.clone(), masses.clone()).unwrap();
    let deform: M3 = [[1.1, 0.2, 0.0], [0.0, 0.9, -0.1], [0.3, 0.0, 1.2]];
    let mut x = transform(&rest, &deform, [0.0, 1.0, 0.0]);
    let mut v: Vec<V3> = (0..rest.len())
        .map(|i| [0.1 * i as f64, -0.05, 0.2 - 0.03 * i as f64])
        .collect();
    let momentum = |v: &[V3]| {
        let mut p = [0.0; 3];
        for (vi, m) in v.iter().zip(&masses) {
            for k in 0..3 {
                p[k] += m * vi[k];
            }
        }
        p
    };
    let p0 = momentum(&v);
    for mode in [Mode::Rigid, Mode::Linear { beta: 0.4 }] {
        for _ in 0..50 {
            body.step(&mut x, &mut v, 0.005, 0.5, [0.0; 3], mode)
                .unwrap();
        }
    }
    let p1 = momentum(&v);
    for k in 0..3 {
        assert!(
            (p1[k] - p0[k]).abs() <= 1e-9,
            "axis {k}: {} vs {}",
            p0[k],
            p1[k]
        );
    }
}

// 20
#[test]
fn non_positive_dt_is_rejected() {
    let rest = cube();
    let body = ShapeMatchBody::new(rest.clone(), vec![1.0; 8]).unwrap();
    let mut x = rest.clone();
    let mut v = vec![[0.0; 3]; 8];
    for dt in [0.0, -0.01, f64::NAN, f64::INFINITY] {
        let err = body
            .step(&mut x, &mut v, dt, 0.5, [0.0; 3], Mode::Rigid)
            .unwrap_err();
        assert!(
            matches!(err, ShapeMatchError::InvalidParameter { name: "dt", .. }),
            "{err:?}"
        );
    }
    assert_eq!(x, rest);
}

// 21
#[test]
fn out_of_range_alpha_and_beta_are_rejected() {
    let rest = cube();
    let body = ShapeMatchBody::new(rest.clone(), vec![1.0; 8]).unwrap();
    let mut x = rest.clone();
    let mut v = vec![[0.0; 3]; 8];
    for alpha in [1.5, 0.0, -0.2, f64::NAN] {
        let err = body
            .step(&mut x, &mut v, 0.01, alpha, [0.0; 3], Mode::Rigid)
            .unwrap_err();
        assert!(
            matches!(err, ShapeMatchError::InvalidParameter { name: "alpha", .. }),
            "{err:?}"
        );
    }
    for beta in [-0.1, 1.01, f64::NAN] {
        let err = body.goals(&rest, Mode::Linear { beta }).unwrap_err();
        assert!(
            matches!(err, ShapeMatchError::InvalidParameter { name: "beta", .. }),
            "{err:?}"
        );
    }
}

// 22
#[test]
fn length_mismatch_is_rejected() {
    let rest = cube();
    assert_eq!(
        ShapeMatchBody::new(rest.clone(), vec![1.0; 7]),
        Err(ShapeMatchError::LengthMismatch {
            expected: 8,
            found: 7
        })
    );
    let body = ShapeMatchBody::new(rest.clone(), vec![1.0; 8]).unwrap();
    assert_eq!(
        body.goals(&rest[..5], Mode::Rigid),
        Err(ShapeMatchError::LengthMismatch {
            expected: 8,
            found: 5
        })
    );
    let mut x = rest.clone();
    let mut v = vec![[0.0; 3]; 3];
    assert_eq!(
        body.step(&mut x, &mut v, 0.01, 0.5, [0.0; 3], Mode::Rigid),
        Err(ShapeMatchError::LengthMismatch {
            expected: 8,
            found: 3
        })
    );
}

// 23
#[test]
fn results_are_bitwise_deterministic() {
    let run = || {
        let (rest, masses) = cloud();
        let body = ShapeMatchBody::new(rest.clone(), masses).unwrap();
        let deform: M3 = [[0.9, 0.4, 0.1], [-0.2, 1.3, 0.0], [0.1, -0.3, 0.7]];
        let mut x = transform(&rest, &deform, [0.2, 0.0, -0.4]);
        let mut v = vec![[0.0; 3]; rest.len()];
        for i in 0..30 {
            let mode = if i % 2 == 0 {
                Mode::Rigid
            } else {
                Mode::Linear { beta: 0.3 }
            };
            body.step(&mut x, &mut v, 0.01, 0.4, [0.0, -9.81, 0.0], mode)
                .unwrap();
        }
        x.iter()
            .chain(&v)
            .flat_map(|p| p.iter().map(|c| c.to_bits()))
            .collect::<Vec<u64>>()
    };
    assert_eq!(run(), run());
}

// 24
#[test]
fn gravity_only_free_fall_matches_v_equals_g_t() {
    let rest = cube();
    let body = ShapeMatchBody::new(rest.clone(), vec![2.0; 8]).unwrap();
    let mut x = rest.clone();
    let mut v = vec![[0.0; 3]; 8];
    let g = [0.0, -9.81, 0.0];
    let dt = 0.01;
    let steps = 100;
    for _ in 0..steps {
        body.step(&mut x, &mut v, dt, 0.7, g, Mode::Rigid).unwrap();
    }
    let t = dt * steps as f64;
    for vi in &v {
        for k in 0..3 {
            assert!((vi[k] - g[k] * t).abs() <= 1e-9, "{vi:?}");
        }
    }
    // Semi-implicit Euler displacement: Σ_{n=1..N} n·g·dt² = g·dt²·N(N+1)/2.
    let n = steps as f64;
    for (xi, x0) in x.iter().zip(&rest) {
        for k in 0..3 {
            let expected = x0[k] + g[k] * dt * dt * n * (n + 1.0) / 2.0;
            assert!((xi[k] - expected).abs() <= 1e-9);
        }
    }
    assert_same_shape(&x, &rest, 1e-9);
}

#[test]
fn non_finite_inputs_are_rejected() {
    let rest = cube();
    assert!(matches!(
        ShapeMatchBody::new(vec![[f64::NAN, 0.0, 0.0]], vec![1.0]),
        Err(ShapeMatchError::NonFinite { .. })
    ));
    assert_eq!(
        ShapeMatchBody::new(Vec::new(), Vec::new()),
        Err(ShapeMatchError::Empty)
    );
    let body = ShapeMatchBody::new(rest.clone(), vec![1.0; 8]).unwrap();
    let mut bad = rest.clone();
    bad[2][1] = f64::INFINITY;
    assert!(matches!(
        body.goals(&bad, Mode::Rigid),
        Err(ShapeMatchError::NonFinite { .. })
    ));
    let mut x = rest.clone();
    let mut v = vec![[0.0; 3]; 8];
    assert!(matches!(
        body.step(&mut x, &mut v, 0.01, 0.5, [0.0, f64::NAN, 0.0], Mode::Rigid),
        Err(ShapeMatchError::NonFinite { .. })
    ));
    v[4][0] = f64::NAN;
    assert!(matches!(
        body.step(&mut x, &mut v, 0.01, 0.5, [0.0; 3], Mode::Rigid),
        Err(ShapeMatchError::NonFinite { .. })
    ));
    assert_eq!(x, rest);
}

#[test]
fn error_display_is_informative() {
    let msgs = [
        ShapeMatchError::Empty.to_string(),
        ShapeMatchError::LengthMismatch {
            expected: 3,
            found: 2,
        }
        .to_string(),
        ShapeMatchError::InvalidParameter {
            name: "alpha",
            value: 1.5,
        }
        .to_string(),
        ShapeMatchError::Degenerate.to_string(),
    ];
    assert!(msgs[1].contains('3') && msgs[1].contains('2'));
    assert!(msgs[2].contains("alpha"));
    assert!(msgs.iter().all(|m| !m.is_empty()));
    let e: Box<dyn std::error::Error> = Box::new(ShapeMatchError::Degenerate);
    assert!(!e.to_string().is_empty());
}

/// Unit cube corners centred exactly on the origin (all coordinates ±0.5).
fn centred_cube() -> Vec<V3> {
    let mut pts = Vec::new();
    for &x in &[-0.5, 0.5] {
        for &y in &[-0.5, 0.5] {
            for &z in &[-0.5, 0.5] {
                pts.push([x, y, z]);
            }
        }
    }
    pts
}

// Regression (HR-G2102 #1): `Aqq⁻¹` must survive `|det Aqq|` overflowing or
// underflowing f64 when `Aqq` itself is finite and well conditioned.
#[test]
fn linear_mode_handles_extreme_masses() {
    let rest = cube();
    let rot = axis_angle([0.3, -0.5, 0.8], 0.9);
    let moved = transform(&rest, &rot, [1.0, -2.0, 0.5]);
    // Aqq = 2e103·I (det 8e309 overflows) and 2e-110·I (det 8e-330 underflows).
    for mass in [1e103, 1e-110] {
        let body = ShapeMatchBody::new(rest.clone(), vec![mass; 8]).unwrap();
        for beta in [0.0, 0.5, 1.0] {
            let g = body
                .goals(&moved, Mode::Linear { beta })
                .unwrap_or_else(|e| panic!("mass {mass} beta {beta}: {e}"));
            assert_pts_close(&g, &moved, 1e-12);
        }
    }
}

// Regression (HR-G2102 #1): huge rest geometry gives `Aqq ≈ 2e104·I`.
#[test]
fn linear_mode_handles_huge_rest_geometry() {
    let s = 1e52;
    let rest: Vec<V3> = cube()
        .iter()
        .map(|p| [p[0] * s, p[1] * s, p[2] * s])
        .collect();
    let body = ShapeMatchBody::new(rest.clone(), vec![1.0; 8]).unwrap();
    let rot = axis_angle([-0.2, 0.7, 0.4], 1.3);
    let moved = transform(&rest, &rot, [3.0 * s, -s, 0.5 * s]);
    for beta in [0.0, 0.5, 1.0] {
        let g = body
            .goals(&moved, Mode::Linear { beta })
            .unwrap_or_else(|e| panic!("beta {beta}: {e}"));
        assert_pts_close(&g, &moved, 1e-11 * s);
    }
}

// Regression (HR-G2102 #2): `A/∛det(A)` is scale invariant, so a uniformly
// scaled and rotated body must yield the rotated rest shape, not collapse to
// the centre of mass (det overflow) or report non-finite values (underflow).
#[test]
fn linear_mode_is_scale_invariant_for_extreme_uniform_scales() {
    let rest = centred_cube();
    let body = ShapeMatchBody::new(rest.clone(), vec![1.0; 8]).unwrap();
    // Exact 90° turn about z: every product is exact, so the current centre
    // of mass is exactly the origin and goals must equal R·x⁰ᵢ.
    let rot: M3 = [[0.0, -1.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0]];
    let expected = transform(&rest, &rot, [0.0; 3]);
    for s in [1e110, 1e-110] {
        let scaled_rot: M3 = [[0.0, -s, 0.0], [s, 0.0, 0.0], [0.0, 0.0, s]];
        let current = transform(&rest, &scaled_rot, [0.0; 3]);
        for beta in [0.0, 0.5, 1.0] {
            let g = body
                .goals(&current, Mode::Linear { beta })
                .unwrap_or_else(|e| panic!("scale {s} beta {beta}: {e}"));
            assert_pts_close(&g, &expected, 1e-12);
            assert_same_shape(&g, &rest, 1e-12);
        }
    }
}
