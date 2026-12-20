use std::f64::consts::PI;

use rigging_tools::fabrik::{FabrikOptions, IkChain, IkError, IkSolution};

fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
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

fn norm(v: [f64; 3]) -> f64 {
    dot(v, v).sqrt()
}

fn dist(a: [f64; 3], b: [f64; 3]) -> f64 {
    norm(sub(a, b))
}

fn normalize(v: [f64; 3]) -> [f64; 3] {
    let n = norm(v);
    [v[0] / n, v[1] / n, v[2] / n]
}

fn angle_between(u: [f64; 3], v: [f64; 3]) -> f64 {
    norm(cross(u, v)).atan2(dot(u, v))
}

fn assert_invariants(chain: &IkChain, sol: &IkSolution) {
    assert_eq!(sol.joints.len(), chain.joints().len());
    for j in &sol.joints {
        assert!(j[0].is_finite() && j[1].is_finite() && j[2].is_finite());
    }
    assert!(sol.residual.is_finite());
    // Root never moves.
    assert_eq!(sol.joints[0], chain.joints()[0]);
    // Segment lengths preserved to better than 1e-9.
    for (i, &expected_len) in chain.lengths().iter().enumerate() {
        let actual_len = dist(sol.joints[i], sol.joints[i + 1]);
        assert!(
            (actual_len - expected_len).abs() < 1e-9,
            "segment {i} length drifted: expected {expected_len}, got {actual_len}"
        );
    }
}

fn assert_cone_limits_respected(chain: &IkChain, sol: &IkSolution) {
    let rest_dir0 = normalize(sub(chain.joints()[1], chain.joints()[0]));
    if let Some(limit) = chain.cone_limits()[0] {
        let dir0 = normalize(sub(sol.joints[1], sol.joints[0]));
        let angle = angle_between(rest_dir0, dir0);
        assert!(
            angle <= limit + 1e-9,
            "root cone violated: angle {angle} > limit {limit}"
        );
    }
    for i in 1..sol.joints.len() - 1 {
        if let Some(limit) = chain.cone_limits()[i] {
            let parent = normalize(sub(sol.joints[i], sol.joints[i - 1]));
            let child = normalize(sub(sol.joints[i + 1], sol.joints[i]));
            let angle = angle_between(parent, child);
            assert!(
                angle <= limit + 1e-9,
                "joint {i} cone violated: angle {angle} > limit {limit}"
            );
        }
    }
}

fn straight_chain(lengths: &[f64]) -> IkChain {
    let mut joints = Vec::with_capacity(lengths.len() + 1);
    let mut x = 0.0;
    joints.push([x, 0.0, 0.0]);
    for &l in lengths {
        x += l;
        joints.push([x, 0.0, 0.0]);
    }
    IkChain::new(joints).expect("valid straight chain")
}

#[test]
fn reachable_two_bone_converges() {
    let chain = straight_chain(&[1.0, 1.0]);
    let target = [0.8, 0.9, 0.4];
    let opts = FabrikOptions::new(1e-7, 100, None);

    let sol = chain.solve(target, &opts).unwrap();
    assert!(sol.reached);
    assert!(sol.residual <= opts.tolerance);
    assert!(sol.iterations >= 1);
    assert!((dist(*sol.joints.last().unwrap(), target) - sol.residual).abs() < 1e-12);
    assert_invariants(&chain, &sol);
}

#[test]
fn reachable_five_bone_converges() {
    let chain = straight_chain(&[1.2, 0.9, 1.1, 0.8, 1.0]);
    let opts = FabrikOptions::new(1e-7, 200, None);
    let targets = [
        [2.5, 1.5, -1.0],
        [-1.0, 2.0, 2.0],
        [0.5, -3.0, 0.5],
        [3.8, 0.2, 1.1],
    ];

    for target in targets {
        assert!(chain.is_reachable(target));
        let sol = chain.solve(target, &opts).unwrap();
        assert!(
            sol.reached,
            "failed to reach {target:?}: residual={}",
            sol.residual
        );
        assert!(sol.residual <= opts.tolerance);
        assert_invariants(&chain, &sol);
    }
}

#[test]
fn unreachable_target_stretches_straight() {
    let chain = straight_chain(&[1.0, 1.5, 0.5]);
    let target = [3.0, 4.0, 0.0]; // distance 5.0 > total_length 3.0
    assert!(!chain.is_reachable(target));

    let sol = chain.solve(target, &FabrikOptions::default()).unwrap();
    assert!(!sol.reached);
    assert!((sol.residual - 2.0).abs() < 1e-9);
    assert_invariants(&chain, &sol);

    let expected_dir = normalize(target);
    for i in 0..chain.lengths().len() {
        let seg_dir = normalize(sub(sol.joints[i + 1], sol.joints[i]));
        assert!(
            dot(seg_dir, expected_dir) > 1.0 - 1e-12,
            "segment {i} not aligned with target direction"
        );
    }
}

#[test]
fn exact_full_extension_reaches_boundary() {
    let chain = straight_chain(&[1.0, 2.0, 1.0]); // total = 4.0
    let dir = normalize([1.0, -2.0, 3.0]);
    let target = [dir[0] * 4.0, dir[1] * 4.0, dir[2] * 4.0];
    assert!(chain.is_reachable(target));

    let sol = chain.solve(target, &FabrikOptions::default()).unwrap();
    assert!(sol.reached);
    assert!(sol.residual < 1e-12);
    assert_invariants(&chain, &sol);
}

#[test]
fn target_at_current_effector_zero_iterations() {
    let chain = IkChain::new(vec![[1.0, 2.0, 3.0], [2.0, 2.5, 3.0], [2.5, 3.5, 4.0]]).unwrap();
    let current_effector = *chain.joints().last().unwrap();

    let sol = chain
        .solve(current_effector, &FabrikOptions::default())
        .unwrap();
    assert_eq!(sol.iterations, 0);
    assert!(sol.reached);
    assert_eq!(sol.residual, 0.0);
    assert_eq!(sol.joints, chain.joints());
    assert_invariants(&chain, &sol);
}

#[test]
fn segment_lengths_preserved_across_scenarios() {
    let chain = IkChain::new(vec![
        [0.0, 0.0, 0.0],
        [0.7, 0.1, 0.0],
        [2.1, -0.3, 0.4],
        [2.6, 0.9, 0.4],
        [4.0, 1.0, -0.5],
    ])
    .unwrap()
    .with_cone_limits(vec![
        None,
        Some(PI / 3.0),
        Some(PI / 2.0),
        Some(PI / 4.0),
        None,
    ])
    .unwrap();

    let cases = [
        ([2.0, 1.0, 1.0], None),
        ([10.0, -5.0, 3.0], None),
        ([1.5, 0.5, 0.5], Some([0.0, 5.0, 0.0])),
        ([0.0, 0.0, 0.0], Some([0.0, 0.0, 5.0])),
    ];
    for (target, pole) in cases {
        let opts = FabrikOptions::new(1e-6, 128, pole);
        let sol = chain.solve(target, &opts).unwrap();
        assert_invariants(&chain, &sol);
        assert_cone_limits_respected(&chain, &sol);
    }
}

#[test]
fn root_never_moves_non_origin() {
    let root = [3.5, -2.25, 7.125];
    let chain = IkChain::new(vec![
        root,
        [root[0] + 1.0, root[1], root[2]],
        [root[0] + 2.0, root[1], root[2]],
        [root[0] + 3.0, root[1], root[2]],
    ])
    .unwrap();

    for (target, pole) in [
        ([root[0] + 1.2, root[1] + 1.1, root[2] - 0.5], None),
        ([root[0] - 10.0, root[1] + 4.0, root[2] + 2.0], None),
        (
            [root[0] + 1.5, root[1], root[2]],
            Some([root[0], root[1], root[2] + 5.0]),
        ),
        (root, None),
    ] {
        let sol = chain
            .solve(target, &FabrikOptions::new(1e-6, 100, pole))
            .unwrap();
        assert_eq!(sol.joints[0], root);
        assert_invariants(&chain, &sol);
    }
}

#[test]
fn interior_cone_constraint_respected_when_reachable() {
    let chain = straight_chain(&[1.0, 1.0, 1.0, 1.0, 1.0])
        .with_cone_limits(vec![
            None,
            Some(PI / 4.0),
            Some(PI / 4.0),
            Some(PI / 4.0),
            Some(PI / 4.0),
            None,
        ])
        .unwrap();
    let target = [3.2, 2.2, 0.8];
    let opts = FabrikOptions::new(1e-6, 200, None);

    let sol = chain.solve(target, &opts).unwrap();
    assert!(
        sol.reached,
        "expected convergence, residual={}",
        sol.residual
    );
    assert_invariants(&chain, &sol);
    assert_cone_limits_respected(&chain, &sol);
}

#[test]
fn interior_cone_constraint_clamps_tight_bend() {
    // 2-bone chain of length [1, 1] with max bend PI/4 has min effector distance sqrt(2 + sqrt(2)) ~= 1.8478.
    let chain = straight_chain(&[1.0, 1.0])
        .with_cone_limits(vec![None, Some(PI / 4.0), None])
        .unwrap();
    let target = [0.0, 1.2, 0.0]; // requires a sharper bend than 45 deg
    let opts = FabrikOptions::new(1e-6, 150, None);

    let sol = chain.solve(target, &opts).unwrap();
    assert!(!sol.reached);
    assert_invariants(&chain, &sol);
    assert_cone_limits_respected(&chain, &sol);
    let eff_dist = dist(sol.joints[0], sol.joints[2]);
    let expected_min = (2.0 + 2.0_f64.sqrt()).sqrt();
    assert!(eff_dist >= expected_min - 1e-6);
}

#[test]
fn root_cone_constraint_respected() {
    let mut chain = straight_chain(&[1.0, 1.0, 1.0]);
    chain.set_cone_limit(0, Some(PI / 6.0)).unwrap();

    // Target directly behind the chain (and unreachable).
    for target in [[-1.5, 0.5, 0.0], [-5.0, 2.0, 0.0], [0.0, 2.0, 0.0]] {
        let sol = chain
            .solve(target, &FabrikOptions::new(1e-6, 150, None))
            .unwrap();
        assert_invariants(&chain, &sol);
        assert_cone_limits_respected(&chain, &sol);
    }
}

#[test]
fn cone_limit_at_exact_pi_accepted() {
    let chain = straight_chain(&[1.0, 1.0])
        .with_cone_limits(vec![Some(PI), Some(PI), Some(PI)])
        .unwrap();
    let sol = chain
        .solve([0.0, 0.0, 0.0], &FabrikOptions::new(1e-6, 100, None))
        .unwrap();
    assert!(sol.reached);
    assert_invariants(&chain, &sol);
    assert_cone_limits_respected(&chain, &sol);
}

#[test]
fn pole_vector_bends_two_bone_toward_pole() {
    let chain = straight_chain(&[1.0, 1.0]);
    let target = [1.0, 0.0, 0.0];

    let pole_cases = [
        ([0.5, 5.0, 0.0], [0.0, 1.0, 0.0]),
        ([0.5, -5.0, 0.0], [0.0, -1.0, 0.0]),
        ([0.5, 0.0, 5.0], [0.0, 0.0, 1.0]),
        ([0.5, 0.0, -5.0], [0.0, 0.0, -1.0]),
    ];

    for (pole, expected_bend_axis) in pole_cases {
        let opts = FabrikOptions::new(1e-7, 100, Some(pole));
        let sol = chain.solve(target, &opts).unwrap();
        assert!(sol.reached);
        assert_invariants(&chain, &sol);

        let elbow = sol.joints[1];
        // For length [1, 1] and target [1, 0, 0], exact triangle has x = 0.5, perp = sqrt(3)/2.
        let axis = normalize(sub(sol.joints[2], sol.joints[0]));
        let elbow_perp = sub(
            elbow,
            [
                axis[0] * dot(elbow, axis),
                axis[1] * dot(elbow, axis),
                axis[2] * dot(elbow, axis),
            ],
        );
        let elbow_dir = normalize(elbow_perp);
        assert!(
            dot(elbow_dir, expected_bend_axis) > 1.0 - 1e-6,
            "elbow {elbow:?} did not align with pole {pole:?} (dir={elbow_dir:?})"
        );
    }
}

#[test]
fn pole_vector_bends_five_bone_toward_pole() {
    let chain = straight_chain(&[1.0, 1.0, 1.0, 1.0, 1.0]);
    let target = [3.0, 1.0, 0.0];
    let pole = [1.5, 0.5, 6.0]; // strictly in +Z
    let opts = FabrikOptions::new(1e-6, 150, Some(pole));

    let sol = chain.solve(target, &opts).unwrap();
    assert!(sol.reached);
    assert_invariants(&chain, &sol);

    // Interior joints should bend positively in +Z toward the pole.
    let avg_z: f64 = sol.joints[1..5].iter().map(|j| j[2]).sum::<f64>() / 4.0;
    assert!(
        avg_z > 0.3,
        "expected interior joints to bend toward +Z pole, avg_z={avg_z}"
    );
    for j in &sol.joints[1..5] {
        assert!(
            j[2] > 0.0,
            "expected interior joint {j:?} to have positive z"
        );
    }
}

#[test]
fn pole_vector_with_interior_cone_limits() {
    let chain = straight_chain(&[1.0, 1.0, 1.0])
        .with_cone_limits(vec![None, Some(PI / 3.0), Some(PI / 3.0), None])
        .unwrap();
    let target = [2.0, 0.0, 0.0];
    let pole = [1.0, 0.0, 5.0];
    let opts = FabrikOptions::new(1e-6, 150, Some(pole));

    let sol = chain.solve(target, &opts).unwrap();
    assert!(sol.reached);
    assert_invariants(&chain, &sol);
    assert_cone_limits_respected(&chain, &sol);
    assert!(sol.joints[1][2] > 0.1);
    assert!(sol.joints[2][2] > 0.1);
}

#[test]
fn pole_vector_with_root_cone_limit_respects_cone() {
    let chain = straight_chain(&[1.0, 1.0, 1.0])
        .with_cone_limits(vec![Some(PI / 8.0), Some(PI / 2.0), Some(PI / 2.0), None])
        .unwrap();
    let target = [2.2, 0.2, 0.0];
    let pole = [1.0, 0.0, -5.0];
    let opts = FabrikOptions::new(1e-6, 150, Some(pole));

    let sol = chain.solve(target, &opts).unwrap();
    assert_invariants(&chain, &sol);
    assert_cone_limits_respected(&chain, &sol);
}

#[test]
fn collinear_interior_target_breaks_symmetry() {
    let chain = straight_chain(&[1.0, 1.0]);
    let target = [0.5, 0.0, 0.0]; // strictly inside along the chain's exact line

    let sol_no_pole = chain
        .solve(target, &FabrikOptions::new(1e-7, 100, None))
        .unwrap();
    assert!(sol_no_pole.reached);
    assert_invariants(&chain, &sol_no_pole);

    let sol_with_pole = chain
        .solve(
            target,
            &FabrikOptions::new(1e-7, 100, Some([0.0, 0.0, 4.0])),
        )
        .unwrap();
    assert!(sol_with_pole.reached);
    assert_invariants(&chain, &sol_with_pole);
    assert!(sol_with_pole.joints[1][2] > 0.5);
}

#[test]
fn degenerate_target_at_root_equal_bones() {
    // 2-bone chain [1, 1] can fold back to root.
    let chain2 = straight_chain(&[1.0, 1.0]);
    let sol2 = chain2
        .solve([0.0, 0.0, 0.0], &FabrikOptions::new(1e-6, 100, None))
        .unwrap();
    assert!(sol2.reached);
    assert!(sol2.residual <= 1e-6);
    assert_invariants(&chain2, &sol2);

    // 3-bone chain [1, 1, 1] can close an equilateral triangle at root.
    let chain3 = straight_chain(&[1.0, 1.0, 1.0]);
    let sol3 = chain3
        .solve([0.0, 0.0, 0.0], &FabrikOptions::new(1e-6, 100, None))
        .unwrap();
    assert!(sol3.reached);
    assert!(sol3.residual <= 1e-6);
    assert_invariants(&chain3, &sol3);
}

#[test]
fn degenerate_target_at_root_asymmetric_and_single_bone() {
    // Single bone [1.0] cannot reach root; closest residual is 1.0.
    let single = straight_chain(&[1.0]);
    let sol1 = single
        .solve([0.0, 0.0, 0.0], &FabrikOptions::new(1e-6, 50, None))
        .unwrap();
    assert!(!sol1.reached);
    assert!((sol1.residual - 1.0).abs() < 1e-9);
    assert_invariants(&single, &sol1);

    // Asymmetric 2-bone [3.0, 1.0] has min_reach = 2.0; closest residual at root is 2.0.
    let asym = straight_chain(&[3.0, 1.0]);
    let sol2 = asym
        .solve([0.0, 0.0, 0.0], &FabrikOptions::new(1e-6, 100, None))
        .unwrap();
    assert!(!sol2.reached);
    assert!((sol2.residual - 2.0).abs() < 1e-6);
    assert_invariants(&asym, &sol2);
}

#[test]
fn total_length_and_is_reachable_queries() {
    let uniform = straight_chain(&[1.0, 1.0, 1.0]);
    assert!((uniform.total_length() - 3.0).abs() < 1e-12);
    assert!((uniform.min_reach() - 0.0).abs() < 1e-12);
    assert!(uniform.is_reachable([0.0, 0.0, 0.0]));
    assert!(uniform.is_reachable([3.0, 0.0, 0.0]));
    assert!(!uniform.is_reachable([3.001, 0.0, 0.0]));
    assert!(!uniform.is_reachable([f64::NAN, 0.0, 0.0]));
    assert!(!uniform.is_reachable([f64::INFINITY, 0.0, 0.0]));

    let asym = straight_chain(&[3.0, 1.0]);
    assert!((asym.total_length() - 4.0).abs() < 1e-12);
    assert!((asym.min_reach() - 2.0).abs() < 1e-12);
    assert!(!asym.is_reachable([1.5, 0.0, 0.0]));
    assert!(asym.is_reachable([2.0, 0.0, 0.0]));
    assert!(asym.is_reachable([4.0, 0.0, 0.0]));
    assert!(!asym.is_reachable([4.1, 0.0, 0.0]));
}

#[test]
fn rejects_too_few_joints() {
    assert_eq!(
        IkChain::new(vec![]),
        Err(IkError::TooFewJoints { count: 0 })
    );
    assert_eq!(
        IkChain::new(vec![[0.0, 0.0, 0.0]]),
        Err(IkError::TooFewJoints { count: 1 })
    );
}

#[test]
fn rejects_zero_length_and_non_finite_segments() {
    assert_eq!(
        IkChain::new(vec![[0.0, 0.0, 0.0], [0.0, 0.0, 0.0]]),
        Err(IkError::ZeroLengthSegment { index: 0 })
    );
    assert_eq!(
        IkChain::new(vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [1.0, 0.0, 0.0]]),
        Err(IkError::ZeroLengthSegment { index: 1 })
    );
    assert_eq!(
        IkChain::new(vec![[f64::NAN, 0.0, 0.0], [1.0, 0.0, 0.0]]),
        Err(IkError::NonFiniteJoint { index: 0 })
    );
    assert_eq!(
        IkChain::new(vec![[0.0, 0.0, 0.0], [0.0, f64::INFINITY, 0.0]]),
        Err(IkError::NonFiniteJoint { index: 1 })
    );
    assert_eq!(
        IkChain::new(vec![[0.0, 0.0, 0.0], [0.0, 0.0, f64::NEG_INFINITY]]),
        Err(IkError::NonFiniteJoint { index: 1 })
    );
    assert_eq!(
        IkChain::new(vec![[-1e308, 0.0, 0.0], [1e308, 0.0, 0.0]]),
        Err(IkError::NonFiniteSegment { index: 0 })
    );
}

#[test]
fn rejects_invalid_target_and_pole() {
    let chain = straight_chain(&[1.0, 1.0]);
    let opts = FabrikOptions::default();

    assert_eq!(
        chain.solve([f64::NAN, 0.0, 0.0], &opts),
        Err(IkError::NonFiniteTarget)
    );
    assert_eq!(
        chain.solve([0.0, f64::INFINITY, 0.0], &opts),
        Err(IkError::NonFiniteTarget)
    );
    assert_eq!(
        chain.solve([0.0, 0.0, f64::NEG_INFINITY], &opts),
        Err(IkError::NonFiniteTarget)
    );

    let bad_pole_nan = FabrikOptions::new(1e-6, 64, Some([f64::NAN, 1.0, 0.0]));
    assert_eq!(
        chain.solve([1.0, 1.0, 0.0], &bad_pole_nan),
        Err(IkError::NonFinitePole)
    );

    let bad_pole_inf = FabrikOptions::new(1e-6, 64, Some([0.0, f64::INFINITY, 0.0]));
    assert_eq!(
        chain.solve([1.0, 1.0, 0.0], &bad_pole_inf),
        Err(IkError::NonFinitePole)
    );
}

#[test]
fn rejects_invalid_options() {
    let chain = straight_chain(&[1.0, 1.0]);
    let target = [1.0, 1.0, 0.0];

    for bad_tol in [0.0, -1e-6, f64::NEG_INFINITY, f64::INFINITY] {
        let opts = FabrikOptions::new(bad_tol, 64, None);
        assert_eq!(
            chain.solve(target, &opts),
            Err(IkError::InvalidTolerance { tolerance: bad_tol })
        );
    }
    let nan_tol = FabrikOptions::new(f64::NAN, 64, None);
    assert!(matches!(
        chain.solve(target, &nan_tol),
        Err(IkError::InvalidTolerance { .. })
    ));

    let zero_iter = FabrikOptions::new(1e-6, 0, None);
    assert_eq!(
        chain.solve(target, &zero_iter),
        Err(IkError::InvalidMaxIterations)
    );
}

#[test]
fn rejects_invalid_cone_limits() {
    let base = straight_chain(&[1.0, 1.0]);

    assert_eq!(
        base.clone().with_cone_limits(vec![None, None]),
        Err(IkError::ConeLimitLengthMismatch {
            expected: 3,
            actual: 2
        })
    );

    for bad_angle in [0.0, -0.1, PI + 1e-6, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(
            base.clone()
                .with_cone_limits(vec![None, Some(bad_angle), None]),
            Err(IkError::InvalidConeLimit {
                index: 1,
                angle: bad_angle
            })
        );
    }

    assert!(matches!(
        base.clone()
            .with_cone_limits(vec![None, Some(f64::NAN), None]),
        Err(IkError::InvalidConeLimit { index: 1, .. })
    ));

    let mut mutable = base;
    assert_eq!(
        mutable.set_cone_limit(3, Some(0.5)),
        Err(IkError::JointIndexOutOfBounds { index: 3, len: 3 })
    );
}

#[test]
fn deterministic_output_identical() {
    let chain = straight_chain(&[1.0, 0.8, 1.2, 0.9, 1.1])
        .with_cone_limits(vec![
            None,
            Some(PI / 3.0),
            Some(PI / 2.5),
            Some(PI / 3.0),
            Some(PI / 2.5),
            None,
        ])
        .unwrap();
    let opts = FabrikOptions::new(1e-8, 200, Some([1.0, 3.0, -2.0]));
    let target = [2.2, -1.1, 1.4];

    let first = chain.solve(target, &opts).unwrap();
    assert!(first.reached);
    assert_invariants(&chain, &first);
    assert_cone_limits_respected(&chain, &first);

    for _ in 0..10 {
        let next = chain.solve(target, &opts).unwrap();
        assert_eq!(next, first);
    }
}
