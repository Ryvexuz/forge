use constraint_sketch::constraint::{Axis, Constraint};
use constraint_sketch::diagnose::{
    ConstraintResidual, DiagnoseError, conflicting_constraints, redundant_constraints,
    residual_report,
};
use constraint_sketch::dof::{self, analyse_at};
use constraint_sketch::geom::Point;

fn fix(point: usize, axis: Axis, value: f64) -> Constraint {
    Constraint::Fix { point, axis, value }
}

fn distance(a: usize, b: usize, distance: f64) -> Constraint {
    Constraint::Distance { a, b, distance }
}

fn triangle() -> (Vec<Point>, Vec<Constraint>) {
    (
        vec![
            Point { x: 0.0, y: 0.0 },
            Point { x: 3.0, y: 0.0 },
            Point { x: 0.0, y: 4.0 },
        ],
        vec![
            fix(0, Axis::X, 0.0),
            fix(0, Axis::Y, 0.0),
            fix(1, Axis::Y, 0.0),
            distance(0, 1, 3.0),
            distance(0, 2, 4.0),
            distance(1, 2, 5.0),
        ],
    )
}

#[test]
fn fully_satisfied_sketch_has_zero_residuals() {
    let (points, constraints) = triangle();
    let report = residual_report(&points, &constraints).unwrap();
    assert_eq!(report.len(), constraints.len());
    for (expected_index, entry) in report.iter().enumerate() {
        assert_eq!(entry.index, expected_index);
        assert_eq!(entry.norm, 0.0);
        assert_eq!(entry.max_abs, 0.0);
    }
}

#[test]
fn single_violated_distance_ranks_first() {
    let (points, mut constraints) = triangle();
    constraints[4] = distance(0, 2, 6.5);
    let report = residual_report(&points, &constraints).unwrap();
    assert_eq!(report[0].index, 4);
    assert!((report[0].norm - 2.5).abs() < 1e-12);
    assert!((report[0].max_abs - 2.5).abs() < 1e-12);
    for entry in &report[1..] {
        assert_eq!(entry.norm, 0.0);
        assert_eq!(entry.max_abs, 0.0);
    }
}

#[test]
fn multiple_violated_constraints_sorted_descending() {
    let (points, mut constraints) = triangle();
    constraints[0] = fix(0, Axis::X, 0.5); // |r| = 0.5
    constraints[3] = distance(0, 1, 6.0); // |r| = 3.0
    constraints[5] = distance(1, 2, 3.5); // |r| = 1.5

    let report = residual_report(&points, &constraints).unwrap();
    let indices: Vec<usize> = report.iter().map(|r| r.index).collect();
    assert_eq!(indices, vec![3, 5, 0, 1, 2, 4]);
    assert!((report[0].norm - 3.0).abs() < 1e-12);
    assert!((report[1].norm - 1.5).abs() < 1e-12);
    assert!((report[2].norm - 0.5).abs() < 1e-12);
}

#[test]
fn residual_report_ties_broken_by_ascending_index() {
    let points = vec![
        Point { x: 0.0, y: 0.0 },
        Point { x: 2.0, y: 0.0 },
        Point { x: 0.0, y: 2.0 },
    ];
    let constraints = vec![
        fix(0, Axis::X, 1.0), // |r| = 1.0
        fix(0, Axis::Y, 0.0), // |r| = 0.0
        distance(0, 1, 3.0),  // |r| = 1.0
        distance(0, 2, 1.0),  // |r| = 1.0
        fix(1, Axis::Y, 0.0), // |r| = 0.0
    ];

    let report = residual_report(&points, &constraints).unwrap();
    assert_eq!(
        report,
        vec![
            ConstraintResidual {
                index: 0,
                norm: 1.0,
                max_abs: 1.0,
            },
            ConstraintResidual {
                index: 2,
                norm: 1.0,
                max_abs: 1.0,
            },
            ConstraintResidual {
                index: 3,
                norm: 1.0,
                max_abs: 1.0,
            },
            ConstraintResidual {
                index: 1,
                norm: 0.0,
                max_abs: 0.0,
            },
            ConstraintResidual {
                index: 4,
                norm: 0.0,
                max_abs: 0.0,
            },
        ]
    );
}

#[test]
fn coincident_residual_reports_euclidean_norm_and_max_abs() {
    let points = vec![Point { x: 0.0, y: 0.0 }, Point { x: 3.0, y: 4.0 }];
    let constraints = vec![Constraint::Coincident { a: 0, b: 1 }];
    let report = residual_report(&points, &constraints).unwrap();
    assert_eq!(report.len(), 1);
    assert_eq!(report[0].index, 0);
    assert!((report[0].norm - 5.0).abs() < 1e-12);
    assert!((report[0].max_abs - 4.0).abs() < 1e-12);
}

#[test]
fn residual_report_covers_all_constraint_variants() {
    let points = vec![
        Point { x: 0.0, y: 0.0 },
        Point { x: 2.0, y: 0.0 },
        Point { x: 2.0, y: 2.0 },
        Point { x: 0.0, y: 2.0 },
    ];
    let constraints = vec![
        Constraint::Coincident { a: 0, b: 0 },
        distance(0, 1, 2.0),
        Constraint::Angle {
            a: 0,
            b: 1,
            c: 1,
            d: 2,
            angle: std::f64::consts::FRAC_PI_2,
        },
        Constraint::Parallel {
            a: 0,
            b: 1,
            c: 3,
            d: 2,
        },
        Constraint::Tangent {
            start: 0,
            contact: 1,
            center: 2,
        },
        fix(3, Axis::Y, 2.0),
    ];
    let report = residual_report(&points, &constraints).unwrap();
    assert_eq!(report.len(), 6);
    for entry in &report {
        assert!(entry.norm < 1e-12);
        assert!(entry.max_abs < 1e-12);
    }
}

#[test]
fn redundant_constraints_none_for_fully_constrained_sketch() {
    let (points, constraints) = triangle();
    assert_eq!(
        redundant_constraints(&points, &constraints, dof::RANK_TOLERANCE),
        Ok(vec![])
    );
    assert_eq!(
        conflicting_constraints(&points, &constraints, 1e-9),
        Ok(vec![])
    );
}

#[test]
fn redundant_constraints_none_for_underconstrained_sketch() {
    let (points, mut constraints) = triangle();
    constraints.remove(2);
    assert_eq!(
        redundant_constraints(&points, &constraints, dof::RANK_TOLERANCE),
        Ok(vec![])
    );
    assert_eq!(
        conflicting_constraints(&points, &constraints, 1e-9),
        Ok(vec![])
    );
}

#[test]
fn duplicated_constraint_flagged_redundant_but_not_conflicting() {
    let (points, mut constraints) = triangle();
    constraints.push(distance(0, 1, 3.0));
    assert_eq!(
        redundant_constraints(&points, &constraints, dof::RANK_TOLERANCE),
        Ok(vec![6])
    );
    assert_eq!(
        conflicting_constraints(&points, &constraints, 1e-9),
        Ok(vec![])
    );
}

#[test]
fn contradicting_duplicate_flagged_redundant_and_conflicting() {
    let (points, mut constraints) = triangle();
    constraints.push(distance(0, 1, 4.5));
    assert_eq!(
        redundant_constraints(&points, &constraints, dof::RANK_TOLERANCE),
        Ok(vec![6])
    );
    assert_eq!(
        conflicting_constraints(&points, &constraints, 1e-9),
        Ok(vec![6])
    );
}

#[test]
fn greedy_index_order_flags_later_duplicate() {
    let (points, mut constraints) = triangle();
    // Inserting a duplicate Distance(0, 2, 4.0) at index 3 shifts the original to index 5.
    constraints.insert(3, distance(0, 2, 4.0));
    assert_eq!(
        redundant_constraints(&points, &constraints, dof::RANK_TOLERANCE),
        Ok(vec![5])
    );
}

#[test]
fn multiple_redundant_only_violated_ones_are_conflicting() {
    let (points, mut constraints) = triangle();
    constraints.push(distance(0, 1, 3.0)); // index 6: consistent duplicate
    constraints.push(distance(0, 2, 5.0)); // index 7: conflicting duplicate (residual 1.0)
    constraints.push(fix(0, Axis::X, 0.0)); // index 8: consistent duplicate
    constraints.push(fix(1, Axis::Y, 2.0)); // index 9: conflicting duplicate (residual 2.0)

    assert_eq!(
        redundant_constraints(&points, &constraints, dof::RANK_TOLERANCE),
        Ok(vec![6, 7, 8, 9])
    );
    assert_eq!(
        conflicting_constraints(&points, &constraints, 1e-9),
        Ok(vec![7, 9])
    );
}

#[test]
fn redundant_constraints_matches_dof_analysis_at_rank_tolerance() {
    // Collinear singular configuration from dof tests.
    let points = vec![
        Point { x: 0.0, y: 0.0 },
        Point { x: 3.0, y: 0.0 },
        Point { x: 1.5, y: 0.0 },
    ];
    let constraints = vec![
        fix(0, Axis::X, 0.0),
        fix(0, Axis::Y, 0.0),
        distance(0, 1, 3.0),
        distance(0, 2, 4.0),
        distance(1, 2, 5.0),
    ];
    let analysis = analyse_at(&points, &constraints).unwrap();
    let redundant = redundant_constraints(&points, &constraints, dof::RANK_TOLERANCE).unwrap();
    assert_eq!(redundant, analysis.redundant);
    assert_eq!(redundant, vec![4]);
    assert_eq!(
        conflicting_constraints(&points, &constraints, 1e-9),
        Ok(vec![4])
    );
}

#[test]
fn near_redundant_sensitivity_to_tolerance() {
    let eps = 1e-6_f64;
    let points = vec![Point { x: 0.0, y: 0.0 }, Point { x: eps, y: 1.0 }];
    let constraints = vec![
        fix(0, Axis::X, 0.0),
        fix(0, Axis::Y, 0.0),
        fix(1, Axis::Y, 1.0),
        distance(0, 1, eps.hypot(1.0)),
    ];
    assert_eq!(
        redundant_constraints(&points, &constraints, 1e-9),
        Ok(vec![])
    );
    assert_eq!(
        redundant_constraints(&points, &constraints, 1e-3),
        Ok(vec![3])
    );
}

#[test]
fn self_coincident_zero_rows_flagged_redundant_and_not_conflicting() {
    let points = vec![Point { x: 1.0, y: 2.0 }];
    let constraints = vec![
        Constraint::Coincident { a: 0, b: 0 },
        fix(0, Axis::X, 1.0),
        fix(0, Axis::Y, 2.0),
    ];
    assert_eq!(
        redundant_constraints(&points, &constraints, dof::RANK_TOLERANCE),
        Ok(vec![0])
    );
    assert_eq!(
        conflicting_constraints(&points, &constraints, 1e-9),
        Ok(vec![])
    );
}

#[test]
fn partial_coincident_redundancy_and_conflict() {
    let points = vec![Point { x: 0.0, y: 0.0 }, Point { x: 2.0, y: 0.0 }];
    let constraints = vec![
        fix(0, Axis::X, 0.0),
        fix(0, Axis::Y, 0.0),
        fix(1, Axis::X, 2.0),
        Constraint::Coincident { a: 0, b: 1 }, // x0-x1 is redundant & violated; y0-y1 adds rank
        fix(1, Axis::Y, 0.0),                  // redundant because Coincident already pinned y1
    ];
    assert_eq!(
        redundant_constraints(&points, &constraints, dof::RANK_TOLERANCE),
        Ok(vec![3, 4])
    );
    assert_eq!(
        conflicting_constraints(&points, &constraints, 1e-9),
        Ok(vec![3])
    );
}

#[test]
fn conflicting_constraints_respects_residual_tol_boundary() {
    let (points, mut constraints) = triangle();
    constraints.push(distance(0, 1, 3.5)); // residual = 0.5
    assert_eq!(
        conflicting_constraints(&points, &constraints, 0.49),
        Ok(vec![6])
    );
    assert_eq!(
        conflicting_constraints(&points, &constraints, 0.5),
        Ok(vec![])
    );
    assert_eq!(
        conflicting_constraints(&points, &constraints, 1.0),
        Ok(vec![])
    );
}

#[test]
fn empty_constraints_and_empty_points_handled() {
    let (points, _) = triangle();
    assert_eq!(residual_report(&points, &[]), Ok(vec![]));
    assert_eq!(
        redundant_constraints(&points, &[], dof::RANK_TOLERANCE),
        Ok(vec![])
    );
    assert_eq!(conflicting_constraints(&points, &[], 1e-9), Ok(vec![]));

    assert_eq!(residual_report(&[], &[]), Ok(vec![]));
    assert_eq!(
        redundant_constraints(&[], &[], dof::RANK_TOLERANCE),
        Ok(vec![])
    );
    assert_eq!(conflicting_constraints(&[], &[], 1e-9), Ok(vec![]));
}

#[test]
fn nan_and_infinite_points_return_non_finite_point_index() {
    let cases = [
        (
            vec![Point {
                x: f64::NAN,
                y: 0.0,
            }],
            0,
        ),
        (
            vec![
                Point { x: 1.0, y: 2.0 },
                Point {
                    x: 0.0,
                    y: f64::NAN,
                },
            ],
            1,
        ),
        (
            vec![
                Point { x: 0.0, y: 0.0 },
                Point { x: 1.0, y: 1.0 },
                Point {
                    x: f64::INFINITY,
                    y: 0.0,
                },
            ],
            2,
        ),
        (
            vec![
                Point { x: 0.0, y: 0.0 },
                Point {
                    x: 0.0,
                    y: f64::NEG_INFINITY,
                },
            ],
            1,
        ),
    ];

    for (points, expected_idx) in cases {
        assert_eq!(
            residual_report(&points, &[]),
            Err(DiagnoseError::NonFinitePoint(expected_idx))
        );
        assert_eq!(
            redundant_constraints(&points, &[], 1e-12),
            Err(DiagnoseError::NonFinitePoint(expected_idx))
        );
        assert_eq!(
            conflicting_constraints(&points, &[], 1e-9),
            Err(DiagnoseError::NonFinitePoint(expected_idx))
        );
    }
}

#[test]
fn bad_tolerance_rejected_by_redundant_and_conflicting() {
    let (points, constraints) = triangle();
    for bad in [0.0, -1e-12, -1.0, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(
            redundant_constraints(&points, &constraints, bad),
            Err(DiagnoseError::BadTolerance(bad))
        );
        assert_eq!(
            conflicting_constraints(&points, &constraints, bad),
            Err(DiagnoseError::BadTolerance(bad))
        );
    }
    assert!(matches!(
        redundant_constraints(&points, &constraints, f64::NAN),
        Err(DiagnoseError::BadTolerance(v)) if v.is_nan()
    ));
    assert!(matches!(
        conflicting_constraints(&points, &constraints, f64::NAN),
        Err(DiagnoseError::BadTolerance(v)) if v.is_nan()
    ));
    // Relative rank tolerance must be strictly less than 1.0.
    for bad_rank in [1.0, 1.5] {
        assert_eq!(
            redundant_constraints(&points, &constraints, bad_rank),
            Err(DiagnoseError::BadTolerance(bad_rank))
        );
    }
    // Absolute residual tolerance >= 1.0 is valid for conflicting_constraints.
    assert_eq!(
        conflicting_constraints(&points, &constraints, 2.0),
        Ok(vec![])
    );
}

#[test]
fn out_of_bounds_point_indices_fail_closed_for_all_variants() {
    let points = vec![Point { x: 0.0, y: 0.0 }, Point { x: 1.0, y: 0.0 }];
    let invalid_constraints = [
        Constraint::Coincident { a: 0, b: 2 },
        Constraint::Coincident { a: 5, b: 0 },
        distance(0, 2, 1.0),
        Constraint::Angle {
            a: 0,
            b: 1,
            c: 0,
            d: 2,
            angle: 0.0,
        },
        Constraint::Parallel {
            a: 0,
            b: 1,
            c: 2,
            d: 1,
        },
        Constraint::Tangent {
            start: 0,
            contact: 1,
            center: 2,
        },
        fix(2, Axis::X, 0.0),
        fix(usize::MAX, Axis::Y, 0.0),
    ];

    for constraint in invalid_constraints {
        assert!(matches!(
            residual_report(&points, &[constraint]),
            Err(DiagnoseError::Dof(_))
        ));
        assert!(matches!(
            redundant_constraints(&points, &[constraint], 1e-12),
            Err(DiagnoseError::Dof(_))
        ));
        assert!(matches!(
            conflicting_constraints(&points, &[constraint], 1e-9),
            Err(DiagnoseError::Dof(_))
        ));
    }

    // Non-empty constraint with empty point slice must also fail closed.
    assert!(matches!(
        residual_report(&[], &[fix(0, Axis::X, 0.0)]),
        Err(DiagnoseError::Dof(_))
    ));
}

#[test]
fn invalid_constraint_domain_values_fail_closed() {
    let p0 = Point { x: 0.0, y: 0.0 };
    let p1 = Point { x: 1.0, y: 0.0 };
    let cases: Vec<(Vec<Point>, Vec<Constraint>)> = vec![
        // Negative distance
        (vec![p0, p1], vec![distance(0, 1, -1.0)]),
        // NaN distance
        (vec![p0, p1], vec![distance(0, 1, f64::NAN)]),
        // Degenerate zero-length distance direction
        (vec![p0, p0], vec![distance(0, 1, 1.0)]),
        // Out-of-range angle (> pi)
        (
            vec![p0, p1, Point { x: 0.0, y: 1.0 }],
            vec![Constraint::Angle {
                a: 0,
                b: 1,
                c: 0,
                d: 2,
                angle: 4.0,
            }],
        ),
        // NaN fix target
        (vec![p0], vec![fix(0, Axis::X, f64::NAN)]),
        // Coordinate exceeding 1e100 domain limit
        (vec![Point { x: 1e101, y: 0.0 }], vec![]),
        // Degenerate tangent radius
        (
            vec![p0, p1, p1],
            vec![Constraint::Tangent {
                start: 0,
                contact: 1,
                center: 2,
            }],
        ),
    ];

    for (points, constraints) in cases {
        assert!(matches!(
            residual_report(&points, &constraints),
            Err(DiagnoseError::Dof(_))
        ));
        assert!(matches!(
            redundant_constraints(&points, &constraints, 1e-12),
            Err(DiagnoseError::Dof(_))
        ));
        assert!(matches!(
            conflicting_constraints(&points, &constraints, 1e-9),
            Err(DiagnoseError::Dof(_))
        ));
    }
}

#[test]
fn ordering_is_deterministic_across_repeated_calls() {
    let (points, mut constraints) = triangle();
    constraints.push(distance(0, 1, 4.0)); // index 6, r = 1.0
    constraints.push(distance(0, 2, 5.0)); // index 7, r = 1.0
    constraints.push(distance(1, 2, 5.0)); // index 8, r = 0.0
    constraints.push(fix(0, Axis::X, 1.0)); // index 9, r = 1.0

    let baseline_report = residual_report(&points, &constraints).unwrap();
    let baseline_redundant =
        redundant_constraints(&points, &constraints, dof::RANK_TOLERANCE).unwrap();
    let baseline_conflicting = conflicting_constraints(&points, &constraints, 1e-9).unwrap();

    for _ in 0..16 {
        assert_eq!(
            residual_report(&points, &constraints).unwrap(),
            baseline_report
        );
        assert_eq!(
            redundant_constraints(&points, &constraints, dof::RANK_TOLERANCE).unwrap(),
            baseline_redundant
        );
        assert_eq!(
            conflicting_constraints(&points, &constraints, 1e-9).unwrap(),
            baseline_conflicting
        );
    }

    assert_eq!(baseline_redundant, vec![6, 7, 8, 9]);
    assert_eq!(baseline_conflicting, vec![6, 7, 9]);
    assert_eq!(
        baseline_report
            .iter()
            .take(3)
            .map(|r| r.index)
            .collect::<Vec<_>>(),
        vec![6, 7, 9]
    );
}

#[test]
fn scale_invariance_of_redundancy_detection() {
    for scale in [1e-50_f64, 1.0, 1e50] {
        let points = vec![
            Point { x: 0.0, y: 0.0 },
            Point {
                x: 3.0 * scale,
                y: 0.0,
            },
            Point {
                x: 0.0,
                y: 4.0 * scale,
            },
        ];
        let constraints = vec![
            fix(0, Axis::X, 0.0),
            fix(0, Axis::Y, 0.0),
            fix(1, Axis::Y, 0.0),
            distance(0, 1, 3.0 * scale),
            distance(0, 2, 4.0 * scale),
            distance(1, 2, 5.0 * scale),
            distance(0, 1, 3.0 * scale),
        ];
        assert_eq!(
            redundant_constraints(&points, &constraints, dof::RANK_TOLERANCE),
            Ok(vec![6])
        );
    }
}

#[test]
fn diagnose_error_display_and_error_trait() {
    let errors: Vec<DiagnoseError> = vec![
        DiagnoseError::NonFinitePoint(3),
        DiagnoseError::BadTolerance(-0.5),
        DiagnoseError::Dof("index out of bounds".to_owned()),
    ];
    for err in errors {
        let rendered = err.to_string();
        assert!(!rendered.is_empty());
        let as_std_err: &dyn std::error::Error = &err;
        assert!(as_std_err.source().is_none());
    }
}
