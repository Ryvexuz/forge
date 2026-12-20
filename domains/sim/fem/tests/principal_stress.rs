use fem::principal_stress::{
    Principal3, PrincipalError, StressTensor2, StressTensor3, invariants, lode_angle, max_shear,
    principal_2d, principal_3d, tresca, triaxiality, von_mises,
};
use std::f64::consts::{FRAC_PI_2, FRAC_PI_3, FRAC_PI_4, FRAC_PI_6};

fn assert_close(actual: f64, expected: f64, tol: f64, ctx: &str) {
    assert!(
        (actual - expected).abs() <= tol,
        "{ctx}: expected {expected:.16e}, got {actual:.16e} (diff={:.3e}, tol={tol:.3e})",
        (actual - expected).abs()
    );
}

fn assert_rel(actual: f64, expected: f64, rel: f64, scale: f64, ctx: &str) {
    assert_close(actual, expected, rel * scale, ctx);
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn mat_vec(a: &[[f64; 3]; 3], x: [f64; 3]) -> [f64; 3] {
    [dot(a[0], x), dot(a[1], x), dot(a[2], x)]
}

fn mat_mul(a: &[[f64; 3]; 3], b: &[[f64; 3]; 3]) -> [[f64; 3]; 3] {
    let mut c = [[0.0; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            c[i][j] = (0..3).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    c
}

fn transpose(a: &[[f64; 3]; 3]) -> [[f64; 3]; 3] {
    let mut t = [[0.0; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            t[i][j] = a[j][i];
        }
    }
    t
}

fn frob(t: &StressTensor3) -> f64 {
    let m = t.matrix();
    m.iter().flatten().map(|v| v * v).sum::<f64>().sqrt()
}

fn tensor_from_matrix(m: &[[f64; 3]; 3]) -> StressTensor3 {
    StressTensor3::new(m[0][0], m[1][1], m[2][2], m[0][1], m[1][2], m[2][0])
}

fn det3(m: &[[f64; 3]; 3]) -> f64 {
    dot(m[0], cross(m[1], m[2]))
}

/// Deterministic 64-bit LCG (Knuth MMIX constants).
struct Lcg(u64);

impl Lcg {
    fn next_f64(&mut self) -> f64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        ((self.0 >> 11) as f64) / ((1u64 << 53) as f64)
    }

    /// Uniform in `[-1, 1)`.
    fn sym(&mut self) -> f64 {
        2.0 * self.next_f64() - 1.0
    }

    fn tensor(&mut self, scale: f64) -> StressTensor3 {
        StressTensor3::new(
            scale * self.sym(),
            scale * self.sym(),
            scale * self.sym(),
            scale * self.sym(),
            scale * self.sym(),
            scale * self.sym(),
        )
    }

    /// Random proper rotation from a normalized quaternion.
    fn rotation(&mut self) -> [[f64; 3]; 3] {
        let mut q = [self.sym(), self.sym(), self.sym(), self.sym()];
        let n = q.iter().map(|v| v * v).sum::<f64>().sqrt();
        for v in &mut q {
            *v /= n;
        }
        let [w, x, y, z] = q;
        [
            [
                1.0 - 2.0 * (y * y + z * z),
                2.0 * (x * y - w * z),
                2.0 * (x * z + w * y),
            ],
            [
                2.0 * (x * y + w * z),
                1.0 - 2.0 * (x * x + z * z),
                2.0 * (y * z - w * x),
            ],
            [
                2.0 * (x * z - w * y),
                2.0 * (y * z + w * x),
                1.0 - 2.0 * (x * x + y * y),
            ],
        ]
    }
}

fn rotate(t: &StressTensor3, r: &[[f64; 3]; 3]) -> StressTensor3 {
    let m = mat_mul(&mat_mul(r, &t.matrix()), &transpose(r));
    tensor_from_matrix(&m)
}

/// Checks ordering, orthonormality, handedness and eigen residuals.
fn check_decomposition(t: &StressTensor3, p: &Principal3, ctx: &str) {
    let norm = frob(t);
    assert!(p.s1 >= p.s2 && p.s2 >= p.s3, "{ctx}: unsorted {p:?}");
    for i in 0..3 {
        for j in 0..3 {
            let expect = if i == j { 1.0 } else { 0.0 };
            assert_close(
                dot(p.dirs[i], p.dirs[j]),
                expect,
                1e-13,
                &format!("{ctx}: dirs[{i}].dirs[{j}]"),
            );
        }
    }
    let c = cross(p.dirs[0], p.dirs[1]);
    for k in 0..3 {
        assert_close(
            c[k],
            p.dirs[2][k],
            1e-13,
            &format!("{ctx}: right-handed {k}"),
        );
    }
    let m = t.matrix();
    for (s, v) in [p.s1, p.s2, p.s3].into_iter().zip(p.dirs) {
        let sv = mat_vec(&m, v);
        let res = [sv[0] - s * v[0], sv[1] - s * v[1], sv[2] - s * v[2]];
        let r = dot(res, res).sqrt();
        assert!(
            r <= 1e-10 * norm,
            "{ctx}: residual {r:.3e} for s={s:.6e} (norm {norm:.3e})"
        );
    }
}

#[test]
fn uniaxial_tension_principal_values_and_directions() {
    let t = StressTensor3::new(0.0, 250.0, 0.0, 0.0, 0.0, 0.0);
    let p = principal_3d(&t).unwrap();
    assert_close(p.s1, 250.0, 1e-12, "s1");
    assert_close(p.s2, 0.0, 1e-12, "s2");
    assert_close(p.s3, 0.0, 1e-12, "s3");
    assert_close(p.dirs[0][1].abs(), 1.0, 1e-14, "s1 along y");
    check_decomposition(&t, &p, "uniaxial");
}

#[test]
fn uniaxial_von_mises_equals_tresca_and_twice_max_shear() {
    let t = StressTensor3::new(-180.0, 0.0, 0.0, 0.0, 0.0, 0.0);
    let vm = von_mises(&t).unwrap();
    let tr = tresca(&t).unwrap();
    assert_close(vm, 180.0, 1e-12, "von Mises");
    assert_close(tr, 180.0, 1e-12, "Tresca");
    assert_close(max_shear(&t).unwrap(), 90.0, 1e-12, "max shear");
    assert_close(
        lode_angle(&t).unwrap(),
        FRAC_PI_3,
        1e-12,
        "compression Lode",
    );
    assert_close(triaxiality(&t).unwrap(), -1.0 / 3.0, 1e-15, "triaxiality");
}

#[test]
fn uniaxial_tension_lode_and_triaxiality() {
    let t = StressTensor3::new(0.0, 0.0, 7.0, 0.0, 0.0, 0.0);
    assert_close(lode_angle(&t).unwrap(), 0.0, 1e-7, "tension Lode");
    assert_close(triaxiality(&t).unwrap(), 1.0 / 3.0, 1e-15, "triaxiality");
}

#[test]
fn pure_shear_3d() {
    let tau = 40.0;
    let t = StressTensor3::new(0.0, 0.0, 0.0, tau, 0.0, 0.0);
    let p = principal_3d(&t).unwrap();
    assert_close(p.s1, tau, 1e-12, "s1");
    assert_close(p.s2, 0.0, 1e-12, "s2");
    assert_close(p.s3, -tau, 1e-12, "s3");
    let h = std::f64::consts::FRAC_1_SQRT_2;
    assert_close(p.dirs[0][0].abs(), h, 1e-14, "s1 dir x");
    assert_close(p.dirs[0][1].abs(), h, 1e-14, "s1 dir y");
    assert_close(p.dirs[2][2].abs(), 0.0, 1e-14, "s3 dir z");
    assert_close(von_mises(&t).unwrap(), 3.0_f64.sqrt() * tau, 1e-12, "vm");
    assert_close(tresca(&t).unwrap(), 2.0 * tau, 1e-12, "tresca");
    assert_close(max_shear(&t).unwrap(), tau, 1e-12, "max shear");
    assert_close(lode_angle(&t).unwrap(), FRAC_PI_6, 1e-12, "Lode");
    assert_close(triaxiality(&t).unwrap(), 0.0, 1e-15, "triaxiality");
    check_decomposition(&t, &p, "pure shear");
}

#[test]
fn pure_shear_2d_mohr() {
    let m = principal_2d(&StressTensor2::new(0.0, 0.0, 30.0)).unwrap();
    assert_close(m.center, 0.0, 0.0, "center");
    assert_close(m.radius, 30.0, 1e-13, "radius");
    assert_close(m.s1, 30.0, 1e-13, "s1");
    assert_close(m.s2, -30.0, 1e-13, "s2");
    assert_close(m.angle, FRAC_PI_4, 1e-15, "angle");
    assert_close(m.max_shear, 30.0, 1e-13, "max shear");
}

#[test]
fn mohr_general_state_and_angle_range() {
    let m = principal_2d(&StressTensor2::new(80.0, -40.0, 25.0)).unwrap();
    assert_close(m.center, 20.0, 1e-13, "center");
    assert_close(m.radius, 65.0, 1e-13, "radius");
    assert_close(m.s1, 85.0, 1e-13, "s1");
    assert_close(m.s2, -45.0, 1e-13, "s2");
    assert_close(m.angle, 0.5 * (25.0_f64).atan2(60.0), 1e-15, "angle");
    // s1 along y: angle is exactly pi/2, never -pi/2, including for -0.0 shear.
    for xy in [0.0, -0.0] {
        let m = principal_2d(&StressTensor2::new(1.0, 5.0, xy)).unwrap();
        assert_eq!(m.angle, FRAC_PI_2, "xy={xy:?}");
        assert_close(m.s1, 5.0, 0.0, "s1 y");
    }
    // Angle range sweep with the direction check.
    let mut rng = Lcg(11);
    for i in 0..200 {
        let t = StressTensor2::new(rng.sym() * 10.0, rng.sym() * 10.0, rng.sym() * 10.0);
        let m = principal_2d(&t).unwrap();
        assert!(
            m.angle > -FRAC_PI_2 && m.angle <= FRAC_PI_2,
            "case {i}: {}",
            m.angle
        );
        assert!(m.s1 >= m.s2);
        let (c, s) = (m.angle.cos(), m.angle.sin());
        let sv = [t.xx * c + t.xy * s, t.xy * c + t.yy * s];
        assert_close(sv[0], m.s1 * c, 1e-12, &format!("case {i} x"));
        assert_close(sv[1], m.s1 * s, 1e-12, &format!("case {i} y"));
    }
}

#[test]
fn mohr_isotropic_has_zero_angle_and_radius() {
    let m = principal_2d(&StressTensor2::new(-3.0, -3.0, 0.0)).unwrap();
    assert_eq!(m.angle, 0.0);
    assert_eq!(m.radius, 0.0);
    assert_eq!(m.s1, -3.0);
    assert_eq!(m.s2, -3.0);
}

#[test]
fn hydrostatic_returns_triple_and_identity() {
    let t = StressTensor3::new(-12.5, -12.5, -12.5, 0.0, 0.0, 0.0);
    let p = principal_3d(&t).unwrap();
    assert_eq!((p.s1, p.s2, p.s3), (-12.5, -12.5, -12.5));
    assert_eq!(p.dirs, [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]);
    assert_eq!(von_mises(&t).unwrap(), 0.0);
    assert_eq!(tresca(&t).unwrap(), 0.0);
    assert_eq!(max_shear(&t).unwrap(), 0.0);
    assert_eq!(triaxiality(&t), Err(PrincipalError::DegenerateScale));
    assert_eq!(lode_angle(&t), Err(PrincipalError::DegenerateScale));
}

#[test]
fn zero_tensor_is_valid_hydrostatic() {
    let t = StressTensor3::new(0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
    let p = principal_3d(&t).unwrap();
    assert_eq!((p.s1, p.s2, p.s3), (0.0, 0.0, 0.0));
    assert_eq!(invariants(&t).unwrap().i3, 0.0);
    assert_eq!(von_mises(&t).unwrap(), 0.0);
    assert_eq!(triaxiality(&t), Err(PrincipalError::DegenerateScale));
    let m = principal_2d(&StressTensor2::new(0.0, 0.0, 0.0)).unwrap();
    assert_eq!((m.s1, m.s2, m.angle), (0.0, 0.0, 0.0));
}

#[test]
fn biaxial_equal_repeated_root() {
    let t = StressTensor3::new(100.0, 100.0, 0.0, 0.0, 0.0, 0.0);
    let p = principal_3d(&t).unwrap();
    assert_close(p.s1, 100.0, 1e-12, "s1");
    assert_close(p.s2, 100.0, 1e-12, "s2");
    assert_close(p.s3, 0.0, 1e-12, "s3");
    assert_close(p.dirs[2][2].abs(), 1.0, 1e-14, "s3 along z");
    assert_close(von_mises(&t).unwrap(), 100.0, 1e-12, "vm");
    assert_close(lode_angle(&t).unwrap(), FRAC_PI_3, 1e-7, "equibiaxial Lode");
    check_decomposition(&t, &p, "biaxial equal");
}

#[test]
fn repeated_roots_rotated_keep_accuracy() {
    let mut rng = Lcg(0x5eed);
    let diags = [
        [3.0, 3.0, -1.0],
        [-2.0, 5.0, 5.0],
        [1.0, 1.0 + 1e-9, 4.0],
        [7.0, 7.0 - 1e-12, -7.0],
        [0.0, 0.0, 1e-3],
    ];
    for (k, d) in diags.iter().enumerate() {
        for i in 0..20 {
            let r = rng.rotation();
            let base = StressTensor3::new(d[0], d[1], d[2], 0.0, 0.0, 0.0);
            let t = rotate(&base, &r);
            let p = principal_3d(&t).unwrap();
            let mut sorted = *d;
            sorted.sort_by(|a, b| b.total_cmp(a));
            let scale = d.iter().fold(0.0_f64, |a, v| a.max(v.abs()));
            let ctx = format!("diag {k} rot {i}");
            assert_rel(p.s1, sorted[0], 1e-13, scale, &ctx);
            assert_rel(p.s2, sorted[1], 1e-13, scale, &ctx);
            assert_rel(p.s3, sorted[2], 1e-13, scale, &ctx);
            check_decomposition(&t, &p, &ctx);
        }
    }
}

#[test]
fn two_d_and_three_d_agree_in_plane() {
    let mut rng = Lcg(42);
    for i in 0..100 {
        let t2 = StressTensor2::new(rng.sym() * 50.0, rng.sym() * 50.0, rng.sym() * 50.0);
        let m = principal_2d(&t2).unwrap();
        let p = principal_3d(&t2.to_3d()).unwrap();
        let mut expect = [m.s1, m.s2, 0.0];
        expect.sort_by(|a, b| b.total_cmp(a));
        let ctx = format!("case {i}");
        assert_rel(p.s1, expect[0], 1e-13, 50.0, &ctx);
        assert_rel(p.s2, expect[1], 1e-13, 50.0, &ctx);
        assert_rel(p.s3, expect[2], 1e-13, 50.0, &ctx);
        // The out-of-plane direction belongs to the zero root.
        let zi = [p.s1, p.s2, p.s3]
            .iter()
            .position(|s| s.abs() <= 1e-12 * 50.0)
            .unwrap();
        assert_close(p.dirs[zi][2].abs(), 1.0, 1e-10, &ctx);
        check_decomposition(&t2.to_3d(), &p, &ctx);
    }
}

#[test]
fn invariants_preserved_under_random_rotation() {
    let mut rng = Lcg(2024);
    for i in 0..100 {
        let t = rng.tensor(100.0);
        let r = rng.rotation();
        let tr = rotate(&t, &r);
        let a = invariants(&t).unwrap();
        let b = invariants(&tr).unwrap();
        let n = frob(&t);
        let ctx = format!("case {i}");
        assert_rel(b.i1, a.i1, 1e-12, n, &ctx);
        assert_rel(b.i2, a.i2, 1e-12, n * n, &ctx);
        assert_rel(b.i3, a.i3, 1e-12, n * n * n, &ctx);
        assert_rel(b.j2, a.j2, 1e-12, n * n, &ctx);
        assert_rel(b.j3, a.j3, 1e-12, n * n * n, &ctx);
        let pa = principal_3d(&t).unwrap();
        let pb = principal_3d(&tr).unwrap();
        assert_rel(pb.s1, pa.s1, 1e-12, n, &ctx);
        assert_rel(pb.s2, pa.s2, 1e-12, n, &ctx);
        assert_rel(pb.s3, pa.s3, 1e-12, n, &ctx);
    }
}

#[test]
fn trace_and_determinant_match_principal_values() {
    let mut rng = Lcg(7);
    for i in 0..200 {
        let t = rng.tensor(10.0);
        let p = principal_3d(&t).unwrap();
        let inv = invariants(&t).unwrap();
        let n = frob(&t);
        let ctx = format!("case {i}");
        assert_rel(p.s1 + p.s2 + p.s3, t.xx + t.yy + t.zz, 1e-13, n, &ctx);
        assert_rel(p.s1 + p.s2 + p.s3, inv.i1, 1e-13, n, &ctx);
        assert_rel(
            p.s1 * p.s2 * p.s3,
            det3(&t.matrix()),
            1e-12,
            n * n * n,
            &ctx,
        );
        assert_rel(p.s1 * p.s2 * p.s3, inv.i3, 1e-12, n * n * n, &ctx);
        assert_rel(
            p.s1 * p.s2 + p.s2 * p.s3 + p.s3 * p.s1,
            inv.i2,
            1e-12,
            n * n,
            &ctx,
        );
    }
}

#[test]
fn eigen_residual_and_orthonormal_frame_random() {
    let mut rng = Lcg(99);
    for i in 0..500 {
        let scale = 1.0 + 1000.0 * rng.next_f64();
        let t = rng.tensor(scale);
        let p = principal_3d(&t).unwrap();
        check_decomposition(&t, &p, &format!("case {i}"));
    }
}

#[test]
fn near_hydrostatic_with_large_mean() {
    // Mean 1e6 with a unit deviator: values must still resolve to the shift.
    let t = StressTensor3::new(1e6 + 1.0, 1e6, 1e6 - 1.0, 0.0, 0.0, 0.0);
    let p = principal_3d(&t).unwrap();
    assert_close(p.s1, 1e6 + 1.0, 1e-9, "s1");
    assert_close(p.s2, 1e6, 1e-9, "s2");
    assert_close(p.s3, 1e6 - 1.0, 1e-9, "s3");
    check_decomposition(&t, &p, "near hydrostatic");
}

#[test]
fn invariants_closed_form_values() {
    let t = StressTensor3::new(1.0, 2.0, 3.0, 4.0, 5.0, 6.0);
    let inv = invariants(&t).unwrap();
    assert_close(inv.i1, 6.0, 1e-14, "i1");
    // xx yy + yy zz + zz xx - xy^2 - yz^2 - zx^2 = 2 + 6 + 3 - 16 - 25 - 36
    assert_close(inv.i2, -66.0, 1e-13, "i2");
    assert_close(inv.i3, det3(&t.matrix()), 1e-12, "i3");
    // J2 = I1^2 / 3 - I2
    assert_close(inv.j2, 36.0 / 3.0 + 66.0, 1e-12, "j2");
    // J3 = 2 I1^3 / 27 - I1 I2 / 3 + I3
    let j3 = 2.0 * 216.0 / 27.0 + 6.0 * 66.0 / 3.0 + inv.i3;
    assert_close(inv.j3, j3, 1e-11, "j3");
    assert_close(von_mises(&t).unwrap(), (3.0 * inv.j2).sqrt(), 1e-12, "vm");
}

#[test]
fn tresca_max_shear_match_principal_spread() {
    let mut rng = Lcg(31337);
    for i in 0..100 {
        let t = rng.tensor(20.0);
        let p = principal_3d(&t).unwrap();
        let ctx = format!("case {i}");
        assert_rel(tresca(&t).unwrap(), p.s1 - p.s3, 1e-13, 20.0, &ctx);
        assert_rel(
            max_shear(&t).unwrap(),
            0.5 * (p.s1 - p.s3),
            1e-13,
            20.0,
            &ctx,
        );
        let vm = von_mises(&t).unwrap();
        let tr = tresca(&t).unwrap();
        // von Mises is bounded by Tresca: sqrt(3)/2 * Tresca <= vm <= Tresca.
        assert!(vm <= tr * (1.0 + 1e-12), "{ctx}: vm {vm} > tresca {tr}");
        assert!(vm >= 0.5 * 3.0_f64.sqrt() * tr * (1.0 - 1e-12), "{ctx}");
        let lode = lode_angle(&t).unwrap();
        assert!((0.0..=FRAC_PI_3).contains(&lode), "{ctx}: lode {lode}");
        let mean = (t.xx + t.yy + t.zz) / 3.0;
        assert_rel(triaxiality(&t).unwrap(), mean / vm, 1e-12, 1.0, &ctx);
    }
}

#[test]
fn nan_and_inf_rejected_everywhere() {
    let bad = [f64::NAN, f64::INFINITY, f64::NEG_INFINITY];
    for b in bad {
        for k in 0..6 {
            let mut c = [1.0, 2.0, 3.0, 0.5, 0.25, 0.125];
            c[k] = b;
            let t = StressTensor3::new(c[0], c[1], c[2], c[3], c[4], c[5]);
            let e = PrincipalError::NonFinite;
            assert_eq!(principal_3d(&t), Err(e));
            assert_eq!(invariants(&t), Err(e));
            assert_eq!(von_mises(&t), Err(e));
            assert_eq!(tresca(&t), Err(e));
            assert_eq!(max_shear(&t), Err(e));
            assert_eq!(lode_angle(&t), Err(e));
            assert_eq!(triaxiality(&t), Err(e));
            assert_eq!(t.norm(), Err(PrincipalError::NonFinite));
        }
        for k in 0..3 {
            let mut c = [1.0, 2.0, 3.0];
            c[k] = b;
            let t = StressTensor2::new(c[0], c[1], c[2]);
            assert_eq!(principal_2d(&t), Err(PrincipalError::NonFinite));
        }
    }
}

#[test]
fn tiny_scale_1e_minus_300() {
    let base = StressTensor3::new(3.0, -1.0, 2.0, 0.7, -0.4, 1.1);
    let s = 1e-300;
    let t = StressTensor3::new(
        base.xx * s,
        base.yy * s,
        base.zz * s,
        base.xy * s,
        base.yz * s,
        base.zx * s,
    );
    let pb = principal_3d(&base).unwrap();
    let pt = principal_3d(&t).unwrap();
    let n = frob(&base);
    assert_rel(pt.s1 / s, pb.s1, 1e-12, n, "s1");
    assert_rel(pt.s2 / s, pb.s2, 1e-12, n, "s2");
    assert_rel(pt.s3 / s, pb.s3, 1e-12, n, "s3");
    for i in 0..3 {
        for k in 0..3 {
            assert_close(pt.dirs[i][k], pb.dirs[i][k], 1e-12, "dirs");
        }
    }
    assert_rel(
        von_mises(&t).unwrap() / s,
        von_mises(&base).unwrap(),
        1e-12,
        n,
        "vm",
    );
    assert_rel(
        tresca(&t).unwrap() / s,
        tresca(&base).unwrap(),
        1e-12,
        n,
        "tresca",
    );
    assert_close(
        lode_angle(&t).unwrap(),
        lode_angle(&base).unwrap(),
        1e-12,
        "lode",
    );
    assert_close(
        triaxiality(&t).unwrap(),
        triaxiality(&base).unwrap(),
        1e-12,
        "triax",
    );
    assert_rel(t.norm().unwrap() / s, n, 1e-12, n, "norm");
    // I2 ~ 1e-600 underflows: fail closed rather than return a silent zero.
    assert_eq!(invariants(&t), Err(PrincipalError::DegenerateScale));
    let m = principal_2d(&StressTensor2::new(2.0 * s, -s, 0.5 * s)).unwrap();
    let mb = principal_2d(&StressTensor2::new(2.0, -1.0, 0.5)).unwrap();
    assert_rel(m.s1 / s, mb.s1, 1e-12, 2.0, "2d s1");
    assert_close(m.angle, mb.angle, 1e-15, "2d angle");
}

#[test]
fn large_scale_1e150() {
    let base = StressTensor3::new(-2.0, 5.0, 1.0, 0.3, 2.2, -1.4);
    let s = 1e150;
    let t = StressTensor3::new(
        base.xx * s,
        base.yy * s,
        base.zz * s,
        base.xy * s,
        base.yz * s,
        base.zx * s,
    );
    let pb = principal_3d(&base).unwrap();
    let pt = principal_3d(&t).unwrap();
    let n = frob(&base);
    assert_rel(pt.s1 / s, pb.s1, 1e-12, n, "s1");
    assert_rel(pt.s2 / s, pb.s2, 1e-12, n, "s2");
    assert_rel(pt.s3 / s, pb.s3, 1e-12, n, "s3");
    check_decomposition(&t, &pt, "1e150");
    for i in 0..3 {
        for k in 0..3 {
            assert_close(pt.dirs[i][k], pb.dirs[i][k], 1e-12, "1e150 dirs");
        }
    }
    assert_rel(
        von_mises(&t).unwrap() / s,
        von_mises(&base).unwrap(),
        1e-12,
        n,
        "vm",
    );
    assert_close(
        triaxiality(&t).unwrap(),
        triaxiality(&base).unwrap(),
        1e-12,
        "triax",
    );
    // I2 ~ 1e300 fits; I3 ~ 1e450 overflows and must fail closed.
    assert_eq!(invariants(&t), Err(PrincipalError::DegenerateScale));
    let t2 = StressTensor3::new(1e100, 0.0, 0.0, 0.0, 0.0, 0.0);
    let inv = invariants(&t2).unwrap();
    assert_rel(inv.i3, 0.0, 0.0, 1.0, "uniaxial i3 zero");
    assert_rel(inv.j2, 1e200 / 3.0, 1e-12, 1e200, "j2 at 1e100");
}

#[test]
fn scale_invariance_general_factors() {
    let mut rng = Lcg(5150);
    for i in 0..50 {
        let t = rng.tensor(1.0);
        let p = principal_3d(&t).unwrap();
        let n = frob(&t);
        for k in [3.7, 1e-7, 1e9, 0.1] {
            let ts = StressTensor3::new(t.xx * k, t.yy * k, t.zz * k, t.xy * k, t.yz * k, t.zx * k);
            let ps = principal_3d(&ts).unwrap();
            let ctx = format!("case {i} k {k}");
            assert_rel(ps.s1 / k, p.s1, 1e-12, n, &ctx);
            assert_rel(ps.s2 / k, p.s2, 1e-12, n, &ctx);
            assert_rel(ps.s3 / k, p.s3, 1e-12, n, &ctx);
            assert_rel(
                von_mises(&ts).unwrap() / k,
                von_mises(&t).unwrap(),
                1e-12,
                n,
                &ctx,
            );
        }
    }
}

#[test]
fn power_of_two_scaling_is_bit_exact() {
    let t = StressTensor3::new(0.3, -1.7, 2.9, 0.11, -0.73, 1.37);
    let p = principal_3d(&t).unwrap();
    let k = 2f64.powi(400);
    let ts = StressTensor3::new(t.xx * k, t.yy * k, t.zz * k, t.xy * k, t.yz * k, t.zx * k);
    let ps = principal_3d(&ts).unwrap();
    assert_eq!(ps.s1, p.s1 * k);
    assert_eq!(ps.s2, p.s2 * k);
    assert_eq!(ps.s3, p.s3 * k);
    assert_eq!(ps.dirs, p.dirs);
}

#[test]
fn negative_scaling_flips_order() {
    let t = StressTensor3::new(4.0, -1.0, 2.0, 0.5, 0.25, -0.75);
    let neg = StressTensor3::new(-4.0, 1.0, -2.0, -0.5, -0.25, 0.75);
    let p = principal_3d(&t).unwrap();
    let q = principal_3d(&neg).unwrap();
    assert_close(q.s1, -p.s3, 1e-13, "s1");
    assert_close(q.s2, -p.s2, 1e-13, "s2");
    assert_close(q.s3, -p.s1, 1e-13, "s3");
    check_decomposition(&neg, &q, "negated");
}

#[test]
fn subnormal_and_overflowing_inputs_fail_closed() {
    let sub = StressTensor3::new(1e-310, 0.0, 0.0, 0.0, 0.0, 0.0);
    assert_eq!(principal_3d(&sub), Err(PrincipalError::DegenerateScale));
    assert_eq!(
        principal_2d(&StressTensor2::new(0.0, 5e-324, 0.0)),
        Err(PrincipalError::DegenerateScale)
    );
    // Every component near f64::MAX: s1 = 3 * 1.5e308 overflows.
    let big = 1.5e308;
    let t = StressTensor3::new(big, big, big, big, big, big);
    assert_eq!(principal_3d(&t), Err(PrincipalError::DegenerateScale));
    // ...but a single huge axial component is representable.
    let one = StressTensor3::new(big, 0.0, 0.0, 0.0, 0.0, 0.0);
    let p = principal_3d(&one).unwrap();
    assert_eq!(p.s1, big);
    assert_close(von_mises(&one).unwrap() / big, 1.0, 1e-15, "vm near max");
}

#[test]
fn deterministic_repeat_and_canonical_signs() {
    let mut rng = Lcg(1);
    for _ in 0..50 {
        let t = rng.tensor(5.0);
        let a = principal_3d(&t).unwrap();
        let b = principal_3d(&t).unwrap();
        assert_eq!(a, b);
        for d in &a.dirs[..2] {
            let k = (0..3)
                .max_by(|&i, &j| d[i].abs().total_cmp(&d[j].abs()).then(j.cmp(&i)))
                .unwrap();
            assert!(d[k] > 0.0, "canonical sign {d:?}");
        }
    }
}

#[test]
fn error_display_is_descriptive() {
    assert!(PrincipalError::NonFinite.to_string().contains("NaN"));
    assert!(
        PrincipalError::DegenerateScale
            .to_string()
            .contains("degenerate")
    );
}

#[test]
fn invariants_hydrostatic_rounding_noise_is_zero_deviator() {
    // Exact hydrostatic tensor whose mean `(s + s + s) / 3` is 1 ulp off `s`;
    // I1, I2, I3 are all normal, so the call must succeed with J2 = J3 = 0.
    let s = 1.7e-87;
    let inv = invariants(&StressTensor3::new(s, s, s, 0.0, 0.0, 0.0)).unwrap();
    assert_rel(inv.i1, 3.0 * s, 1e-15, 3.0 * s, "hydro i1");
    assert_rel(inv.i2, 3.0 * s * s, 1e-15, 3.0 * s * s, "hydro i2");
    assert_rel(inv.i3, s * s * s, 1e-15, s * s * s, "hydro i3");
    assert_eq!(inv.j2, 0.0, "hydro j2");
    assert_eq!(inv.j3, 0.0, "hydro j3");

    // Sweep the reported failing range: every exact hydrostatic tensor
    // with normal I3 yields zero deviatoric invariants.
    let mut s = 1e-102;
    while s <= 1e-80 {
        let inv = invariants(&StressTensor3::new(s, s, s, 0.0, 0.0, 0.0))
            .unwrap_or_else(|e| panic!("s={s:e}: {e:?}"));
        assert_eq!((inv.j2, inv.j3), (0.0, 0.0), "s={s:e}");
        s *= 1.27;
    }

    // Unit scale with shear far below the hydrostatic tolerance: the other
    // measures treat it as hydrostatic, so invariants must agree.
    let t = StressTensor3::new(1.0, 1.0, 1.0, 1e-155, 0.0, 0.0);
    let inv = invariants(&t).unwrap();
    assert_eq!(inv.i1, 3.0);
    assert_eq!(inv.i2, 3.0);
    assert_eq!(inv.i3, 1.0);
    assert_eq!((inv.j2, inv.j3), (0.0, 0.0));
    assert_eq!(tresca(&t).unwrap(), 0.0);
    assert_eq!(max_shear(&t).unwrap(), 0.0);
    let p = principal_3d(&t).unwrap();
    assert_eq!((p.s1, p.s2, p.s3), (1.0, 1.0, 1.0));
}
