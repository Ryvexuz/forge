//! Mobility and constraint-redundancy analysis tests.

use assemblies_drawings::mobility::{
    Body, BodyId, FreeMotion, Joint, JointKind, Mechanism, MobilityError, MobilityReport,
};

const Z: [f64; 3] = [0.0, 0.0, 1.0];
const X: [f64; 3] = [1.0, 0.0, 0.0];

fn mech(grounded: &[BodyId], free: &[BodyId], joints: &[Joint]) -> Mechanism {
    let mut m = Mechanism::new();
    for &id in grounded {
        m.add_body(Body::new(id, true)).unwrap();
    }
    for &id in free {
        m.add_body(Body::new(id, false)).unwrap();
    }
    for &j in joints {
        m.add_joint(j).unwrap();
    }
    m
}

fn rev(a: BodyId, b: BodyId, origin: [f64; 3], axis: [f64; 3]) -> Joint {
    Joint::new(JointKind::Revolute, a, b, origin, axis)
}

fn four_bar_joints() -> Vec<Joint> {
    vec![
        rev(0, 1, [0.0, 0.0, 0.0], Z),
        rev(1, 2, [0.0, 1.0, 0.0], Z),
        rev(2, 3, [2.0, 1.5, 0.0], Z),
        rev(3, 0, [2.5, 0.0, 0.0], Z),
    ]
}

fn four_bar() -> Mechanism {
    mech(&[0], &[1, 2, 3], &four_bar_joints())
}

/// Every free-motion basis vector satisfies `J v ≈ 0` and the basis is
/// orthonormal.
fn assert_null_space(m: &Mechanism) -> Vec<FreeMotion> {
    let jac = m.constraint_jacobian().unwrap();
    let motions = m.free_motions().unwrap();
    let stacked: Vec<Vec<f64>> = motions
        .iter()
        .map(|fm| {
            jac.bodies
                .iter()
                .flat_map(|id| fm[id].iter().copied())
                .collect()
        })
        .collect();
    for v in &stacked {
        let jv = jac.apply(v).unwrap();
        let worst = jv.iter().fold(0.0_f64, |acc, x| acc.max(x.abs()));
        assert!(worst < 1e-9, "J v residual {worst}");
    }
    for (i, a) in stacked.iter().enumerate() {
        for (k, b) in stacked.iter().enumerate() {
            let d: f64 = a.iter().zip(b).map(|(x, y)| x * y).sum();
            let expected = if i == k { 1.0 } else { 0.0 };
            assert!((d - expected).abs() < 1e-9, "basis not orthonormal");
        }
    }
    motions
}

fn assert_invariants(r: &MobilityReport) {
    assert_eq!(r.jacobian_dof + r.rank, r.coordinates);
    assert_eq!(r.redundant_constraints + r.rank, r.constraint_rows);
    assert_eq!(
        r.jacobian_dof as i64 - r.gruebler_dof,
        r.redundant_constraints as i64
    );
    if r.redundant_constraints > 0 {
        assert!(r.jacobian_dof as i64 >= r.gruebler_dof);
        assert!(r.overconstrained);
    } else {
        assert!(!r.overconstrained);
    }
}

fn analyze(m: &Mechanism) -> MobilityReport {
    let r = m.analyze().unwrap();
    assert_invariants(&r);
    assert_null_space(m);
    r
}

fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

/// Euclidean norm, scaled by the largest entry so tiny entries do not
/// underflow when squared.
fn norm(v: &[f64]) -> f64 {
    let m = v.iter().fold(0.0_f64, |a, x| a.max(x.abs()));
    if m == 0.0 {
        return 0.0;
    }
    m * v.iter().map(|x| (x / m) * (x / m)).sum::<f64>().sqrt()
}

// ---------------------------------------------------------------- mechanisms

#[test]
fn planar_four_bar_grubler_negative_jacobian_one_dof() {
    let r = analyze(&four_bar());
    assert_eq!(r.gruebler_dof, -2);
    assert_eq!(r.coordinates, 18);
    assert_eq!(r.constraint_rows, 20);
    assert_eq!(r.jacobian_dof, 1);
    assert_eq!(r.rank, 17);
    assert_eq!(r.redundant_constraints, 3);
    assert!(r.overconstrained);
    assert_eq!(r.underconstrained_bodies, vec![1, 2, 3]);
}

#[test]
fn four_bar_free_motion_is_planar() {
    let motions = assert_null_space(&four_bar());
    assert_eq!(motions.len(), 1);
    for twist in motions[0].values() {
        // Planar motion in xy: ω along z, v in the plane.
        assert!(twist[0].abs() < 1e-9 && twist[1].abs() < 1e-9);
        assert!(twist[5].abs() < 1e-9);
    }
    // Crank rotates about the ground pivot at the origin: v_origin = 0.
    let crank = motions[0][&1];
    assert!(crank[2].abs() > 1e-6);
    assert!(norm(&crank[3..]) < 1e-9);
}

#[test]
fn slider_crank_one_dof_three_redundancies() {
    let m = mech(
        &[0],
        &[1, 2, 3],
        &[
            rev(0, 1, [0.0, 0.0, 0.0], Z),
            rev(1, 2, [1.0, 1.0, 0.0], Z),
            rev(2, 3, [3.0, 0.0, 0.0], Z),
            Joint::new(JointKind::Prismatic, 3, 0, [3.0, 0.0, 0.0], X),
        ],
    );
    let r = analyze(&m);
    assert_eq!(r.gruebler_dof, -2);
    assert_eq!(r.jacobian_dof, 1);
    assert_eq!(r.redundant_constraints, 3);
    // The slider only translates along x.
    let motions = m.free_motions().unwrap();
    let slider = motions[0][&3];
    assert!(norm(&slider[..3]) < 1e-9);
    assert!(slider[4].abs() < 1e-9 && slider[5].abs() < 1e-9);
    assert!(slider[3].abs() > 1e-6);
}

#[test]
fn door_with_two_coaxial_hinges() {
    // Two coaxial revolutes: 10 constraint rows, but only the 5 of one
    // hinge are independent, so the door keeps 1 DOF with 5 redundant
    // constraints (Grübler: 6 - 10 = -4).
    let m = mech(
        &[0],
        &[1],
        &[rev(0, 1, [0.0, 0.0, 0.0], Z), rev(0, 1, [0.0, 0.0, 2.0], Z)],
    );
    let r = analyze(&m);
    assert_eq!(r.gruebler_dof, -4);
    assert_eq!(r.jacobian_dof, 1);
    assert_eq!(r.redundant_constraints, 5);
    let t = m.free_motions().unwrap()[0][&1];
    assert!((t[2].abs() - 1.0).abs() < 1e-9, "rotation about z: {t:?}");
    assert!(norm(&t[3..]) < 1e-9, "axis passes through the origin");
}

#[test]
fn door_with_hinge_and_cylindrical_sleeve() {
    // Revolute + coaxial cylindrical: 5 + 4 rows, rank 5 → 4 redundancies.
    let m = mech(
        &[0],
        &[1],
        &[
            rev(0, 1, [1.0, 1.0, 0.0], Z),
            Joint::new(JointKind::Cylindrical, 0, 1, [1.0, 1.0, 2.0], Z),
        ],
    );
    let r = analyze(&m);
    assert_eq!(r.gruebler_dof, -3);
    assert_eq!(r.jacobian_dof, 1);
    assert_eq!(r.redundant_constraints, 4);
}

#[test]
fn door_with_spherical_and_cylindrical_has_two_redundancies() {
    let m = mech(
        &[0],
        &[1],
        &[
            Joint::new(JointKind::Spherical, 0, 1, [0.0, 0.0, 0.0], Z),
            Joint::new(JointKind::Cylindrical, 0, 1, [0.0, 0.0, 2.0], Z),
        ],
    );
    let r = analyze(&m);
    assert_eq!(r.gruebler_dof, -1);
    assert_eq!(r.jacobian_dof, 1);
    assert_eq!(r.redundant_constraints, 2);
}

#[test]
fn fixed_joint_gives_zero_dof() {
    let m = mech(
        &[0],
        &[1],
        &[Joint::new(JointKind::Fixed, 0, 1, [1.0, 2.0, 3.0], X)],
    );
    let r = analyze(&m);
    assert_eq!(r.gruebler_dof, 0);
    assert_eq!(r.jacobian_dof, 0);
    assert_eq!(r.redundant_constraints, 0);
    assert!(!r.overconstrained);
    assert!(r.underconstrained_bodies.is_empty());
    assert!(m.free_motions().unwrap().is_empty());
}

#[test]
fn free_body_has_six_dof() {
    let m = mech(&[0], &[7], &[]);
    let r = analyze(&m);
    assert_eq!(r.gruebler_dof, 6);
    assert_eq!(r.jacobian_dof, 6);
    assert_eq!(r.rank, 0);
    assert_eq!(r.underconstrained_bodies, vec![7]);
    assert_eq!(m.free_motions().unwrap().len(), 6);
}

#[test]
fn single_joint_freedoms_match_kind() {
    let kinds = [
        (JointKind::Revolute, 1),
        (JointKind::Prismatic, 1),
        (JointKind::Cylindrical, 2),
        (JointKind::Spherical, 3),
        (JointKind::Planar, 3),
        (JointKind::Fixed, 0),
        (JointKind::Universal, 2),
    ];
    for (kind, f) in kinds {
        assert_eq!(kind.freedoms(), f);
        assert_eq!(kind.constraints(), 6 - f);
        let m = mech(
            &[0],
            &[1],
            &[Joint::new(kind, 0, 1, [0.3, -1.2, 0.7], [1.0, 2.0, -0.5])],
        );
        let r = analyze(&m);
        assert_eq!(r.jacobian_dof, f, "{kind:?}");
        assert_eq!(r.gruebler_dof, f as i64, "{kind:?}");
        assert_eq!(r.redundant_constraints, 0, "{kind:?}");
    }
}

#[test]
fn prismatic_motion_is_pure_translation_along_axis() {
    let m = mech(
        &[0],
        &[1],
        &[Joint::new(
            JointKind::Prismatic,
            0,
            1,
            [5.0, 5.0, 5.0],
            [0.0, 3.0, 4.0],
        )],
    );
    let t = m.free_motions().unwrap()[0][&1];
    assert!(norm(&t[..3]) < 1e-12);
    assert!((t[4] - 0.6).abs() < 1e-12 && (t[5] - 0.8).abs() < 1e-12);
}

#[test]
fn spherical_motions_fix_the_centre() {
    let p = [1.0, -2.0, 0.5];
    let m = mech(&[0], &[1], &[Joint::new(JointKind::Spherical, 0, 1, p, Z)]);
    for fm in m.free_motions().unwrap() {
        let t = fm[&1];
        let w = [t[0], t[1], t[2]];
        // Velocity of the centre: v_origin + ω × p = 0.
        let wxp = cross(w, p);
        let vp = [t[3] + wxp[0], t[4] + wxp[1], t[5] + wxp[2]];
        assert!(norm(&vp) < 1e-9);
    }
}

#[test]
fn universal_rotations_are_perpendicular_to_shaft() {
    let shaft = [0.0, 1.0, 1.0];
    let m = mech(
        &[0],
        &[1],
        &[Joint::new(
            JointKind::Universal,
            0,
            1,
            [0.0, 0.0, 0.0],
            shaft,
        )],
    );
    let motions = m.free_motions().unwrap();
    assert_eq!(motions.len(), 2);
    for fm in motions {
        let t = fm[&1];
        assert!((t[1] + t[2]).abs() < 1e-9, "spin about shaft blocked");
        assert!(norm(&t[3..]) < 1e-9);
    }
}

#[test]
fn planar_joint_allows_in_plane_motion_only() {
    let m = mech(
        &[0],
        &[1],
        &[Joint::new(JointKind::Planar, 0, 1, [0.0, 0.0, 4.0], Z)],
    );
    for fm in m.free_motions().unwrap() {
        let t = fm[&1];
        assert!(t[0].abs() < 1e-9 && t[1].abs() < 1e-9 && t[5].abs() < 1e-9);
    }
}

#[test]
fn serial_two_revolute_arm_has_two_dof() {
    let m = mech(
        &[0],
        &[1, 2],
        &[rev(0, 1, [0.0, 0.0, 0.0], Z), rev(1, 2, [1.0, 0.0, 0.0], X)],
    );
    let r = analyze(&m);
    assert_eq!(r.gruebler_dof, 2);
    assert_eq!(r.jacobian_dof, 2);
    assert_eq!(r.redundant_constraints, 0);
    assert_eq!(r.underconstrained_bodies, vec![1, 2]);
}

#[test]
fn rssr_has_passive_coupler_spin() {
    // R-S-S-R: Grübler 18 - 16 = 2 (output plus coupler spin about the SS
    // line), no redundancy.
    let m = mech(
        &[0],
        &[1, 2, 3],
        &[
            rev(0, 1, [0.0, 0.0, 0.0], Z),
            Joint::new(JointKind::Spherical, 1, 2, [1.0, 0.0, 0.0], Z),
            Joint::new(JointKind::Spherical, 2, 3, [2.0, 2.0, 1.0], Z),
            rev(3, 0, [3.0, 2.0, 0.0], [0.0, 1.0, 1.0]),
        ],
    );
    let r = analyze(&m);
    assert_eq!(r.gruebler_dof, 2);
    assert_eq!(r.jacobian_dof, 2);
    assert_eq!(r.redundant_constraints, 0);
}

// ---------------------------------------------------------------- Bennett

type Mat4 = [[f64; 4]; 4];

/// A joint line: (origin, axis).
type Line = ([f64; 3], [f64; 3]);

fn dh(theta: f64, a: f64, alpha: f64) -> Mat4 {
    let (s, c) = theta.sin_cos();
    let (sa, ca) = alpha.sin_cos();
    [
        [c, -s * ca, s * sa, a * c],
        [s, c * ca, -c * sa, a * s],
        [0.0, sa, ca, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ]
}

fn mul(x: &Mat4, y: &Mat4) -> Mat4 {
    let mut r = [[0.0; 4]; 4];
    for (i, row) in r.iter_mut().enumerate() {
        for (j, cell) in row.iter_mut().enumerate() {
            *cell = (0..4).map(|k| x[i][k] * y[k][j]).sum();
        }
    }
    r
}

/// Joint lines (origin, axis) of a closed Bennett 4R loop, plus the loop
/// closure residual.
fn bennett_lines(alpha: f64, beta: f64, theta1: f64) -> (Vec<Line>, f64) {
    let a = 1.0;
    let b = a * beta.sin() / alpha.sin();
    let ratio = ((beta + alpha) / 2.0).sin() / ((beta - alpha) / 2.0).sin();
    let theta2 = 2.0 * (ratio / (theta1 / 2.0).tan()).atan();
    let tau = std::f64::consts::TAU;
    let links = [
        dh(theta1, a, alpha),
        dh(theta2, b, beta),
        dh(tau - theta1, a, alpha),
        dh(tau - theta2, b, beta),
    ];
    let mut frame: Mat4 = [
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ];
    let mut lines = Vec::new();
    for link in &links {
        lines.push((
            [frame[0][3], frame[1][3], frame[2][3]],
            [frame[0][2], frame[1][2], frame[2][2]],
        ));
        frame = mul(&frame, link);
    }
    let mut residual = 0.0_f64;
    for (i, row) in frame.iter().enumerate() {
        for (j, v) in row.iter().enumerate() {
            let e = if i == j { 1.0 } else { 0.0 };
            residual = residual.max((v - e).abs());
        }
    }
    (lines, residual)
}

fn four_r_loop(lines: &[Line]) -> Mechanism {
    let pairs = [(0, 1), (1, 2), (2, 3), (3, 0)];
    let joints: Vec<Joint> = lines
        .iter()
        .zip(pairs)
        .map(|(&(o, s), (a, b))| rev(a, b, o, s))
        .collect();
    mech(&[0], &[1, 2, 3], &joints)
}

#[test]
fn bennett_linkage_paradox() {
    let (lines, residual) = bennett_lines(0.6, 1.1, 0.9);
    assert!(
        residual < 1e-9,
        "Bennett loop must close, residual {residual}"
    );
    // Skew axes: this is a genuinely spatial loop.
    assert!(norm(&cross(lines[0].1, lines[1].1)) > 0.1);
    let r = analyze(&four_r_loop(&lines));
    assert_eq!(r.gruebler_dof, -2);
    assert_eq!(r.jacobian_dof, 1, "Bennett linkage is mobile");
    assert_eq!(r.redundant_constraints, 3);
    assert_eq!(r.underconstrained_bodies, vec![1, 2, 3]);
}

#[test]
fn generic_spatial_four_r_is_rigid() {
    // Four generic joint lines: the loop is a structure (rank 18), with the
    // two surplus rows redundant.
    let lines = [
        ([0.0, 0.0, 0.0], [0.0, 0.0, 1.0]),
        ([1.0, 0.0, 0.2], [0.0, 0.6, 0.8]),
        ([1.3, 1.1, 0.5], [0.3, 0.1, 0.9]),
        ([0.1, 1.4, -0.3], [0.7, -0.2, 0.4]),
    ];
    let r = analyze(&four_r_loop(&lines));
    assert_eq!(r.gruebler_dof, -2);
    assert_eq!(r.jacobian_dof, 0);
    assert_eq!(r.redundant_constraints, 2);
    assert!(r.underconstrained_bodies.is_empty());
}

// ---------------------------------------------------------- determinism

#[test]
fn results_do_not_depend_on_joint_order_or_direction() {
    let base = four_bar();
    let base_report = base.analyze().unwrap();
    let base_motions = base.free_motions().unwrap();
    let joints = four_bar_joints();
    let orders: [[usize; 4]; 4] = [[3, 2, 1, 0], [1, 3, 0, 2], [2, 0, 3, 1], [0, 2, 1, 3]];
    for (n, order) in orders.iter().enumerate() {
        let mut m = Mechanism::new();
        // Bodies in a different order too.
        for id in [3, 1, 0, 2] {
            m.add_body(Body::new(id, id == 0)).unwrap();
        }
        for &i in order {
            let mut j = joints[i];
            if n % 2 == 0 {
                std::mem::swap(&mut j.a, &mut j.b);
            }
            m.add_joint(j).unwrap();
        }
        assert_eq!(m.analyze().unwrap(), base_report);
        assert_eq!(m.free_motions().unwrap(), base_motions);
        assert_eq!(m.canonical_joints(), base.canonical_joints());
    }
}

#[test]
fn axes_are_normalized_internally() {
    let scaled: Vec<Joint> = four_bar_joints()
        .into_iter()
        .map(|mut j| {
            j.axis = [0.0, 0.0, 250.0];
            j
        })
        .collect();
    let m = mech(&[0], &[1, 2, 3], &scaled);
    assert_eq!(m.analyze().unwrap(), four_bar().analyze().unwrap());
    assert_eq!(
        m.free_motions().unwrap(),
        four_bar().free_motions().unwrap()
    );
    for j in m.canonical_joints() {
        assert_eq!(j.axis, Z);
    }
}

#[test]
fn rank_is_stable_at_millimetre_scale() {
    // Same four-bar in millimetres, far from the world origin.
    let off = [1500.0, -800.0, 300.0];
    let joints: Vec<Joint> = four_bar_joints()
        .into_iter()
        .map(|mut j| {
            for k in 0..3 {
                j.origin[k] = j.origin[k] * 1000.0 + off[k];
            }
            j
        })
        .collect();
    let r = analyze(&mech(&[0], &[1, 2, 3], &joints));
    assert_eq!(r.jacobian_dof, 1);
    assert_eq!(r.redundant_constraints, 3);
}

// ------------------------------------------------- far / huge geometry

const Y: [f64; 3] = [0.0, 1.0, 0.0];

/// Like [`analyze`], but for Jacobians with huge entries: the free-motion
/// residual is checked relative to the largest Jacobian entry (backward
/// error), since an absolute bound is below the rounding of one product.
fn analyze_huge(m: &Mechanism) -> MobilityReport {
    let r = m.analyze().unwrap();
    assert_invariants(&r);
    let jac = m.constraint_jacobian().unwrap();
    let scale = jac
        .rows
        .iter()
        .flatten()
        .fold(0.0_f64, |a, x| a.max(x.abs()));
    assert!(scale.is_finite() && scale > 0.0);
    let motions = m.free_motions().unwrap();
    assert_eq!(motions.len(), r.jacobian_dof);
    let stacked: Vec<Vec<f64>> = motions
        .iter()
        .map(|fm| {
            jac.bodies
                .iter()
                .flat_map(|id| fm[id].iter().copied())
                .collect()
        })
        .collect();
    for v in &stacked {
        assert!(v.iter().all(|x| x.is_finite()));
        // Scale the row entries first so the products cannot overflow.
        let worst = jac
            .rows
            .iter()
            .map(|row| {
                row.iter()
                    .zip(v)
                    .map(|(a, b)| (a / scale) * b)
                    .sum::<f64>()
                    .abs()
            })
            .fold(0.0_f64, f64::max);
        assert!(worst < 1e-12, "relative J v residual {worst}");
    }
    for (i, a) in stacked.iter().enumerate() {
        for (k, b) in stacked.iter().enumerate() {
            let d: f64 = a.iter().zip(b).map(|(x, y)| x * y).sum();
            let expected = if i == k { 1.0 } else { 0.0 };
            assert!((d - expected).abs() < 1e-9, "basis not orthonormal");
        }
    }
    r
}

fn fixed(a: BodyId, b: BodyId, origin: [f64; 3], axis: [f64; 3]) -> Joint {
    Joint::new(JointKind::Fixed, a, b, origin, axis)
}

#[test]
fn fixed_joint_far_from_origin_is_rigid() {
    // World-origin moment arms of 1e11 would push `1e-10 · ‖J‖_F` above the
    // unit force and couple rows and drop them from the rank.
    let m = mech(&[0], &[1], &[fixed(0, 1, [1e11, 0.0, 0.0], Z)]);
    let r = analyze(&m);
    assert_eq!(r.rank, 6);
    assert_eq!(r.jacobian_dof, 0);
    assert_eq!(r.redundant_constraints, 0);
    assert!(!r.overconstrained);
    assert!(r.underconstrained_bodies.is_empty());
}

#[test]
fn four_bar_far_from_origin_keeps_one_dof() {
    let joints: Vec<Joint> = four_bar_joints()
        .into_iter()
        .map(|mut j| {
            j.origin[0] += 1e11;
            j
        })
        .collect();
    let m = mech(&[0], &[1, 2, 3], &joints);
    let r = analyze(&m);
    assert_eq!(r.rank, 17);
    assert_eq!(r.jacobian_dof, 1);
    assert_eq!(r.redundant_constraints, 3);
    assert_eq!(r.underconstrained_bodies, vec![1, 2, 3]);
    // World-origin convention: the crank rotates about z through its
    // ground pivot p, so its world-origin velocity is v_0 = -ω × p.
    let crank = m.free_motions().unwrap()[0][&1];
    let w = [crank[0], crank[1], crank[2]];
    assert!(w[0].abs() < 1e-20 && w[1].abs() < 1e-20 && w[2].abs() > 0.0);
    let wxp = cross(w, joints[0].origin);
    for k in 0..3 {
        assert!((crank[3 + k] + wxp[k]).abs() < 1e-9, "{crank:?}");
    }
}

#[test]
fn jacobian_norm_does_not_overflow_for_huge_finite_entries() {
    let p = 1e155;
    let m = mech(&[0], &[1], &[fixed(0, 1, [p, 0.0, 0.0], Y)]);
    let jac = m.constraint_jacobian().unwrap();
    let n = jac.norm();
    assert!(n.is_finite());
    // Two moment entries of magnitude p dominate: ‖J‖_F ≈ p·√2.
    assert!((n / (p * std::f64::consts::SQRT_2) - 1.0).abs() < 1e-12);
    let r = analyze_huge(&m);
    assert_eq!(r.rank, 6);
    assert_eq!(r.jacobian_dof, 0);
    assert!(!r.overconstrained);
}

#[test]
fn householder_norm_does_not_overflow() {
    // ‖J‖_F ≈ 1.27e154 is finite, but squaring the Householder entry
    // 2 · 9e153 overflows without scaling.
    let m = mech(&[0], &[1], &[fixed(0, 1, [0.0, 9e153, 0.0], Z)]);
    let r = analyze_huge(&m);
    assert_eq!(r.rank, 6);
    assert_eq!(r.jacobian_dof, 0);
    assert!(!r.overconstrained);

    // Centroid at the origin: the huge moment arms stay in the Jacobian.
    let m = mech(
        &[0],
        &[1],
        &[
            fixed(0, 1, [0.0, 9e153, 0.0], Z),
            fixed(0, 1, [0.0, -9e153, 0.0], Z),
        ],
    );
    let r = analyze_huge(&m);
    assert_eq!(r.rank, 6);
    assert_eq!(r.jacobian_dof, 0);
    assert_eq!(r.redundant_constraints, 6);
}

/// The single free motion of body 1 is a rotation about the x axis through
/// the world origin, for a mechanism of size `span`. In world units the
/// unit-normalized twist has `|ω| ~ 1 / span`, so the origin velocity is
/// compared with the motion scale `|ω| · span`, not with 1.
fn assert_rotation_about_x_through_origin(m: &Mechanism, span: f64) {
    let motions = m.free_motions().unwrap();
    assert_eq!(motions.len(), 1);
    let t = motions[0][&1];
    let w = norm(&t[..3]);
    assert!(w > 0.0, "{t:?}");
    assert!(t[1].abs() < 1e-12 * w && t[2].abs() < 1e-12 * w, "{t:?}");
    assert!(norm(&t[3..]) < 1e-12 * w * span, "{t:?}");
}

#[test]
fn coaxial_hinges_spanning_huge_distance_keep_one_dof() {
    // Hinges at ±1e155 on the x axis: the centroid is the origin, so the
    // QR sees moment entries of 1e155 directly.
    let m = mech(
        &[0],
        &[1],
        &[
            rev(0, 1, [1e155, 0.0, 0.0], X),
            rev(0, 1, [-1e155, 0.0, 0.0], X),
        ],
    );
    let r = analyze_huge(&m);
    assert_eq!(r.rank, 5);
    assert_eq!(r.jacobian_dof, 1);
    assert_eq!(r.redundant_constraints, 5);
    assert_rotation_about_x_through_origin(&m, 1e155);
}

#[test]
fn coaxial_hinges_spanning_large_distance_keep_one_dof() {
    // Hinges 1e11 apart: the centroid shift alone leaves moment arms of
    // 5e10, which would still drop the unit couple rows from the rank.
    let m = mech(
        &[0],
        &[1],
        &[rev(0, 1, [0.0; 3], X), rev(0, 1, [1e11, 0.0, 0.0], X)],
    );
    let r = analyze_huge(&m);
    assert_eq!(r.rank, 5);
    assert_eq!(r.jacobian_dof, 1);
    assert_eq!(r.redundant_constraints, 5);
    assert_rotation_about_x_through_origin(&m, 1e11);
}

#[test]
fn origins_whose_offsets_overflow_are_rejected() {
    // Centroid MAX/3: the offset of the -MAX origin overflows.
    let mut m = mech(&[0], &[1], &[]);
    for x in [f64::MAX, f64::MAX, -f64::MAX] {
        m.add_joint(Joint::new(JointKind::Spherical, 0, 1, [x, 0.0, 0.0], X))
            .unwrap();
    }
    assert!(m.constraint_jacobian().is_ok());
    assert_eq!(m.analyze(), Err(MobilityError::NonFiniteJacobian));
    assert_eq!(m.free_motions(), Err(MobilityError::NonFiniteJacobian));
}

#[test]
fn coincident_max_origins_do_not_overflow_the_centroid() {
    // `MAX / 3` rounds up, so summing `o / n` three times overflows; the
    // Jacobian is finite (`p × x = 0`, `p × y`, `p × z` are ±MAX).
    let mut m = mech(&[0], &[1], &[]);
    for _ in 0..3 {
        m.add_joint(Joint::new(
            JointKind::Spherical,
            0,
            1,
            [f64::MAX, 0.0, 0.0],
            X,
        ))
        .unwrap();
    }
    let r = analyze_huge(&m);
    assert_eq!(r.rank, 3);
    assert_eq!(r.jacobian_dof, 3);
    assert_eq!(r.redundant_constraints, 6);
    for fm in m.free_motions().unwrap() {
        assert!(fm[&1].iter().all(|x| x.is_finite()), "{:?}", fm[&1]);
    }
}

/// Origins `0` and `gap` on the x axis, where `gap` is at or below one unit.
const SUB_UNIT_GAPS: [f64; 2] = [0.1 + 0.2 - 0.3, 1e-12];

#[test]
fn near_coincident_prismatic_joints_translate_without_rotation() {
    let s = [1.0, 2.0, 3.0];
    let sn = norm(&s);
    for gap in SUB_UNIT_GAPS {
        assert!(gap > 0.0);
        let m = mech(
            &[0],
            &[1],
            &[
                Joint::new(JointKind::Prismatic, 0, 1, [0.0; 3], s),
                Joint::new(JointKind::Prismatic, 0, 1, [gap, 0.0, 0.0], s),
            ],
        );
        let r = analyze(&m);
        assert_eq!(r.rank, 5, "gap {gap}");
        assert_eq!(r.jacobian_dof, 1, "gap {gap}");
        let t = assert_null_space(&m)[0][&1];
        assert!(norm(&t[..3]) < 1e-12, "gap {gap}: spurious rotation {t:?}");
        for k in 0..3 {
            assert!((t[3 + k].abs() - s[k] / sn).abs() < 1e-12, "{t:?}");
        }
    }
}

#[test]
fn near_coincident_coaxial_hinges_keep_one_dof() {
    for gap in SUB_UNIT_GAPS {
        let m = mech(
            &[0],
            &[1],
            &[rev(0, 1, [0.0; 3], Z), rev(0, 1, [gap, 0.0, 0.0], Z)],
        );
        let r = analyze(&m);
        assert_eq!(r.rank, 5, "gap {gap}");
        assert_eq!(r.jacobian_dof, 1, "gap {gap}");
        assert_eq!(r.redundant_constraints, 5, "gap {gap}");
        let t = assert_null_space(&m)[0][&1];
        assert!((t[2].abs() - 1.0).abs() < 1e-9, "rotation about z: {t:?}");
    }
}

#[test]
fn max_magnitude_origin_with_finite_jacobian_is_analyzed() {
    // `p × d` = (0, 0, -MAX) stays finite for this axis, so the mechanism is
    // valid and must not be reported as rank 0.
    let m = mech(&[0], &[1], &[rev(0, 1, [f64::MAX, f64::MAX, 0.0], X)]);
    let r = analyze_huge(&m);
    assert_eq!(r.rank, 5);
    assert_eq!(r.jacobian_dof, 1);
    assert_eq!(r.redundant_constraints, 0);
    let t = m.free_motions().unwrap()[0][&1];
    assert!(t.iter().all(|x| x.is_finite()), "{t:?}");
    // Rotation about x through (MAX, MAX, 0): ω ∥ x, v_0 = -ω × p ∥ z.
    // The sign convention makes the dominant entry v_z positive, which
    // fixes ω_x negative.
    assert!(t[0] < 0.0 && t[1] == 0.0 && t[2] == 0.0, "{t:?}");
    assert!(
        t[3] == 0.0 && t[4] == 0.0 && (t[5] - 1.0).abs() < 1e-12,
        "{t:?}"
    );
}

fn sph(a: BodyId, b: BodyId, origin: [f64; 3], axis: [f64; 3]) -> Joint {
    Joint::new(JointKind::Spherical, a, b, origin, axis)
}

#[test]
fn spherical_pair_spanning_max_extent_keeps_spin_about_their_line() {
    // Extent `MAX`: `MAX.log2()` rounds up to 1024, so a log2-derived length
    // unit overflows to infinity and zeroes every moment arm.
    let m = mech(
        &[0],
        &[1],
        &[
            sph(0, 1, [f64::MAX, 0.0, 0.0], X),
            sph(0, 1, [-f64::MAX, 0.0, 0.0], X),
        ],
    );
    let r = analyze_huge(&m);
    assert_eq!(r.rank, 5);
    assert_eq!(r.jacobian_dof, 1);
    assert_eq!(r.redundant_constraints, 1);
    assert_rotation_about_x_through_origin(&m, f64::MAX);
}

#[test]
fn parallel_hinges_spanning_max_extent_are_rigid() {
    let m = mech(
        &[0],
        &[1],
        &[
            rev(0, 1, [f64::MAX, f64::MAX, 0.0], X),
            rev(0, 1, [-f64::MAX, -f64::MAX, 0.0], X),
        ],
    );
    let r = analyze_huge(&m);
    assert_eq!(r.rank, 6);
    assert_eq!(r.jacobian_dof, 0);
    assert_eq!(r.redundant_constraints, 4);
    assert!(m.free_motions().unwrap().is_empty());
}

/// Each free-motion vector, stacked over the Jacobian bodies, has unit norm
/// and the vectors are mutually orthogonal.
fn assert_unit_orthonormal(m: &Mechanism, dof: usize) {
    let jac = m.constraint_jacobian().unwrap();
    let motions = m.free_motions().unwrap();
    assert_eq!(motions.len(), dof);
    let stacked: Vec<Vec<f64>> = motions
        .iter()
        .map(|fm| {
            jac.bodies
                .iter()
                .flat_map(|id| fm[id].iter().copied())
                .collect()
        })
        .collect();
    for (i, a) in stacked.iter().enumerate() {
        assert!((norm(a) - 1.0).abs() < 1e-12, "vector {i} norm {}", norm(a));
        for b in &stacked[..i] {
            let d: f64 = a.iter().zip(b).map(|(x, y)| x * y).sum();
            assert!(d.abs() < 1e-12, "vector {i} not orthogonal: {d}");
        }
    }
}

#[test]
fn far_fixed_joint_with_free_body_keeps_unit_basis() {
    // r = 1e200: translation-only vectors have norm ~1e-200 before
    // normalization, and their squares underflow.
    let m = mech(&[0], &[1, 2], &[fixed(0, 1, [1e200, 0.0, 0.0], Z)]);
    let r = analyze_huge(&m);
    assert_eq!(r.rank, 6);
    assert_eq!(r.jacobian_dof, 6);
    assert_eq!(r.underconstrained_bodies, vec![2]);
    assert_unit_orthonormal(&m, 6);
}

#[test]
fn max_planar_joint_with_free_body_keeps_unit_basis() {
    let m = mech(
        &[0],
        &[1, 2],
        &[Joint::new(JointKind::Planar, 0, 1, [f64::MAX, 0.0, 0.0], X)],
    );
    let r = analyze_huge(&m);
    assert_eq!(r.rank, 3);
    assert_eq!(r.jacobian_dof, 9);
    assert_unit_orthonormal(&m, 9);
}

#[test]
fn spherical_joints_at_max_and_origin_keep_unit_basis() {
    let m = mech(
        &[0],
        &[1, 2],
        &[
            sph(0, 1, [f64::MAX, 0.0, 0.0], X),
            sph(0, 2, [0.0, 0.0, 0.0], X),
        ],
    );
    let r = analyze_huge(&m);
    assert_eq!(r.rank, 6);
    assert_eq!(r.jacobian_dof, 6);
    assert_unit_orthonormal(&m, 6);
}

const TILTED: [f64; 3] = [1.0, 1.0, 1.0];

fn planar(a: BodyId, b: BodyId, origin: [f64; 3], axis: [f64; 3]) -> Joint {
    Joint::new(JointKind::Planar, a, b, origin, axis)
}

/// Stacked free-motion vectors of `m`, with [`analyze_huge`]'s relative
/// residual and orthonormality checks plus unit norms and the dof count.
fn world_basis(m: &Mechanism, dof: usize) -> Vec<FreeMotion> {
    let r = analyze_huge(m);
    assert_eq!(r.jacobian_dof, dof);
    assert_unit_orthonormal(m, dof);
    m.free_motions().unwrap()
}

/// Largest `|J v|` over the free motions, in world units. Only meaningful
/// when the world Jacobian has no huge entries.
fn max_abs_residual(m: &Mechanism) -> f64 {
    let jac = m.constraint_jacobian().unwrap();
    let entry = jac
        .rows
        .iter()
        .flatten()
        .fold(0.0_f64, |a, x| a.max(x.abs()));
    assert!(entry <= 1.0, "world Jacobian entry {entry}");
    m.free_motions()
        .unwrap()
        .iter()
        .map(|fm| {
            let v: Vec<f64> = jac
                .bodies
                .iter()
                .flat_map(|id| fm[id].iter().copied())
                .collect();
            jac.apply(&v)
                .unwrap()
                .iter()
                .fold(0.0_f64, |a, x| a.max(x.abs()))
        })
        .fold(0.0_f64, f64::max)
}

#[test]
fn far_tilted_planar_joint_keeps_unit_orthonormal_basis() {
    // HR-G2304-R4: shrinking each vector by |ω| · r before the shift made
    // the two in-plane translations collapse onto the rotation (dot 0.707
    // at 1e17, 1.0 from 1e20) or cancel to all-zero vectors (1e300).
    let s = norm(&TILTED);
    for x in [1e17, 1e20, 1e300, f64::MAX] {
        let m = mech(&[0], &[1], &[planar(0, 1, [x, 0.0, 0.0], TILTED)]);
        let motions = world_basis(&m, 3);
        let mut rotations = 0;
        for fm in &motions {
            let t = fm[&1];
            // Pure translations stay in the plane; the rotation is about
            // the normal.
            let w = norm(&t[..3]);
            if w == 0.0 {
                let normal: f64 = (0..3).map(|k| t[3 + k] * TILTED[k] / s).sum();
                assert!(normal.abs() < 1e-12, "x {x}: {t:?}");
            } else {
                rotations += 1;
                for k in 0..3 {
                    assert!((t[k] / w - TILTED[k] / s).abs() < 1e-12, "x {x}: {t:?}");
                }
            }
        }
        assert_eq!(rotations, 1, "x {x}");
    }
}

#[test]
fn tilted_planar_on_far_fixed_link_keeps_unit_orthonormal_basis() {
    // HR-G2304-R4: at 1e162 a basis vector was all zero, at 1e17 two were
    // collinear. Body 1 is welded to ground, so it never moves.
    for x in [1e17, 1e162] {
        let m = mech(
            &[0],
            &[1, 2],
            &[
                fixed(0, 1, [x, 0.0, 0.0], X),
                planar(1, 2, [x, 0.0, 0.0], TILTED),
            ],
        );
        for fm in world_basis(&m, 3) {
            assert!(norm(&fm[&1]) < 1e-12, "x {x}: {:?}", fm[&1]);
        }
    }
}

#[test]
fn far_tilted_cylindrical_and_spherical_keep_unit_orthonormal_basis() {
    // HR-G2304-R4: max |b_i · b_j| was 1.0 and 0.873.
    let m = mech(
        &[0],
        &[1],
        &[Joint::new(
            JointKind::Cylindrical,
            0,
            1,
            [f64::MAX, 0.0, 0.0],
            TILTED,
        )],
    );
    world_basis(&m, 2);

    let m = mech(
        &[0],
        &[1, 2],
        &[
            fixed(0, 1, [1e100, 0.0, 0.0], X),
            sph(1, 2, [1e100, 0.0, 0.0], TILTED),
        ],
    );
    for fm in world_basis(&m, 3) {
        assert!(norm(&fm[&1]) < 1e-12, "{:?}", fm[&1]);
    }
}

#[test]
fn coplanar_planar_joints_spanning_huge_extent_do_not_translate_off_plane() {
    // HR-G2304-R3/R4: dividing ω' by L ~ 2^1023 magnified the O(ε) QR noise
    // in v_ref into a unit translation along the normal (max |J v| = 1.0).
    for x in [1e10, 1e16, 1e20, f64::MAX] {
        let m = mech(
            &[0],
            &[1],
            &[
                planar(0, 1, [x, 0.0, 0.0], X),
                planar(0, 1, [-x, 0.0, 0.0], X),
            ],
        );
        let motions = world_basis(&m, 3);
        let residual = max_abs_residual(&m);
        assert!(residual < 1e-12, "x {x}: max |J v| {residual}");
        for fm in &motions {
            assert!(fm[&1][3].abs() < 1e-12, "x {x}: {:?}", fm[&1]);
        }
    }
}

#[test]
fn far_planar_joint_with_second_link_keeps_constraints() {
    // HR-G2304-R4: Planar (X) at [1e16, 0, 0] plus a Planar (X) or a
    // Prismatic (Y) at the origin gave max |J v| = 0.556 and 0.665. Both
    // second-joint attachments (to ground and to body 1) are covered.
    for x in [1e12, 1e15, 1e16, f64::MAX] {
        for (a, dof) in [(0, 6), (1, 6)] {
            let m = mech(
                &[0],
                &[1, 2],
                &[
                    planar(0, 1, [x, 0.0, 0.0], X),
                    planar(a, 2, [0.0, 0.0, 0.0], X),
                ],
            );
            world_basis(&m, dof);
            let residual = max_abs_residual(&m);
            assert!(residual < 1e-12, "x {x}, a {a}: max |J v| {residual}");

            let m = mech(
                &[0],
                &[1, 2],
                &[
                    planar(0, 1, [x, 0.0, 0.0], X),
                    Joint::new(JointKind::Prismatic, a, 2, [0.0; 3], Y),
                ],
            );
            world_basis(&m, 4);
            let residual = max_abs_residual(&m);
            assert!(residual < 1e-12, "x {x}, a {a}: max |J v| {residual}");
        }
    }
}

/// Largest row-normalized residual `|row · v| / |row|` over the free motions
/// and every Jacobian row, and the largest `|b_i · b_j - δ_ij|`. The row is
/// scaled by its largest entry first so huge moments cannot overflow.
fn row_residual_and_orthogonality(m: &Mechanism) -> (f64, f64) {
    let jac = m.constraint_jacobian().unwrap();
    let stacked: Vec<Vec<f64>> = m
        .free_motions()
        .unwrap()
        .iter()
        .map(|fm| {
            jac.bodies
                .iter()
                .flat_map(|id| fm[id].iter().copied())
                .collect()
        })
        .collect();
    let mut residual = 0.0_f64;
    for row in &jac.rows {
        let n = norm(row);
        if n == 0.0 {
            continue;
        }
        let top = row.iter().fold(0.0_f64, |a, x| a.max(x.abs()));
        for v in &stacked {
            let r: f64 = row.iter().zip(v).map(|(a, b)| (a / top) * b).sum();
            residual = residual.max(r.abs() * top / n);
        }
    }
    let mut orth = 0.0_f64;
    for (i, a) in stacked.iter().enumerate() {
        for (k, b) in stacked.iter().enumerate() {
            let d: f64 = a.iter().zip(b).map(|(x, y)| x * y).sum();
            orth = orth.max((d - if i == k { 1.0 } else { 0.0 }).abs());
        }
    }
    (residual, orth)
}

/// `t` equals `expected` up to an overall sign (the sign convention picks
/// between tied entries by rounding).
fn assert_twist_up_to_sign(t: [f64; 6], expected: [f64; 6], label: &str) {
    let sign = if t.iter().zip(&expected).map(|(a, b)| a * b).sum::<f64>() < 0.0 {
        -1.0
    } else {
        1.0
    };
    for k in 0..6 {
        assert!((sign * t[k] - expected[k]).abs() < 1e-12, "{label}: {t:?}");
    }
}

#[test]
fn far_planar_with_near_joint_on_same_body_keeps_linear_velocity() {
    // HR-G2304-R5: one global moment scale from the Planar origin at 1e14
    // treated the genuine O(1) linear velocity of the rotation about the
    // near axis as rounding residue (max |J v| = 1.0).
    for near in [
        rev(0, 1, [0.0, 1.0, 0.0], X),
        sph(0, 1, [0.0, 1.0, 0.0], X),
        Joint::new(JointKind::Cylindrical, 0, 1, [0.0, 1.0, 0.0], X),
    ] {
        let m = mech(&[0], &[1], &[planar(0, 1, [1e14, 0.0, 0.0], X), near]);
        let motions = world_basis(&m, 1);
        let residual = max_abs_residual(&m);
        assert!(residual < 1e-12, "{:?}: max |J v| {residual}", near.kind);
        // Rotation about x through (0, 1, 0): v_0 = -x × (0, 1, 0) = -z.
        let t = motions[0][&1];
        let s = 0.5_f64.sqrt();
        let expected = [-s, 0.0, 0.0, 0.0, 0.0, s];
        assert_twist_up_to_sign(t, expected, &format!("{:?}", near.kind));
    }
}

#[test]
fn far_planar_with_near_joint_on_second_body_keeps_linear_velocity() {
    // HR-G2304-R5: max |J v| was 1.0 (Revolute) and 0.98 (Spherical).
    for (near, dof) in [
        (rev(1, 2, [1.0, 0.0, 0.0], Z), 4),
        (sph(1, 2, [1.0, 0.0, 0.0], Z), 6),
    ] {
        let m = mech(&[0], &[1, 2], &[planar(0, 1, [1e14, 0.0, 0.0], X), near]);
        world_basis(&m, dof);
        let residual = max_abs_residual(&m);
        assert!(residual < 1e-12, "{:?}: max |J v| {residual}", near.kind);
    }
}

#[test]
fn far_fixed_link_does_not_rescale_disconnected_hinge() {
    // HR-G2304-R5: body 2 rotated about the world origin instead of its
    // hinge at (1, 0, 0) (row-normalized residual 1.0 from 1e13).
    for x in [1e13, 1e14, 1e200] {
        let m = mech(
            &[0],
            &[1, 2],
            &[fixed(0, 1, [x, 0.0, 0.0], X), rev(0, 2, [1.0, 0.0, 0.0], Z)],
        );
        let motions = world_basis(&m, 1);
        let (residual, orth) = row_residual_and_orthogonality(&m);
        assert!(residual < 1e-12 && orth < 1e-12, "x {x}: {residual} {orth}");
        // Rotation about z through (1, 0, 0): v_0 = -z × (1, 0, 0) = -y.
        let s = 0.5_f64.sqrt();
        let expected = [0.0, 0.0, s, 0.0, -s, 0.0];
        assert_twist_up_to_sign(motions[0][&2], expected, &format!("x {x}"));
        assert_eq!(motions[0][&1], [0.0; 6], "x {x}");
    }
}

/// Far joint origin `sc · (-0.2, 0.9, 0.7)` used by the HR-G2304-R5
/// mixed-scale repros.
fn far_origin(sc: f64) -> [f64; 3] {
    [-0.2 * sc, 0.9 * sc, 0.7 * sc]
}

const MIXED_SCALES: [f64; 4] = [1e9, 1e12, 1e13, 1e14];

fn assert_mixed_scale_basis(m: &Mechanism, dof: usize, label: &str) {
    assert_eq!(analyze_huge(m).jacobian_dof, dof, "{label}");
    let (residual, orth) = row_residual_and_orthogonality(m);
    assert!(residual < 1e-12, "{label}: row-normalized |J v| {residual}");
    assert!(orth < 1e-12, "{label}: orthonormality error {orth}");
}

#[test]
fn far_and_near_disconnected_links_keep_orthonormal_basis() {
    // HR-G2304-R5: one global σ made the near link's linear parts
    // O(ε)-accurate only relative to the far link (max_orth up to 1.5e-4,
    // row-normalized |J v| up to 1.17).
    for sc in MIXED_SCALES {
        let m = mech(
            &[0],
            &[1, 2, 3],
            &[
                sph(1, 2, far_origin(sc), X),
                rev(0, 3, [0.6, -1.0, 0.2], [-0.6, -0.6, 0.7]),
            ],
        );
        assert_mixed_scale_basis(&m, 10, &format!("Spherical + Revolute, sc {sc}"));

        let m = mech(
            &[0],
            &[1, 2, 3],
            &[
                Joint::new(
                    JointKind::Universal,
                    1,
                    2,
                    far_origin(sc),
                    [0.2587, 0.4131, -0.3131],
                ),
                Joint::new(
                    JointKind::Cylindrical,
                    0,
                    3,
                    [0.5966, -0.9991, -0.0145],
                    [-0.5981, -0.6173, 0.7398],
                ),
            ],
        );
        assert_mixed_scale_basis(&m, 10, &format!("Universal + Cylindrical, sc {sc}"));
    }
}

#[test]
fn near_hinge_carrying_far_spherical_keeps_orthonormal_basis() {
    // HR-G2304-R5: O(ε) leakage of the far rows into the hinge rotation was
    // magnified by σ (row-normalized |J v| 1.2e-7 at 1e10, 9.9e-5 at 1e12,
    // 0.83 from 1e13).
    for sc in [1e9, 1e10, 1e12, 1e13, 1e14] {
        let m = mech(
            &[0],
            &[1, 2],
            &[
                rev(0, 1, [0.6, -1.0, 0.2], [-0.6, -0.6, 0.7]),
                sph(1, 2, far_origin(sc), X),
            ],
        );
        assert_mixed_scale_basis(&m, 4, &format!("Revolute + Spherical, sc {sc}"));
    }
}

#[test]
fn multiple_grounded_bodies_merge_into_ground() {
    // A revolute between two grounded bodies only adds redundant rows; the
    // free link hinged to one of them still has 1 DOF.
    let m = mech(
        &[0, 10],
        &[1],
        &[
            rev(0, 10, [0.0, 0.0, 0.0], Z),
            rev(10, 1, [1.0, 0.0, 0.0], X),
        ],
    );
    let r = analyze(&m);
    assert_eq!(r.coordinates, 6);
    assert_eq!(r.constraint_rows, 10);
    assert_eq!(r.gruebler_dof, -4);
    assert_eq!(r.jacobian_dof, 1);
    assert_eq!(r.redundant_constraints, 5);
}

#[test]
fn ground_only_mechanism_is_immobile() {
    let r = analyze(&mech(&[0], &[], &[]));
    assert_eq!(r.gruebler_dof, 0);
    assert_eq!(r.jacobian_dof, 0);
    assert_eq!(r.coordinates, 0);
    assert!(r.underconstrained_bodies.is_empty());
}

#[test]
fn only_disconnected_bodies_are_underconstrained() {
    let m = mech(
        &[0],
        &[1, 2, 5],
        &[
            Joint::new(JointKind::Fixed, 0, 1, [0.0; 3], Z),
            Joint::new(JointKind::Fixed, 1, 2, [1.0, 0.0, 0.0], Z),
        ],
    );
    let r = analyze(&m);
    assert_eq!(r.jacobian_dof, 6);
    assert_eq!(r.underconstrained_bodies, vec![5]);
}

// --------------------------------------------------------------- invalid

#[test]
fn rejects_zero_and_non_finite_axes() {
    let mut m = mech(&[0], &[1], &[]);
    for axis in [
        [0.0, 0.0, 0.0],
        [1e-15, 0.0, 0.0],
        [f64::NAN, 0.0, 1.0],
        [0.0, f64::INFINITY, 0.0],
    ] {
        assert_eq!(
            m.add_joint(rev(0, 1, [0.0; 3], axis)),
            Err(MobilityError::InvalidAxis)
        );
    }
    // Huge but finite axes are fine.
    m.add_joint(rev(0, 1, [0.0; 3], [f64::MAX, f64::MAX, 0.0]))
        .unwrap();
    assert_eq!(m.analyze().unwrap().jacobian_dof, 1);
}

#[test]
fn rejects_non_finite_origin() {
    let mut m = mech(&[0], &[1], &[]);
    assert_eq!(
        m.add_joint(rev(0, 1, [f64::NAN, 0.0, 0.0], Z)),
        Err(MobilityError::InvalidOrigin)
    );
    assert_eq!(
        m.add_joint(rev(0, 1, [0.0, f64::NEG_INFINITY, 0.0], Z)),
        Err(MobilityError::InvalidOrigin)
    );
}

#[test]
fn rejects_overflowing_geometry() {
    let mut m = mech(&[0], &[1], &[]);
    m.add_joint(rev(0, 1, [f64::MAX, f64::MAX, 0.0], [1.0, -1.0, 0.0]))
        .unwrap();
    assert_eq!(m.analyze(), Err(MobilityError::NonFiniteJacobian));
    assert_eq!(m.free_motions(), Err(MobilityError::NonFiniteJacobian));
}

#[test]
fn rejects_self_joint_and_unknown_bodies() {
    let mut m = mech(&[0], &[1], &[]);
    assert_eq!(
        m.add_joint(rev(1, 1, [0.0; 3], Z)),
        Err(MobilityError::SelfJoint(1))
    );
    assert_eq!(
        m.add_joint(rev(0, 9, [0.0; 3], Z)),
        Err(MobilityError::UnknownBody(9))
    );
    assert_eq!(
        m.add_joint(rev(8, 0, [0.0; 3], Z)),
        Err(MobilityError::UnknownBody(8))
    );
    // Failed adds leave the mechanism untouched.
    assert!(m.canonical_joints().is_empty());
    assert_eq!(m.analyze().unwrap().jacobian_dof, 6);
}

#[test]
fn rejects_duplicate_body() {
    let mut m = Mechanism::new();
    m.add_body(Body::new(4, true)).unwrap();
    assert_eq!(
        m.add_body(Body::new(4, false)),
        Err(MobilityError::DuplicateBody(4))
    );
    assert_eq!(m.bodies().count(), 1);
}

#[test]
fn rejects_empty_mechanism() {
    let m = Mechanism::new();
    assert_eq!(m.analyze(), Err(MobilityError::EmptyMechanism));
    assert_eq!(m.free_motions(), Err(MobilityError::EmptyMechanism));
}

#[test]
fn rejects_mechanism_without_ground() {
    let mut m = Mechanism::new();
    m.add_body(Body::new(1, false)).unwrap();
    m.add_body(Body::new(2, false)).unwrap();
    m.add_joint(rev(1, 2, [0.0; 3], Z)).unwrap();
    assert_eq!(m.analyze(), Err(MobilityError::NoGroundedBody));
    assert_eq!(
        m.constraint_jacobian().map(|_| ()),
        Err(MobilityError::NoGroundedBody)
    );
}

#[test]
fn errors_have_messages() {
    let errs = [
        MobilityError::EmptyMechanism,
        MobilityError::NoGroundedBody,
        MobilityError::DuplicateBody(1),
        MobilityError::UnknownBody(2),
        MobilityError::SelfJoint(3),
        MobilityError::InvalidAxis,
        MobilityError::InvalidOrigin,
        MobilityError::NonFiniteJacobian,
    ];
    for e in errs {
        let boxed: Box<dyn std::error::Error> = Box::new(e.clone());
        assert!(!boxed.to_string().is_empty());
    }
}
