use std::collections::BTreeMap;
use std::f64::consts::{FRAC_PI_4, FRAC_PI_6, PI};

use assemblies_drawings::{
    AsmError, Assembly, CoincidentAlignment, Dimension2D, DistanceMode, EdgeVisibility, LocalDatum,
    Mat3, Mate, MateId, MateKind, PartId, PartShape, RigidPart, Se3, SolverOptions, Vec3,
    ViewKind, evaluate_mate_residuals, export_dxf_r12, generate_orthographic_drawing,
    parse_dxf_r12, solve_assembly, verify_dxf_round_trip,
};

fn grounded_box(id: u64, min: Vec3, max: Vec3) -> RigidPart {
    RigidPart {
        id: PartId(id),
        name: format!("Ground{id}"),
        grounded: true,
        initial_pose: Se3::identity(),
        shape: PartShape::Box { min, max },
    }
}

fn moving_box(id: u64, pose: Se3, min: Vec3, max: Vec3) -> RigidPart {
    RigidPart {
        id: PartId(id),
        name: format!("Box{id}"),
        grounded: false,
        initial_pose: pose,
        shape: PartShape::Box { min, max },
    }
}

fn moving_cyl(id: u64, pose: Se3, origin: Vec3, axis: Vec3, radius: f64, length: f64) -> RigidPart {
    RigidPart {
        id: PartId(id),
        name: format!("Cyl{id}"),
        grounded: false,
        initial_pose: pose,
        shape: PartShape::Cylinder {
            origin,
            axis,
            radius,
            length,
        },
    }
}

// --- Independent first-principles SE(3) reference evaluator ---
fn ref_dot(a: Vec3, b: Vec3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn ref_cross(a: Vec3, b: Vec3) -> Vec3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn ref_sub(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn ref_add(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn ref_scale(a: Vec3, s: f64) -> Vec3 {
    [a[0] * s, a[1] * s, a[2] * s]
}

fn ref_norm(a: Vec3) -> f64 {
    ref_dot(a, a).sqrt()
}

fn ref_normalize(a: Vec3) -> Vec3 {
    let n = ref_norm(a);
    [a[0] / n, a[1] / n, a[2] / n]
}

fn ref_rot_vec(r: &Mat3, v: Vec3) -> Vec3 {
    [
        r[0][0] * v[0] + r[0][1] * v[1] + r[0][2] * v[2],
        r[1][0] * v[0] + r[1][1] * v[1] + r[1][2] * v[2],
        r[2][0] * v[0] + r[2][1] * v[1] + r[2][2] * v[2],
    ]
}

fn ref_transform_point(pose: &Se3, p: Vec3) -> Vec3 {
    ref_add(ref_rot_vec(&pose.rotation, p), pose.translation)
}

fn ref_datum_world(pose: &Se3, datum: &LocalDatum, use_ref_basis: bool) -> (Vec3, Vec3, Vec3, Vec3) {
    let p = ref_transform_point(pose, datum.point);
    let n_l = ref_normalize(datum.axis);
    let u_l = if use_ref_basis {
        if let Some(r_l) = datum.ref_dir {
            let r_u = ref_normalize(r_l);
            ref_normalize(ref_sub(r_u, ref_scale(n_l, ref_dot(n_l, r_u))))
        } else {
            let e = if n_l[0].abs() < 0.9 {
                [1.0, 0.0, 0.0]
            } else {
                [0.0, 1.0, 0.0]
            };
            ref_normalize(ref_cross(n_l, e))
        }
    } else {
        let e = if n_l[0].abs() < 0.9 {
            [1.0, 0.0, 0.0]
        } else {
            [0.0, 1.0, 0.0]
        };
        ref_normalize(ref_cross(n_l, e))
    };
    let n = ref_normalize(ref_rot_vec(&pose.rotation, n_l));
    let u = ref_normalize(ref_rot_vec(&pose.rotation, u_l));
    let v = ref_normalize(ref_cross(n, u));
    (p, n, u, v)
}

fn reference_mate_residuals(asm: &Assembly, poses: &BTreeMap<PartId, Se3>) -> Vec<f64> {
    let mut out = Vec::new();
    for mate in &asm.mates {
        let pa = &poses[&mate.part_a];
        let pb = &poses[&mate.part_b];
        match &mate.kind {
            MateKind::Coincident {
                datum_a,
                datum_b,
                alignment: _,
            } => {
                let (p_a, n_a, u_a, v_a) = ref_datum_world(pa, datum_a, false);
                let (p_b, n_b, _, _) = ref_datum_world(pb, datum_b, false);
                let dp = ref_sub(p_b, p_a);
                out.push(ref_dot(dp, n_a));
                out.push(ref_dot(n_b, u_a));
                out.push(ref_dot(n_b, v_a));
            }
            MateKind::Concentric { datum_a, datum_b } => {
                let (p_a, _, u_a, v_a) = ref_datum_world(pa, datum_a, false);
                let (p_b, n_b, _, _) = ref_datum_world(pb, datum_b, false);
                let dp = ref_sub(p_b, p_a);
                out.push(ref_dot(dp, u_a));
                out.push(ref_dot(dp, v_a));
                out.push(ref_dot(n_b, u_a));
                out.push(ref_dot(n_b, v_a));
            }
            MateKind::Distance {
                datum_a,
                datum_b,
                distance_mm,
                mode,
            } => {
                let (p_a, n_a, u_a, v_a) = ref_datum_world(pa, datum_a, false);
                let (p_b, n_b, _, _) = ref_datum_world(pb, datum_b, false);
                let dp = ref_sub(p_b, p_a);
                match mode {
                    DistanceMode::PointToPoint => {
                        out.push(ref_norm(dp) - *distance_mm);
                    }
                    DistanceMode::PlaneOffset => {
                        out.push(ref_dot(dp, n_a) - *distance_mm);
                        out.push(ref_dot(n_b, u_a));
                        out.push(ref_dot(n_b, v_a));
                    }
                }
            }
            MateKind::Revolute {
                datum_a,
                datum_b,
                angle_rad,
            } => {
                let (p_a, n_a, u_a, v_a) = ref_datum_world(pa, datum_a, false);
                let (p_b, n_b, _, _) = ref_datum_world(pb, datum_b, false);
                let dp = ref_sub(p_b, p_a);
                out.push(dp[0]);
                out.push(dp[1]);
                out.push(dp[2]);
                out.push(ref_dot(n_b, u_a));
                out.push(ref_dot(n_b, v_a));
                if let Some(theta) = angle_rad {
                    let ra = ref_normalize(ref_rot_vec(&pa.rotation, datum_a.ref_dir.unwrap()));
                    let rb = ref_normalize(ref_rot_vec(&pb.rotation, datum_b.ref_dir.unwrap()));
                    let c = theta.cos();
                    let s = theta.sin();
                    let target = ref_normalize(ref_add(
                        ref_add(ref_scale(ra, c), ref_scale(ref_cross(n_a, ra), s)),
                        ref_scale(n_a, (1.0 - c) * ref_dot(n_a, ra)),
                    ));
                    let perp = ref_normalize(ref_cross(n_a, target));
                    out.push(ref_dot(rb, perp));
                }
            }
            MateKind::Slider {
                datum_a,
                datum_b,
                offset_mm,
            } => {
                let use_refs = datum_a.ref_dir.is_some() && datum_b.ref_dir.is_some();
                let (p_a, n_a, u_a, v_a) = ref_datum_world(pa, datum_a, use_refs);
                let (p_b, _, u_b, v_b) = ref_datum_world(pb, datum_b, use_refs);
                let dp = ref_sub(p_b, p_a);
                out.push(ref_dot(dp, u_a));
                out.push(ref_dot(dp, v_a));
                out.push(ref_dot(u_b, v_a));
                out.push(ref_dot(u_b, n_a));
                out.push(ref_dot(v_b, n_a));
                if let Some(s) = offset_mm {
                    out.push(ref_dot(dp, n_a) - *s);
                }
            }
        }
    }
    out
}

fn assert_se3_valid_and_orthonormal(pose: &Se3, label: &str) {
    pose.validate().unwrap_or_else(|e| panic!("{label}: {e}"));
    let r = pose.rotation;
    for i in 0..3 {
        for j in 0..3 {
            let dot = r[0][i] * r[0][j] + r[1][i] * r[1][j] + r[2][i] * r[2][j];
            let target = if i == j { 1.0 } else { 0.0 };
            assert!(
                (dot - target).abs() < 1e-12,
                "{label}: (R^T R)[{i}][{j}] = {dot} != {target}"
            );
        }
    }
    let det = r[0][0] * (r[1][1] * r[2][2] - r[1][2] * r[2][1])
        - r[0][1] * (r[1][0] * r[2][2] - r[1][2] * r[2][0])
        + r[0][2] * (r[1][0] * r[2][1] - r[1][1] * r[2][0]);
    assert!((det - 1.0).abs() < 1e-12, "{label}: det = {det}");
}

#[test]
fn stress_10_part_multi_chain_175_deg_perturbations_and_reference_diff() {
    // 10-part dual-chain assembly:
    // Ground(1) -> Chain A: Part 2 (Slider) -> Part 3 (Revolute(PI)) -> Part 4 (Concentric+2xDist) -> Part 5 (Coincident Opposed+3xDist)
    //           -> Chain B: Part 6 (PlaneOffset+3xDist) -> Part 7 (Revolute(-PI)) -> Part 8 (Slider) -> Part 9 (Revolute(PI/6)) -> Part 10 (Slider)
    // First verify the exact same assembly solves cleanly from nominal poses,
    // then stress from ~175 deg near-anti-aligned rotational perturbations on every moving part.
    let deg175 = 175.0_f64.to_radians();
    let build_asm = |perturbed: bool| {
        let mut asm = Assembly::new();
        asm.add_part(grounded_box(1, [0.0, 0.0, 0.0], [220.0, 140.0, 20.0]))
            .unwrap();

        let perturbs = [
            ([1.0, 0.1, 0.05], deg175, [35.0, 20.0, 20.0]),
            ([0.1, 1.0, -0.05], deg175, [65.0, 40.0, 32.0]),
            ([0.05, -0.1, 1.0], deg175, [45.0, 30.0, 44.0]),
            ([1.0, -0.2, 0.1], deg175, [40.0, 25.0, 68.0]),
            ([0.2, 1.0, 0.1], deg175, [30.0, 95.0, 38.0]),
            ([-0.1, 0.2, 1.0], deg175, [75.0, 100.0, 52.0]),
            ([1.0, 0.15, -0.15], deg175, [115.0, 90.0, 62.0]),
            ([-0.15, 1.0, 0.1], deg175, [140.0, 85.0, 75.0]),
            ([0.1, -0.15, 1.0], deg175, [165.0, 80.0, 82.0]),
        ];

        for (idx, (axis, ang, tr)) in perturbs.iter().enumerate() {
            let pid = (idx + 2) as u64;
            let pose = if perturbed {
                Se3::from_axis_angle(*axis, *ang, *tr).unwrap()
            } else {
                Se3::from_translation(*tr)
            };
            if pid == 4 || pid == 7 {
                asm.add_part(moving_cyl(pid, pose, [0.0, 0.0, 0.0], [0.0, 0.0, 1.0], 7.0, 24.0))
                    .unwrap();
            } else {
                asm.add_part(moving_box(pid, pose, [0.0, 0.0, 0.0], [30.0, 20.0, 12.0]))
                    .unwrap();
            }
        }

        let mut mid = 1_u64;
        let mut push = |a: u64, b: u64, kind: MateKind| {
            asm.add_mate(Mate {
                id: MateId(mid),
                part_a: PartId(a),
                part_b: PartId(b),
                kind,
            })
            .unwrap();
            mid += 1;
        };

        // 1 -> 2: Slider with explicit refs (6 eqs)
        push(
            1,
            2,
            MateKind::Slider {
                datum_a: LocalDatum::with_ref([10.0, 20.0, 20.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0])
                    .unwrap(),
                datum_b: LocalDatum::with_ref([0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0])
                    .unwrap(),
                offset_mm: Some(25.0),
            },
        );
        // 2 -> 3: Revolute(Some(PI)) branch cut (6 eqs)
        push(
            2,
            3,
            MateKind::Revolute {
                datum_a: LocalDatum::with_ref([25.0, 10.0, 12.0], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0])
                    .unwrap(),
                datum_b: LocalDatum::with_ref([5.0, 10.0, 0.0], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0])
                    .unwrap(),
                angle_rad: Some(PI),
            },
        );
        // 3 -> 4: Concentric + 2x Distance(PointToPoint) (6 eqs)
        push(
            3,
            4,
            MateKind::Concentric {
                datum_a: LocalDatum::new([20.0, 10.0, 12.0], [0.0, 0.0, 1.0]).unwrap(),
                datum_b: LocalDatum::new([0.0, 0.0, 0.0], [0.0, 0.0, 1.0]).unwrap(),
            },
        );
        push(
            3,
            4,
            MateKind::Distance {
                datum_a: LocalDatum::new([20.0, 10.0, 2.0], [0.0, 0.0, 1.0]).unwrap(),
                datum_b: LocalDatum::new([0.0, 0.0, 0.0], [0.0, 0.0, 1.0]).unwrap(),
                distance_mm: 10.0,
                mode: DistanceMode::PointToPoint,
            },
        );
        push(
            3,
            4,
            MateKind::Distance {
                datum_a: LocalDatum::new([20.0, 0.0, 12.0], [0.0, 1.0, 0.0]).unwrap(),
                datum_b: LocalDatum::new([10.0, 0.0, 0.0], [1.0, 0.0, 0.0]).unwrap(),
                distance_mm: 10.0 * std::f64::consts::SQRT_2,
                mode: DistanceMode::PointToPoint,
            },
        );
        // 4 -> 5: Coincident(Opposed) + 3x Distance(PointToPoint) (6 eqs)
        push(
            4,
            5,
            MateKind::Coincident {
                datum_a: LocalDatum::new([0.0, 0.0, 24.0], [0.0, 0.0, 1.0]).unwrap(),
                datum_b: LocalDatum::new([5.0, 5.0, 0.0], [0.0, 0.0, -1.0]).unwrap(),
                alignment: CoincidentAlignment::Opposed,
            },
        );
        push(
            4,
            5,
            MateKind::Distance {
                datum_a: LocalDatum::new([-10.0, 0.0, 24.0], [1.0, 0.0, 0.0]).unwrap(),
                datum_b: LocalDatum::new([5.0, 5.0, 0.0], [1.0, 0.0, 0.0]).unwrap(),
                distance_mm: 10.0,
                mode: DistanceMode::PointToPoint,
            },
        );
        push(
            4,
            5,
            MateKind::Distance {
                datum_a: LocalDatum::new([0.0, -10.0, 24.0], [0.0, 1.0, 0.0]).unwrap(),
                datum_b: LocalDatum::new([5.0, 5.0, 0.0], [0.0, 1.0, 0.0]).unwrap(),
                distance_mm: 10.0,
                mode: DistanceMode::PointToPoint,
            },
        );
        push(
            4,
            5,
            MateKind::Distance {
                datum_a: LocalDatum::new([10.0, -10.0, 24.0], [0.0, 1.0, 0.0]).unwrap(),
                datum_b: LocalDatum::new([15.0, 5.0, 0.0], [0.0, 1.0, 0.0]).unwrap(),
                distance_mm: 10.0,
                mode: DistanceMode::PointToPoint,
            },
        );

        // Chain B: 1 -> 6 via PlaneOffset + 3x Distance(PointToPoint) (6 eqs)
        push(
            1,
            6,
            MateKind::Distance {
                datum_a: LocalDatum::new([30.0, 90.0, 20.0], [0.0, 0.0, 1.0]).unwrap(),
                datum_b: LocalDatum::new([0.0, 0.0, 0.0], [0.0, 0.0, 1.0]).unwrap(),
                distance_mm: 8.0,
                mode: DistanceMode::PlaneOffset,
            },
        );
        push(
            1,
            6,
            MateKind::Distance {
                datum_a: LocalDatum::new([20.0, 90.0, 28.0], [1.0, 0.0, 0.0]).unwrap(),
                datum_b: LocalDatum::new([0.0, 0.0, 0.0], [1.0, 0.0, 0.0]).unwrap(),
                distance_mm: 10.0,
                mode: DistanceMode::PointToPoint,
            },
        );
        push(
            1,
            6,
            MateKind::Distance {
                datum_a: LocalDatum::new([30.0, 80.0, 28.0], [0.0, 1.0, 0.0]).unwrap(),
                datum_b: LocalDatum::new([0.0, 0.0, 0.0], [0.0, 1.0, 0.0]).unwrap(),
                distance_mm: 10.0,
                mode: DistanceMode::PointToPoint,
            },
        );
        push(
            1,
            6,
            MateKind::Distance {
                datum_a: LocalDatum::new([50.0, 80.0, 28.0], [0.0, 1.0, 0.0]).unwrap(),
                datum_b: LocalDatum::new([20.0, 0.0, 0.0], [0.0, 1.0, 0.0]).unwrap(),
                distance_mm: 10.0,
                mode: DistanceMode::PointToPoint,
            },
        );
        // 6 -> 7: Revolute(Some(-PI)) branch cut (6 eqs)
        push(
            6,
            7,
            MateKind::Revolute {
                datum_a: LocalDatum::with_ref([25.0, 10.0, 12.0], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0])
                    .unwrap(),
                datum_b: LocalDatum::with_ref([0.0, 0.0, 0.0], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0])
                    .unwrap(),
                angle_rad: Some(-PI),
            },
        );
        // 7 -> 8: Slider canonical basis (no ref_dir) (6 eqs)
        push(
            7,
            8,
            MateKind::Slider {
                datum_a: LocalDatum::new([0.0, 0.0, 24.0], [1.0, 0.0, 0.0]).unwrap(),
                datum_b: LocalDatum::new([0.0, 10.0, 0.0], [1.0, 0.0, 0.0]).unwrap(),
                offset_mm: Some(15.0),
            },
        );
        // 8 -> 9: Revolute(Some(FRAC_PI_6)) (6 eqs)
        push(
            8,
            9,
            MateKind::Revolute {
                datum_a: LocalDatum::with_ref([20.0, 10.0, 12.0], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0])
                    .unwrap(),
                datum_b: LocalDatum::with_ref([0.0, 10.0, 0.0], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0])
                    .unwrap(),
                angle_rad: Some(FRAC_PI_6),
            },
        );
        // 9 -> 10: Slider(None) + Distance(PointToPoint) (6 eqs)
        push(
            9,
            10,
            MateKind::Slider {
                datum_a: LocalDatum::with_ref([10.0, 10.0, 12.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0])
                    .unwrap(),
                datum_b: LocalDatum::with_ref([0.0, 10.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0])
                    .unwrap(),
                offset_mm: None,
            },
        );
        push(
            9,
            10,
            MateKind::Distance {
                datum_a: LocalDatum::new([10.0, 10.0, 12.0], [1.0, 0.0, 0.0]).unwrap(),
                datum_b: LocalDatum::new([0.0, 10.0, 0.0], [1.0, 0.0, 0.0]).unwrap(),
                distance_mm: 18.0,
                mode: DistanceMode::PointToPoint,
            },
        );
        asm
    };

    let nominal = build_asm(false);
    let solved_nominal = solve_assembly(&nominal, &SolverOptions::default())
        .expect("nominal 10-part multi-chain assembly must solve");
    assert!(solved_nominal.residual_inf <= 1e-6);

    let asm = build_asm(true);
    let solved = solve_assembly(&asm, &SolverOptions::default())
        .expect("10-part multi-chain assembly from 175-deg perturbations must solve");
    assert_eq!(solved.moving_dof_count, 54);
    assert_eq!(solved.equation_count, 54);
    assert!(
        solved.residual_inf <= 1e-6,
        "residual_inf {} > 1e-6",
        solved.residual_inf
    );

    for (pid, pose) in &solved.poses {
        assert_se3_valid_and_orthonormal(pose, &format!("PartId({})", pid.0));
    }

    // Independent first-principles reference-differential check
    let crate_res = evaluate_mate_residuals(&asm, &solved.poses).unwrap();
    let ref_res = reference_mate_residuals(&asm, &solved.poses);
    assert_eq!(crate_res.len(), 54);
    assert_eq!(ref_res.len(), 54);
    for (i, (c, r)) in crate_res.iter().zip(ref_res.iter()).enumerate() {
        assert!(
            (c - r).abs() <= 1e-12,
            "residual[{i}] differential mismatch: crate={c}, ref={r}"
        );
        assert!(r.abs() <= 1e-6, "ref residual[{i}] = {r} > 1e-6");
    }

    // Verify Revolute PI and -PI targets have positive anti-flip alignment
    let p2_x = solved.poses[&PartId(2)].transform_dir([1.0, 0.0, 0.0]);
    let p3_x = solved.poses[&PartId(3)].transform_dir([1.0, 0.0, 0.0]);
    assert!(
        ref_dot(p2_x, p3_x) < -0.999,
        "Revolute(PI) must rotate ref_dir by 180 deg"
    );

    let p6_x = solved.poses[&PartId(6)].transform_dir([1.0, 0.0, 0.0]);
    let p7_x = solved.poses[&PartId(7)].transform_dir([1.0, 0.0, 0.0]);
    assert!(
        ref_dot(p6_x, p7_x) < -0.999,
        "Revolute(-PI) must rotate ref_dir by -180 deg"
    );
}

#[test]
fn revolute_pi_and_neg_pi_branch_cut_from_near_175_deg_tilt_and_spin() {
    for target_angle in [PI, -PI] {
        // Start with 175 deg tilt around X AND 175 deg spin around Z
        let tilt = Se3::from_axis_angle([1.0, 0.2, 0.0], 175.0_f64.to_radians(), [12.0, 18.0, 9.0])
            .unwrap();
        let spin = Se3::from_axis_angle([0.0, 0.0, 1.0], 175.0_f64.to_radians(), [0.0, 0.0, 0.0])
            .unwrap();
        let start = tilt.compose(&spin);

        let mut asm = Assembly::new();
        asm.add_part(grounded_box(1, [0.0, 0.0, 0.0], [40.0, 40.0, 10.0]))
            .unwrap();
        asm.add_part(moving_box(2, start, [0.0, 0.0, 0.0], [15.0, 15.0, 10.0]))
            .unwrap();
        asm.add_mate(Mate {
            id: MateId(1),
            part_a: PartId(1),
            part_b: PartId(2),
            kind: MateKind::Revolute {
                datum_a: LocalDatum::with_ref(
                    [20.0, 20.0, 10.0],
                    [0.0, 0.0, 1.0],
                    [1.0, 0.0, 0.0],
                )
                .unwrap(),
                datum_b: LocalDatum::with_ref(
                    [0.0, 0.0, 0.0],
                    [0.0, 0.0, 1.0],
                    [1.0, 0.0, 0.0],
                )
                .unwrap(),
                angle_rad: Some(target_angle),
            },
        })
        .unwrap();

        let solved = solve_assembly(&asm, &SolverOptions::default())
            .unwrap_or_else(|e| panic!("Revolute({target_angle}) failed from 175-deg pose: {e}"));
        assert!(solved.residual_inf <= 1e-6);
        let p2 = solved.poses[&PartId(2)];
        let n_b = p2.transform_dir([0.0, 0.0, 1.0]);
        let r_b = p2.transform_dir([1.0, 0.0, 0.0]);
        assert!(n_b[2] > 0.999, "axis flipped for angle {target_angle}: {n_b:?}");
        assert!(
            r_b[0] < -0.999,
            "ref_dir should point along -X for {target_angle}: {r_b:?}"
        );
    }
}

#[test]
fn negative_controls_per_component_overconstrained_triangle_inequality_and_island() {
    let opts = SolverOptions::default();

    // 1. Per-component over-constrained even though global equation_count <= moving_dof_count (10 <= 12)
    let mut asm_comp_over = Assembly::new();
    asm_comp_over
        .add_part(grounded_box(1, [0.0, 0.0, 0.0], [20.0, 20.0, 10.0]))
        .unwrap();
    asm_comp_over
        .add_part(moving_box(
            2,
            Se3::from_translation([0.0, 0.0, 10.0]),
            [0.0, 0.0, 0.0],
            [10.0, 10.0, 10.0],
        ))
        .unwrap();
    asm_comp_over
        .add_part(grounded_box(3, [100.0, 0.0, 0.0], [120.0, 20.0, 10.0]))
        .unwrap();
    asm_comp_over
        .add_part(moving_box(
            4,
            Se3::from_translation([100.0, 0.0, 10.0]),
            [0.0, 0.0, 0.0],
            [10.0, 10.0, 10.0],
        ))
        .unwrap();
    // Component 0 gets 7 equations (Slider=6 + Distance=1), Component 1 gets 3 equations (Coincident=3) => global 10 <= 12
    asm_comp_over
        .add_mate(Mate {
            id: MateId(1),
            part_a: PartId(1),
            part_b: PartId(2),
            kind: MateKind::Slider {
                datum_a: LocalDatum::with_ref([0.0, 0.0, 10.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0])
                    .unwrap(),
                datum_b: LocalDatum::with_ref([0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0])
                    .unwrap(),
                offset_mm: Some(0.0),
            },
        })
        .unwrap();
    asm_comp_over
        .add_mate(Mate {
            id: MateId(2),
            part_a: PartId(1),
            part_b: PartId(2),
            kind: MateKind::Distance {
                datum_a: LocalDatum::new([10.0, 0.0, 10.0], [1.0, 0.0, 0.0]).unwrap(),
                datum_b: LocalDatum::new([0.0, 0.0, 0.0], [1.0, 0.0, 0.0]).unwrap(),
                distance_mm: 10.0,
                mode: DistanceMode::PointToPoint,
            },
        })
        .unwrap();
    asm_comp_over
        .add_mate(Mate {
            id: MateId(3),
            part_a: PartId(3),
            part_b: PartId(4),
            kind: MateKind::Coincident {
                datum_a: LocalDatum::new([100.0, 0.0, 10.0], [0.0, 0.0, 1.0]).unwrap(),
                datum_b: LocalDatum::new([0.0, 0.0, 0.0], [0.0, 0.0, 1.0]).unwrap(),
                alignment: CoincidentAlignment::Aligned,
            },
        })
        .unwrap();
    assert!(matches!(
        solve_assembly(&asm_comp_over, &opts),
        Err(AsmError::OverConstrained { .. })
    ));

    // 2. Triangle inequality impossible distance (d(P1, P2)=10, d(P2, P3)=10, d(P1, P3)=35 > 20)
    let mut asm_tri = Assembly::new();
    asm_tri
        .add_part(grounded_box(1, [0.0, 0.0, 0.0], [10.0, 10.0, 10.0]))
        .unwrap();
    asm_tri
        .add_part(moving_box(
            2,
            Se3::from_translation([10.0, 0.0, 0.0]),
            [0.0, 0.0, 0.0],
            [10.0, 10.0, 10.0],
        ))
        .unwrap();
    asm_tri
        .add_part(moving_box(
            3,
            Se3::from_translation([20.0, 0.0, 0.0]),
            [0.0, 0.0, 0.0],
            [10.0, 10.0, 10.0],
        ))
        .unwrap();
    asm_tri
        .add_mate(Mate {
            id: MateId(1),
            part_a: PartId(1),
            part_b: PartId(2),
            kind: MateKind::Distance {
                datum_a: LocalDatum::new([0.0, 0.0, 0.0], [1.0, 0.0, 0.0]).unwrap(),
                datum_b: LocalDatum::new([0.0, 0.0, 0.0], [1.0, 0.0, 0.0]).unwrap(),
                distance_mm: 10.0,
                mode: DistanceMode::PointToPoint,
            },
        })
        .unwrap();
    asm_tri
        .add_mate(Mate {
            id: MateId(2),
            part_a: PartId(2),
            part_b: PartId(3),
            kind: MateKind::Distance {
                datum_a: LocalDatum::new([0.0, 0.0, 0.0], [1.0, 0.0, 0.0]).unwrap(),
                datum_b: LocalDatum::new([0.0, 0.0, 0.0], [1.0, 0.0, 0.0]).unwrap(),
                distance_mm: 10.0,
                mode: DistanceMode::PointToPoint,
            },
        })
        .unwrap();
    asm_tri
        .add_mate(Mate {
            id: MateId(3),
            part_a: PartId(1),
            part_b: PartId(3),
            kind: MateKind::Distance {
                datum_a: LocalDatum::new([0.0, 0.0, 0.0], [1.0, 0.0, 0.0]).unwrap(),
                datum_b: LocalDatum::new([0.0, 0.0, 0.0], [1.0, 0.0, 0.0]).unwrap(),
                distance_mm: 35.0,
                mode: DistanceMode::PointToPoint,
            },
        })
        .unwrap();
    assert!(matches!(
        solve_assembly(&asm_tri, &opts),
        Err(AsmError::Unsolvable { .. })
    ));

    // 3. Valid grounded component + disconnected ungrounded island -> UnderConstrainedComponent
    let mut asm_island = Assembly::new();
    asm_island
        .add_part(grounded_box(1, [0.0, 0.0, 0.0], [10.0, 10.0, 10.0]))
        .unwrap();
    asm_island
        .add_part(moving_box(
            2,
            Se3::from_translation([0.0, 0.0, 10.0]),
            [0.0, 0.0, 0.0],
            [10.0, 10.0, 10.0],
        ))
        .unwrap();
    asm_island
        .add_part(moving_box(
            3,
            Se3::from_translation([50.0, 0.0, 0.0]),
            [0.0, 0.0, 0.0],
            [10.0, 10.0, 10.0],
        ))
        .unwrap();
    asm_island
        .add_mate(Mate {
            id: MateId(1),
            part_a: PartId(1),
            part_b: PartId(2),
            kind: MateKind::Revolute {
                datum_a: LocalDatum::with_ref([0.0, 0.0, 10.0], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0])
                    .unwrap(),
                datum_b: LocalDatum::with_ref([0.0, 0.0, 0.0], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0])
                    .unwrap(),
                angle_rad: Some(0.0),
            },
        })
        .unwrap();
    assert!(matches!(
        solve_assembly(&asm_island, &opts),
        Err(AsmError::UnderConstrainedComponent { component_index: 1, .. })
    ));
}

#[test]
fn oblique_cylinder_projection_behind_occluding_box_and_dxf_corruption_mutations() {
    // Occluding front box [0, 60] x [0, 10] x [0, 50]
    // Oblique cylinder behind it (at y >= 25), partially extending above z=50 so it has BOTH visible and hidden segments!
    let mut asm = Assembly::new();
    asm.add_part(grounded_box(1, [0.0, 0.0, 0.0], [60.0, 10.0, 50.0]))
        .unwrap();
    asm.add_part(RigidPart {
        id: PartId(2),
        name: "ObliqueCyl".to_string(),
        grounded: false,
        initial_pose: Se3::from_axis_angle([0.0, 1.0, 0.0], FRAC_PI_4, [20.0, 30.0, 30.0])
            .unwrap(),
        shape: PartShape::Cylinder {
            origin: [0.0, 0.0, 0.0],
            axis: [0.0, 0.0, 1.0],
            radius: 6.0,
            length: 45.0,
        },
    })
    .unwrap();
    // Constrain cylinder pose cleanly via Slider with explicit refs at its tilted pose
    let tilted_pose =
        Se3::from_axis_angle([0.0, 1.0, 0.0], FRAC_PI_4, [20.0, 30.0, 30.0]).unwrap();
    let world_axis = tilted_pose.transform_dir([0.0, 0.0, 1.0]);
    let world_ref = tilted_pose.transform_dir([1.0, 0.0, 0.0]);
    asm.add_mate(Mate {
        id: MateId(1),
        part_a: PartId(1),
        part_b: PartId(2),
        kind: MateKind::Slider {
            datum_a: LocalDatum::with_ref([20.0, 30.0, 30.0], world_axis, world_ref).unwrap(),
            datum_b: LocalDatum::with_ref([0.0, 0.0, 0.0], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0])
                .unwrap(),
            offset_mm: Some(0.0),
        },
    })
    .unwrap();

    let solved = solve_assembly(&asm, &SolverOptions::default()).unwrap();
    let sheet = generate_orthographic_drawing(
        &solved,
        &[ViewKind::Front, ViewKind::Top, ViewKind::Right, ViewKind::Iso],
        "Oblique Cylinder Occlusion",
    )
    .unwrap();

    // Front view should have tessellated oblique edges for Part 2 with BOTH Visible (above box) and Hidden (behind box)
    let front = &sheet.views[0];
    let cyl_visible = front
        .edges
        .iter()
        .filter(|e| e.part_id == PartId(2) && e.visibility == EdgeVisibility::Visible)
        .count();
    let cyl_hidden = front
        .edges
        .iter()
        .filter(|e| e.part_id == PartId(2) && e.visibility == EdgeVisibility::Hidden)
        .count();
    assert!(cyl_visible > 0, "expected visible oblique cylinder edges above box");
    assert!(cyl_hidden > 0, "expected hidden oblique cylinder edges behind box");
    assert!(
        front
            .dimensions
            .iter()
            .any(|d| matches!(d, Dimension2D::Diameter { .. })),
        "expected fallback Diameter dimension for oblique cylinder"
    );

    // Verify non-overlapping view AABBs across all 4 views
    for i in 0..sheet.views.len() {
        for j in (i + 1)..sheet.views.len() {
            let a = &sheet.views[i];
            let b = &sheet.views[j];
            let sep_x = a.bounds_max[0] < b.bounds_min[0] || b.bounds_max[0] < a.bounds_min[0];
            let sep_y = a.bounds_max[1] < b.bounds_min[1] || b.bounds_max[1] < a.bounds_min[1];
            assert!(sep_x || sep_y, "views {i} and {j} overlap");
        }
    }

    let dxf = export_dxf_r12(&sheet).unwrap();
    let report = verify_dxf_round_trip(&sheet, &dxf, 1e-5).unwrap();
    assert!(report.max_coord_error_mm <= 1e-5);

    // --- DXF Corruption Mutations ---
    // 1. NaN coordinate in LINE
    let nan_dxf = dxf.replacen("  0\nLINE\n  8\nVISIBLE\n  6\nCONTINUOUS\n 10\n", "  0\nLINE\n  8\nVISIBLE\n  6\nCONTINUOUS\n 10\nNaN\n 999\n", 1);
    assert!(matches!(parse_dxf_r12(&nan_dxf), Err(AsmError::DxfFormat { .. })));

    // 2. Missing EOF
    let no_eof = dxf.strip_suffix("  0\nEOF\n").unwrap();
    assert!(matches!(parse_dxf_r12(no_eof), Err(AsmError::DxfFormat { .. })));

    // 3. Negative circle radius
    let neg_circle_dxf = dxf.replace(
        "  0\nENDSEC\n  0\nEOF\n",
        "  0\nCIRCLE\n  8\nVISIBLE\n  6\nCONTINUOUS\n 10\n0\n 20\n0\n 30\n0\n 40\n-5.0\n  0\nENDSEC\n  0\nEOF\n",
    );
    assert!(matches!(
        parse_dxf_r12(&neg_circle_dxf),
        Err(AsmError::DxfFormat { .. })
    ));

    // 4. Wrong entity count (extra LINE injected)
    let extra_ent_dxf = dxf.replace(
        "  0\nENDSEC\n  0\nEOF\n",
        "  0\nLINE\n  8\nVISIBLE\n  6\nCONTINUOUS\n 10\n0\n 20\n0\n 30\n0\n 11\n1\n 21\n1\n 31\n0\n  0\nENDSEC\n  0\nEOF\n",
    );
    assert!(matches!(
        verify_dxf_round_trip(&sheet, &extra_ent_dxf, 1e-5),
        Err(AsmError::RoundTripMismatch { .. })
    ));

    // 5. Coordinate drift > tol_mm (shift $EXTMAX X by 0.001 mm > tol_mm=1e-5)
    let mut lines: Vec<String> = dxf.lines().map(str::to_string).collect();
    for w in 0..lines.len().saturating_sub(3) {
        if lines[w].trim() == "$EXTMAX" && lines[w + 1].trim() == "10" {
            let val: f64 = lines[w + 2].trim().parse().unwrap();
            lines[w + 2] = format!("{:.8}", val + 0.001);
            break;
        }
    }
    let drifted_dxf = format!("{}\n", lines.join("\n"));
    assert!(matches!(
        verify_dxf_round_trip(&sheet, &drifted_dxf, 1e-5),
        Err(AsmError::RoundTripMismatch { .. })
    ));
}
