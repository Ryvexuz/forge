use character_assets::blend_shapes::{BlendShapeError, BlendShapeSet, Corrective, MorphTarget};

fn assert_vec3_near(actual: [f32; 3], expected: [f32; 3], tol: f32) {
    for c in 0..3 {
        let diff = (actual[c] - expected[c]).abs();
        assert!(
            diff <= tol,
            "component {c} mismatch: actual={actual:?}, expected={expected:?}, diff={diff}, tol={tol}"
        );
    }
}

fn assert_mesh_near(actual: &[[f32; 3]], expected: &[[f32; 3]], tol: f32) {
    assert_eq!(actual.len(), expected.len(), "mesh vertex count mismatch");
    for (i, (&a, &e)) in actual.iter().zip(expected.iter()).enumerate() {
        for c in 0..3 {
            let diff = (a[c] - e[c]).abs();
            assert!(
                diff <= tol,
                "vertex {i} component {c} mismatch: actual={a:?}, expected={e:?}, diff={diff}, tol={tol}"
            );
        }
    }
}

fn sample_base() -> Vec<[f32; 3]> {
    vec![
        [0.0, 0.0, 0.0],
        [1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.0, 0.0, 1.0],
    ]
}

fn symmetric_x_base() -> Vec<[f32; 3]> {
    vec![
        [-1.0, 0.0, 0.0],  // 0 <-> 1
        [1.0, 0.0, 0.0],   // 1 <-> 0
        [0.0, 1.0, 0.0],   // 2 (centerline)
        [-0.5, 0.5, 0.25], // 3 <-> 4
        [0.5, 0.5, 0.25],  // 4 <-> 3
    ]
}

// 1. With no weights, output equals base.
#[test]
fn no_weights_equals_base() {
    let base = sample_base();
    let mut set = BlendShapeSet::new(base.clone()).unwrap();
    set.add_target(MorphTarget {
        name: "lift".into(),
        indices: vec![0, 2],
        deltas: vec![[0.0, 1.0, 0.0], [0.5, 0.5, -0.5]],
        inbetweens: Vec::new(),
    })
    .unwrap();

    let out = set.evaluate(&[]).unwrap();
    assert_mesh_near(&out, &base, 1e-6);
}

// 2. Weight 1 gives base + delta.
#[test]
fn weight_one_gives_base_plus_delta() {
    let base = sample_base();
    let mut set = BlendShapeSet::new(base.clone()).unwrap();
    set.add_target(MorphTarget {
        name: "shift".into(),
        indices: vec![1, 3],
        deltas: vec![[0.25, -0.5, 0.75], [-1.0, 2.0, 0.5]],
        inbetweens: Vec::new(),
    })
    .unwrap();

    let out = set.evaluate(&[("shift", 1.0)]).unwrap();
    let expected = vec![
        [0.0, 0.0, 0.0],
        [1.25, -0.5, 0.75],
        [0.0, 1.0, 0.0],
        [-1.0, 2.0, 1.5],
    ];
    assert_mesh_near(&out, &expected, 1e-6);
}

// 3. Weight 0.5 gives half the delta.
#[test]
fn weight_half_gives_half_delta() {
    let base = sample_base();
    let mut set = BlendShapeSet::new(base).unwrap();
    set.add_target(MorphTarget {
        name: "scale_up".into(),
        indices: vec![0, 1],
        deltas: vec![[2.0, -4.0, 6.0], [0.0, 1.0, -2.0]],
        inbetweens: Vec::new(),
    })
    .unwrap();

    let out = set.evaluate(&[("scale_up", 0.5)]).unwrap();
    let expected = vec![
        [1.0, -2.0, 3.0],
        [1.0, 0.5, -1.0],
        [0.0, 1.0, 0.0],
        [0.0, 0.0, 1.0],
    ];
    assert_mesh_near(&out, &expected, 1e-6);
}

// 4. Two targets add.
#[test]
fn two_targets_add() {
    let base = sample_base();
    let mut set = BlendShapeSet::new(base).unwrap();
    set.add_target(MorphTarget {
        name: "a".into(),
        indices: vec![0, 1],
        deltas: vec![[1.0, 0.0, 0.0], [0.0, 2.0, 0.0]],
        inbetweens: Vec::new(),
    })
    .unwrap();
    set.add_target(MorphTarget {
        name: "b".into(),
        indices: vec![1, 2],
        deltas: vec![[0.0, 0.0, 3.0], [4.0, -1.0, 0.0]],
        inbetweens: Vec::new(),
    })
    .unwrap();

    let out = set.evaluate(&[("a", 0.5), ("b", 1.0)]).unwrap();
    let expected = vec![
        [0.5, 0.0, 0.0],
        [1.0, 1.0, 3.0],
        [4.0, 0.0, 0.0],
        [0.0, 0.0, 1.0],
    ];
    assert_mesh_near(&out, &expected, 1e-6);
}

// 5. `from_dense` drops tiny deltas.
#[test]
fn from_dense_drops_tiny_deltas() {
    let base = sample_base();
    let target = vec![
        [1e-6, 0.0, 0.0],   // len = 1e-6 <= 1e-4 -> dropped
        [1.0, 0.5, 0.0],    // len = 0.5 > 1e-4 -> kept
        [0.0, 1.0, 1e-5],   // len = 1e-5 <= 1e-4 -> dropped
        [0.0, -0.25, 1.25], // len = sqrt(0.125) > 1e-4 -> kept
    ];

    let morph = MorphTarget::from_dense("sparse", &base, &target, 1e-4).unwrap();
    assert_eq!(morph.name, "sparse");
    assert_eq!(morph.indices, vec![1, 3]);
    assert_eq!(morph.deltas.len(), 2);
    assert_vec3_near(morph.deltas[0], [0.0, 0.5, 0.0], 1e-6);
    assert_vec3_near(morph.deltas[1], [0.0, -0.25, 0.25], 1e-6);
    assert!(morph.inbetweens.is_empty());
}

// 6. `from_dense` round-trips the target.
#[test]
fn from_dense_round_trips_target() {
    let base = vec![
        [-0.5, 1.25, 0.75],
        [2.0, -3.5, 0.125],
        [0.0, 0.0, 0.0],
        [4.25, 1.5, -2.75],
    ];
    let target = vec![
        [-0.5, 1.25, 0.75], // unchanged
        [2.5, -2.5, 1.125],
        [0.125, -0.25, 0.5],
        [4.25, 2.0, -2.75],
    ];

    let morph = MorphTarget::from_dense("pose", &base, &target, 0.0).unwrap();
    let mut set = BlendShapeSet::new(base).unwrap();
    set.add_target(morph).unwrap();

    let out = set.evaluate(&[("pose", 1.0)]).unwrap();
    assert_mesh_near(&out, &target, 1e-6);
}

// 7. An in-between at 0.5 is hit exactly at w = 0.5.
#[test]
fn inbetween_at_half_hit_exactly() {
    let base = vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0]];
    let mut set = BlendShapeSet::new(base).unwrap();
    set.add_target(MorphTarget {
        name: "arc".into(),
        indices: vec![0, 1],
        deltas: vec![[2.0, 0.0, 0.0], [0.0, 2.0, 0.0]],
        inbetweens: vec![(0.5, vec![[1.0, 1.5, 0.0], [0.0, 1.0, 0.75]])],
    })
    .unwrap();

    let out = set.evaluate(&[("arc", 0.5)]).unwrap();
    assert_mesh_near(&out, &[[1.0, 1.5, 0.0], [1.0, 1.0, 0.75]], 1e-6);
}

// 8. Between 0.5 and 1 the result is linear.
#[test]
fn inbetween_between_half_and_one_is_linear() {
    let base = vec![[0.0, 0.0, 0.0]];
    let mut set = BlendShapeSet::new(base).unwrap();
    set.add_target(MorphTarget {
        name: "arc".into(),
        indices: vec![0],
        deltas: vec![[2.0, 0.0, 0.0]],
        inbetweens: vec![(0.5, vec![[1.0, 1.0, 0.0]])],
    })
    .unwrap();

    // At w = 0.75 (midpoint of [0.5, 1.0]): lerp([1, 1, 0], [2, 0, 0], 0.5) = [1.5, 0.5, 0.0]
    let out_75 = set.evaluate(&[("arc", 0.75)]).unwrap();
    assert_mesh_near(&out_75, &[[1.5, 0.5, 0.0]], 1e-6);

    // At w = 0.625 (quarter way from 0.5 to 1.0): lerp([1, 1, 0], [2, 0, 0], 0.25) = [1.25, 0.75, 0.0]
    let out_625 = set.evaluate(&[("arc", 0.625)]).unwrap();
    assert_mesh_near(&out_625, &[[1.25, 0.75, 0.0]], 1e-6);

    // At w = 0.25 (midpoint of [0.0, 0.5]): lerp([0, 0, 0], [1, 1, 0], 0.5) = [0.5, 0.5, 0.0]
    let out_25 = set.evaluate(&[("arc", 0.25)]).unwrap();
    assert_mesh_near(&out_25, &[[0.5, 0.5, 0.0]], 1e-6);

    // At w = 1.0: hits full delta [2.0, 0.0, 0.0]
    let out_1 = set.evaluate(&[("arc", 1.0)]).unwrap();
    assert_mesh_near(&out_1, &[[2.0, 0.0, 0.0]], 1e-6);
}

// 9. A corrective is applied with the product weight.
#[test]
fn corrective_applied_with_product_weight() {
    let base = vec![[0.0, 0.0, 0.0], [1.0, 1.0, 1.0]];
    let mut set = BlendShapeSet::new(base).unwrap();
    set.add_target(MorphTarget {
        name: "jaw_open".into(),
        indices: vec![0],
        deltas: vec![[0.0, -1.0, 0.0]],
        inbetweens: Vec::new(),
    })
    .unwrap();
    set.add_target(MorphTarget {
        name: "smile".into(),
        indices: vec![0],
        deltas: vec![[1.0, 0.0, 0.0]],
        inbetweens: Vec::new(),
    })
    .unwrap();
    set.add_corrective(Corrective {
        name: "jaw_smile_fix".into(),
        drivers: vec!["jaw_open".into(), "smile".into()],
        target: MorphTarget {
            name: "jaw_smile_fix".into(),
            indices: vec![0, 1],
            deltas: vec![[0.0, 0.0, 4.0], [2.0, 0.0, 0.0]],
            inbetweens: Vec::new(),
        },
    })
    .unwrap();

    // Product weight = 0.5 * 0.6 = 0.3
    let out = set.evaluate(&[("jaw_open", 0.5), ("smile", 0.6)]).unwrap();
    assert_mesh_near(&out, &[[0.6, -0.5, 1.2], [1.6, 1.0, 1.0]], 1e-6);
}

// 10. A corrective with one driver at 0 is not applied.
#[test]
fn corrective_with_zero_driver_not_applied() {
    let base = vec![[0.0, 0.0, 0.0]];
    let mut set = BlendShapeSet::new(base).unwrap();
    set.add_target(MorphTarget {
        name: "d1".into(),
        indices: vec![0],
        deltas: vec![[1.0, 0.0, 0.0]],
        inbetweens: Vec::new(),
    })
    .unwrap();
    set.add_target(MorphTarget {
        name: "d2".into(),
        indices: vec![0],
        deltas: vec![[0.0, 1.0, 0.0]],
        inbetweens: Vec::new(),
    })
    .unwrap();
    set.add_corrective(Corrective {
        name: "c".into(),
        drivers: vec!["d1".into(), "d2".into()],
        target: MorphTarget {
            name: "c".into(),
            indices: vec![0],
            deltas: vec![[0.0, 0.0, 100.0]],
            inbetweens: Vec::new(),
        },
    })
    .unwrap();

    // d2 omitted (defaults to 0)
    let out_omitted = set.evaluate(&[("d1", 1.0)]).unwrap();
    assert_mesh_near(&out_omitted, &[[1.0, 0.0, 0.0]], 1e-6);

    // d2 explicitly 0.0
    let out_zero = set.evaluate(&[("d1", 1.0), ("d2", 0.0)]).unwrap();
    assert_mesh_near(&out_zero, &[[1.0, 0.0, 0.0]], 1e-6);
}

// 11. An unknown driver on add is rejected.
#[test]
fn unknown_driver_on_add_rejected() {
    let mut set = BlendShapeSet::new(sample_base()).unwrap();
    set.add_target(MorphTarget {
        name: "known".into(),
        indices: vec![0],
        deltas: vec![[1.0, 0.0, 0.0]],
        inbetweens: Vec::new(),
    })
    .unwrap();

    let err = set
        .add_corrective(Corrective {
            name: "bad_corr".into(),
            drivers: vec!["known".into(), "missing".into()],
            target: MorphTarget {
                name: "bad_corr".into(),
                indices: vec![0],
                deltas: vec![[0.0, 1.0, 0.0]],
                inbetweens: Vec::new(),
            },
        })
        .unwrap_err();
    assert_eq!(err, BlendShapeError::UnknownTarget);
}

// 12. An out-of-bounds index is rejected.
#[test]
fn out_of_bounds_index_rejected() {
    let mut set = BlendShapeSet::new(sample_base()).unwrap(); // 4 vertices: 0..=3
    let err = set
        .add_target(MorphTarget {
            name: "oob".into(),
            indices: vec![0, 4],
            deltas: vec![[1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            inbetweens: Vec::new(),
        })
        .unwrap_err();
    assert_eq!(err, BlendShapeError::InvalidIndices);
}

// 13. Unsorted indices are rejected.
#[test]
fn unsorted_indices_rejected() {
    let mut set = BlendShapeSet::new(sample_base()).unwrap();
    let err = set
        .add_target(MorphTarget {
            name: "unsorted".into(),
            indices: vec![2, 1],
            deltas: vec![[1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            inbetweens: Vec::new(),
        })
        .unwrap_err();
    assert_eq!(err, BlendShapeError::InvalidIndices);

    // Duplicate indices are also not strictly increasing
    let err_dup = set
        .add_target(MorphTarget {
            name: "dup_idx".into(),
            indices: vec![1, 1],
            deltas: vec![[1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            inbetweens: Vec::new(),
        })
        .unwrap_err();
    assert_eq!(err_dup, BlendShapeError::InvalidIndices);
}

// 14. A duplicate name is rejected.
#[test]
fn duplicate_name_rejected() {
    let mut set = BlendShapeSet::new(sample_base()).unwrap();
    set.add_target(MorphTarget {
        name: "blink".into(),
        indices: vec![0],
        deltas: vec![[0.0, -0.1, 0.0]],
        inbetweens: Vec::new(),
    })
    .unwrap();

    let err = set
        .add_target(MorphTarget {
            name: "blink".into(),
            indices: vec![1],
            deltas: vec![[0.0, -0.2, 0.0]],
            inbetweens: Vec::new(),
        })
        .unwrap_err();
    assert_eq!(err, BlendShapeError::DuplicateName);

    // Corrective reusing an existing target name is also rejected
    let err_corr = set
        .add_corrective(Corrective {
            name: "blink".into(),
            drivers: vec!["blink".into()],
            target: MorphTarget {
                name: "blink".into(),
                indices: vec![0],
                deltas: vec![[0.0, 0.1, 0.0]],
                inbetweens: Vec::new(),
            },
        })
        .unwrap_err();
    assert_eq!(err_corr, BlendShapeError::DuplicateName);
}

// 15. NaN weight is rejected.
#[test]
fn nan_weight_rejected() {
    let mut set = BlendShapeSet::new(sample_base()).unwrap();
    set.add_target(MorphTarget {
        name: "t".into(),
        indices: vec![0],
        deltas: vec![[1.0, 0.0, 0.0]],
        inbetweens: Vec::new(),
    })
    .unwrap();

    assert_eq!(
        set.evaluate(&[("t", f32::NAN)]).unwrap_err(),
        BlendShapeError::WeightOutOfRange
    );
    assert_eq!(
        set.evaluate(&[("t", f32::INFINITY)]).unwrap_err(),
        BlendShapeError::WeightOutOfRange
    );
    assert_eq!(
        set.evaluate(&[("t", f32::NEG_INFINITY)]).unwrap_err(),
        BlendShapeError::WeightOutOfRange
    );
}

// 16. Weight 3.0 is rejected.
#[test]
fn weight_three_rejected() {
    let mut set = BlendShapeSet::new(sample_base()).unwrap();
    set.add_target(MorphTarget {
        name: "t".into(),
        indices: vec![0],
        deltas: vec![[1.0, 0.0, 0.0]],
        inbetweens: Vec::new(),
    })
    .unwrap();

    assert_eq!(
        set.evaluate(&[("t", 3.0)]).unwrap_err(),
        BlendShapeError::WeightOutOfRange
    );
    assert_eq!(
        set.evaluate(&[("t", -1.5)]).unwrap_err(),
        BlendShapeError::WeightOutOfRange
    );
    // Boundary weights -1.0 and 2.0 are accepted
    assert!(set.evaluate(&[("t", -1.0)]).is_ok());
    assert!(set.evaluate(&[("t", 2.0)]).is_ok());
}

// 17. An unknown name in the weights is rejected.
#[test]
fn unknown_weight_name_rejected() {
    let mut set = BlendShapeSet::new(sample_base()).unwrap();
    set.add_target(MorphTarget {
        name: "smile".into(),
        indices: vec![0],
        deltas: vec![[1.0, 0.0, 0.0]],
        inbetweens: Vec::new(),
    })
    .unwrap();

    let err = set.evaluate(&[("frown", 0.5)]).unwrap_err();
    assert_eq!(err, BlendShapeError::UnknownTarget);
}

// 18. Mirror across x on a symmetric mesh produces the expected deltas.
#[test]
fn mirror_across_x_produces_expected_deltas() {
    let mut set = BlendShapeSet::new(symmetric_x_base()).unwrap();
    // Move left-side vertices 0 (-1,0,0), 3 (-0.5,0.5,0.25) and centerline vertex 2 (0,1,0)
    set.add_target(MorphTarget {
        name: "smile_l".into(),
        indices: vec![0, 2, 3],
        deltas: vec![[-0.2, 0.3, 0.1], [0.05, 0.1, 0.0], [-0.1, 0.25, 0.05]],
        inbetweens: vec![(
            0.5,
            vec![[-0.1, 0.2, 0.05], [0.025, 0.05, 0.0], [-0.05, 0.15, 0.02]],
        )],
    })
    .unwrap();

    let mirrored = set.mirror("smile_l", 0, "smile_r", 1e-5).unwrap();
    assert_eq!(mirrored.name, "smile_r");
    // 0 -> 1, 2 -> 2, 3 -> 4 (sorted strictly increasing)
    assert_eq!(mirrored.indices, vec![1, 2, 4]);
    assert_mesh_near(
        &mirrored.deltas,
        &[[0.2, 0.3, 0.1], [-0.05, 0.1, 0.0], [0.1, 0.25, 0.05]],
        1e-6,
    );
    assert_eq!(mirrored.inbetweens.len(), 1);
    assert!((mirrored.inbetweens[0].0 - 0.5).abs() <= 1e-6);
    assert_mesh_near(
        &mirrored.inbetweens[0].1,
        &[[0.1, 0.2, 0.05], [-0.025, 0.05, 0.0], [0.05, 0.15, 0.02]],
        1e-6,
    );

    // Adding the mirrored target back into the set and evaluating both yields a symmetric mesh
    set.add_target(mirrored).unwrap();
    let both = set.evaluate(&[("smile_l", 1.0), ("smile_r", 1.0)]).unwrap();
    assert_vec3_near(both[0], [-1.2, 0.3, 0.1], 1e-6);
    assert_vec3_near(both[1], [1.2, 0.3, 0.1], 1e-6);
    assert_vec3_near(both[2], [0.0, 1.2, 0.0], 1e-6);
    assert_vec3_near(both[3], [-0.6, 0.75, 0.3], 1e-6);
    assert_vec3_near(both[4], [0.6, 0.75, 0.3], 1e-6);
}

// 19. Mirror with no pair gives `MirrorFailed`.
#[test]
fn mirror_with_no_pair_fails() {
    let asymmetric_base = vec![[-1.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.5, 1.0, 0.0]];
    let mut set = BlendShapeSet::new(asymmetric_base).unwrap();
    set.add_target(MorphTarget {
        name: "bump".into(),
        indices: vec![2],
        deltas: vec![[0.1, 0.2, 0.0]],
        inbetweens: Vec::new(),
    })
    .unwrap();

    let err = set.mirror("bump", 0, "bump_r", 1e-4).unwrap_err();
    assert_eq!(err, BlendShapeError::MirrorFailed);
}

// 20. Axis 3 is rejected.
#[test]
fn mirror_axis_three_rejected() {
    let mut set = BlendShapeSet::new(symmetric_x_base()).unwrap();
    set.add_target(MorphTarget {
        name: "smile_l".into(),
        indices: vec![0],
        deltas: vec![[-0.1, 0.2, 0.0]],
        inbetweens: Vec::new(),
    })
    .unwrap();

    let err = set.mirror("smile_l", 3, "smile_r", 1e-4).unwrap_err();
    assert_eq!(err, BlendShapeError::MirrorFailed);
}

// 21. `target_names` is in insertion order.
#[test]
fn target_names_in_insertion_order() {
    let mut set = BlendShapeSet::new(sample_base()).unwrap();
    for name in ["zeta", "alpha", "mu", "beta"] {
        set.add_target(MorphTarget {
            name: name.into(),
            indices: vec![0],
            deltas: vec![[0.1, 0.0, 0.0]],
            inbetweens: Vec::new(),
        })
        .unwrap();
    }

    assert_eq!(set.target_names(), vec!["zeta", "alpha", "mu", "beta"]);
}

// 22. The result is deterministic.
#[test]
fn evaluation_and_mirror_are_deterministic() {
    let mut set = BlendShapeSet::new(symmetric_x_base()).unwrap();
    set.add_target(MorphTarget {
        name: "t1".into(),
        indices: vec![0, 2, 3],
        deltas: vec![
            [-0.123, 0.456, -0.789],
            [0.01, -0.02, 0.03],
            [0.2, 0.3, 0.4],
        ],
        inbetweens: vec![(
            0.4,
            vec![[-0.05, 0.2, -0.3], [0.0, -0.01, 0.01], [0.1, 0.1, 0.2]],
        )],
    })
    .unwrap();
    set.add_target(MorphTarget {
        name: "t2".into(),
        indices: vec![1, 3, 4],
        deltas: vec![[0.33, -0.22, 0.11], [-0.07, 0.08, -0.09], [0.5, 0.6, 0.7]],
        inbetweens: Vec::new(),
    })
    .unwrap();
    set.add_corrective(Corrective {
        name: "c12".into(),
        drivers: vec!["t1".into(), "t2".into()],
        target: MorphTarget {
            name: "c12".into(),
            indices: vec![2, 3],
            deltas: vec![[0.05, 0.05, 0.05], [-0.04, 0.03, -0.02]],
            inbetweens: Vec::new(),
        },
    })
    .unwrap();

    // Order of weights in the slice must not affect the result because targets are processed in insertion order.
    let run_a = set.evaluate(&[("t1", 0.73), ("t2", -0.41)]).unwrap();
    let run_b = set.evaluate(&[("t2", -0.41), ("t1", 0.73)]).unwrap();
    assert_eq!(run_a, run_b);

    let mirror_a = set.mirror("t1", 0, "t1_m", 1e-5).unwrap();
    let mirror_b = set.mirror("t1", 0, "t1_m", 1e-5).unwrap();
    assert_eq!(mirror_a, mirror_b);
}

// 23. A negative weight subtracts.
#[test]
fn negative_weight_subtracts() {
    let base = vec![[1.0, 2.0, 3.0]];
    let mut set = BlendShapeSet::new(base).unwrap();
    set.add_target(MorphTarget {
        name: "push".into(),
        indices: vec![0],
        deltas: vec![[0.5, -1.0, 2.0]],
        inbetweens: Vec::new(),
    })
    .unwrap();

    let out = set.evaluate(&[("push", -0.5)]).unwrap();
    assert_mesh_near(&out, &[[0.75, 2.5, 2.0]], 1e-6);

    let out_full_neg = set.evaluate(&[("push", -1.0)]).unwrap();
    assert_mesh_near(&out_full_neg, &[[0.5, 3.0, 1.0]], 1e-6);
}

// 24. An empty base is rejected.
#[test]
fn empty_base_rejected() {
    let err = BlendShapeSet::new(Vec::new()).unwrap_err();
    assert_eq!(err, BlendShapeError::Empty);

    let err_dense = MorphTarget::from_dense("empty", &[], &[], 1e-5).unwrap_err();
    assert_eq!(err_dense, BlendShapeError::Empty);
}

// 25. Additional fail-closed validation: in-between weights, lengths, non-finite inputs.
#[test]
fn invalid_inbetweens_and_non_finite_rejected() {
    // Non-finite base rejected
    assert_eq!(
        BlendShapeSet::new(vec![[0.0, f32::NAN, 0.0]]).unwrap_err(),
        BlendShapeError::NonFinite
    );
    assert_eq!(
        BlendShapeSet::new(vec![[f32::INFINITY, 0.0, 0.0]]).unwrap_err(),
        BlendShapeError::NonFinite
    );

    let mut set = BlendShapeSet::new(sample_base()).unwrap();

    // Length mismatch between indices and deltas
    assert_eq!(
        set.add_target(MorphTarget {
            name: "len_mismatch".into(),
            indices: vec![0, 1],
            deltas: vec![[1.0, 0.0, 0.0]],
            inbetweens: Vec::new(),
        })
        .unwrap_err(),
        BlendShapeError::LengthMismatch
    );

    // Non-finite delta
    assert_eq!(
        set.add_target(MorphTarget {
            name: "nan_delta".into(),
            indices: vec![0],
            deltas: vec![[0.0, f32::NAN, 0.0]],
            inbetweens: Vec::new(),
        })
        .unwrap_err(),
        BlendShapeError::NonFinite
    );

    // In-between weights at boundaries 0.0 or 1.0, NaN, unsorted, duplicate
    for bad_weights in [
        vec![0.0_f32],
        vec![1.0_f32],
        vec![-0.2_f32],
        vec![1.2_f32],
        vec![f32::NAN],
        vec![0.6_f32, 0.4_f32],
        vec![0.5_f32, 0.5_f32],
    ] {
        let inbetweens = bad_weights
            .into_iter()
            .map(|w| (w, vec![[0.1, 0.0, 0.0]]))
            .collect();
        assert_eq!(
            set.add_target(MorphTarget {
                name: "bad_ib".into(),
                indices: vec![0],
                deltas: vec![[1.0, 0.0, 0.0]],
                inbetweens,
            })
            .unwrap_err(),
            BlendShapeError::InvalidInbetween
        );
    }

    // In-between delta slice length mismatch
    assert_eq!(
        set.add_target(MorphTarget {
            name: "bad_ib_len".into(),
            indices: vec![0, 1],
            deltas: vec![[1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            inbetweens: vec![(0.5, vec![[0.5, 0.0, 0.0]])],
        })
        .unwrap_err(),
        BlendShapeError::LengthMismatch
    );

    // In-between non-finite delta
    assert_eq!(
        set.add_target(MorphTarget {
            name: "bad_ib_nan".into(),
            indices: vec![0],
            deltas: vec![[1.0, 0.0, 0.0]],
            inbetweens: vec![(0.5, vec![[f32::NEG_INFINITY, 0.0, 0.0]])],
        })
        .unwrap_err(),
        BlendShapeError::NonFinite
    );
}

// 26. Multiple in-betweens piecewise-linear across every segment and extrapolation.
#[test]
fn multiple_inbetweens_piecewise_linear() {
    let mut set = BlendShapeSet::new(vec![[0.0, 0.0, 0.0]]).unwrap();
    set.add_target(MorphTarget {
        name: "multi".into(),
        indices: vec![0],
        deltas: vec![[4.0, 0.0, 0.0]],
        inbetweens: vec![(0.25, vec![[1.0, 2.0, 0.0]]), (0.75, vec![[3.0, 1.0, 0.0]])],
    })
    .unwrap();

    // Segment [0, 0.25] midpoint at w = 0.125
    assert_mesh_near(
        &set.evaluate(&[("multi", 0.125)]).unwrap(),
        &[[0.5, 1.0, 0.0]],
        1e-6,
    );
    // Exact knot 0.25
    assert_mesh_near(
        &set.evaluate(&[("multi", 0.25)]).unwrap(),
        &[[1.0, 2.0, 0.0]],
        1e-6,
    );
    // Segment [0.25, 0.75] midpoint at w = 0.5
    assert_mesh_near(
        &set.evaluate(&[("multi", 0.5)]).unwrap(),
        &[[2.0, 1.5, 0.0]],
        1e-6,
    );
    // Exact knot 0.75
    assert_mesh_near(
        &set.evaluate(&[("multi", 0.75)]).unwrap(),
        &[[3.0, 1.0, 0.0]],
        1e-6,
    );
    // Segment [0.75, 1.0] midpoint at w = 0.875
    assert_mesh_near(
        &set.evaluate(&[("multi", 0.875)]).unwrap(),
        &[[3.5, 0.5, 0.0]],
        1e-6,
    );
    // Exact knot 1.0
    assert_mesh_near(
        &set.evaluate(&[("multi", 1.0)]).unwrap(),
        &[[4.0, 0.0, 0.0]],
        1e-6,
    );
    // Extrapolation past 1.0 (w = 1.25 -> t = 2.0 on [0.75, 1.0]): [3,1,0] + 2*([4,0,0]-[3,1,0]) = [5,-1,0]
    assert_mesh_near(
        &set.evaluate(&[("multi", 1.25)]).unwrap(),
        &[[5.0, -1.0, 0.0]],
        1e-6,
    );
    // Negative extrapolation (w = -0.25 -> t = -1.0 on [0, 0.25]): [-1, -2, 0]
    assert_mesh_near(
        &set.evaluate(&[("multi", -0.25)]).unwrap(),
        &[[-1.0, -2.0, 0.0]],
        1e-6,
    );
}

// 27. Mirror across Y and Z axes, tolerance edges, and unknown target on mirror.
#[test]
fn mirror_y_z_and_error_cases() {
    // Symmetric across Y (axis = 1)
    let base_y = vec![[1.0, -2.0, 0.5], [1.0, 2.0, 0.5]];
    let mut set_y = BlendShapeSet::new(base_y).unwrap();
    set_y
        .add_target(MorphTarget {
            name: "lower".into(),
            indices: vec![0],
            deltas: vec![[0.2, -0.4, 0.1]],
            inbetweens: Vec::new(),
        })
        .unwrap();

    let upper = set_y.mirror("lower", 1, "upper", 0.0).unwrap();
    assert_eq!(upper.indices, vec![1]);
    assert_mesh_near(&upper.deltas, &[[0.2, 0.4, 0.1]], 1e-6);

    // Unknown target on mirror
    assert_eq!(
        set_y.mirror("nope", 1, "x", 1e-4).unwrap_err(),
        BlendShapeError::UnknownTarget
    );
    // Non-finite tolerance on mirror
    assert_eq!(
        set_y.mirror("lower", 1, "x", f32::NAN).unwrap_err(),
        BlendShapeError::NonFinite
    );
    // Negative tolerance on mirror
    assert_eq!(
        set_y.mirror("lower", 1, "x", -0.01).unwrap_err(),
        BlendShapeError::MirrorFailed
    );

    // Symmetric across Z (axis = 2) with slight perturbation within tolerance
    let base_z = vec![[0.0, 1.0, -1.0], [0.0, 1.0, 1.0005]];
    let mut set_z = BlendShapeSet::new(base_z).unwrap();
    set_z
        .add_target(MorphTarget {
            name: "back".into(),
            indices: vec![0],
            deltas: vec![[0.1, 0.2, -0.3]],
            inbetweens: Vec::new(),
        })
        .unwrap();

    // Fails when tolerance is too tight
    assert_eq!(
        set_z.mirror("back", 2, "front", 1e-4).unwrap_err(),
        BlendShapeError::MirrorFailed
    );
    // Succeeds when tolerance covers 0.0005
    let front = set_z.mirror("back", 2, "front", 1e-3).unwrap();
    assert_eq!(front.indices, vec![1]);
    assert_mesh_near(&front.deltas, &[[0.1, 0.2, 0.3]], 1e-6);
}

// 28. `from_dense` validation, duplicate weights, empty corrective drivers, f64 stability, and error Display.
#[test]
fn extra_fail_closed_and_f64_stability() {
    // from_dense length mismatch, non-finite inputs, non-finite epsilon, f32 delta overflow
    assert_eq!(
        MorphTarget::from_dense("m", &[[0.0, 0.0, 0.0]], &[], 0.0).unwrap_err(),
        BlendShapeError::LengthMismatch
    );
    assert_eq!(
        MorphTarget::from_dense("m", &[[f32::NAN, 0.0, 0.0]], &[[0.0, 0.0, 0.0]], 0.0).unwrap_err(),
        BlendShapeError::NonFinite
    );
    assert_eq!(
        MorphTarget::from_dense("m", &[[0.0, 0.0, 0.0]], &[[0.0, 0.0, 0.0]], f32::NAN).unwrap_err(),
        BlendShapeError::NonFinite
    );
    assert_eq!(
        MorphTarget::from_dense("m", &[[-3.0e38, 0.0, 0.0]], &[[3.0e38, 0.0, 0.0]], 0.0)
            .unwrap_err(),
        BlendShapeError::NonFinite
    );

    // f64 accumulation cancels large opposite deltas accurately without catastrophic f32 loss
    let mut set = BlendShapeSet::new(vec![[1.0e7, 0.0, 0.0]]).unwrap();
    set.add_target(MorphTarget {
        name: "pos".into(),
        indices: vec![0],
        deltas: vec![[1.0e7, 0.0, 0.0]],
        inbetweens: Vec::new(),
    })
    .unwrap();
    set.add_target(MorphTarget {
        name: "neg".into(),
        indices: vec![0],
        deltas: vec![[-1.0e7, 0.0, 0.0]],
        inbetweens: Vec::new(),
    })
    .unwrap();
    set.add_target(MorphTarget {
        name: "fine".into(),
        indices: vec![0],
        deltas: vec![[0.5, 0.0, 0.0]],
        inbetweens: Vec::new(),
    })
    .unwrap();

    // Duplicate weight entry rejected
    assert_eq!(
        set.evaluate(&[("pos", 1.0), ("pos", 0.5)]).unwrap_err(),
        BlendShapeError::DuplicateName
    );

    // Empty corrective driver list rejected
    assert_eq!(
        set.add_corrective(Corrective {
            name: "empty_drivers".into(),
            drivers: Vec::new(),
            target: MorphTarget {
                name: "empty_drivers".into(),
                indices: vec![0],
                deltas: vec![[1.0, 0.0, 0.0]],
                inbetweens: Vec::new(),
            },
        })
        .unwrap_err(),
        BlendShapeError::Empty
    );

    // Large cancellation + fine offset stays accurate in f64
    let out = set
        .evaluate(&[("pos", 1.0), ("fine", 1.0), ("neg", 1.0)])
        .unwrap();
    assert_mesh_near(&out, &[[1.0e7 + 0.5, 0.0, 0.0]], 1.0);

    // Overflow in evaluation fails closed with NonFinite
    let mut big = BlendShapeSet::new(vec![[3.0e38, 0.0, 0.0]]).unwrap();
    big.add_target(MorphTarget {
        name: "huge".into(),
        indices: vec![0],
        deltas: vec![[3.0e38, 0.0, 0.0]],
        inbetweens: Vec::new(),
    })
    .unwrap();
    assert_eq!(
        big.evaluate(&[("huge", 1.0)]).unwrap_err(),
        BlendShapeError::NonFinite
    );

    // Display and std::error::Error smoke check on all variants
    let all_errors = [
        BlendShapeError::Empty,
        BlendShapeError::NonFinite,
        BlendShapeError::InvalidIndices,
        BlendShapeError::LengthMismatch,
        BlendShapeError::DuplicateName,
        BlendShapeError::UnknownTarget,
        BlendShapeError::WeightOutOfRange,
        BlendShapeError::InvalidInbetween,
        BlendShapeError::MirrorFailed,
    ];
    for err in all_errors {
        let msg = err.to_string();
        assert!(!msg.is_empty());
        let dyn_err: &dyn std::error::Error = &err;
        assert!(dyn_err.source().is_none());
    }
}
