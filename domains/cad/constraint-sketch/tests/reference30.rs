use constraint_sketch::constraint::Constraint;
use constraint_sketch::dof::{Status, analyse, analyse_at};
use constraint_sketch::format::parse_sketch;
use constraint_sketch::solve::{SolveError, SolveOptions, solve};

const FIXTURE: &str = include_str!("fixtures/sketch30_v1.txt");
const POSITION_TOLERANCE: f64 = 1e-9;

fn options() -> SolveOptions {
    SolveOptions {
        max_iterations: 64,
        residual_tolerance: 1e-12,
        rank_tolerance: 1e-12,
    }
}

#[test]
fn solve_30_constraint_reference_converges() {
    let sketch = parse_sketch(FIXTURE).expect("valid reference fixture");
    assert_eq!(sketch.targets.len(), 15);
    assert_eq!(sketch.start.len(), 15);
    assert_eq!(sketch.constraints.len(), 30);
    for constraint in &sketch.constraints[..3] {
        assert!(matches!(constraint, Constraint::Fix { .. }));
    }
    assert!(
        sketch.start.iter().zip(&sketch.targets).any(|(a, b)| {
            (a.x - b.x).abs() > 0.05 || (a.y - b.y).abs() > 0.05
        }),
        "reference start must be perturbed"
    );
    let mut points = sketch.start.clone();
    assert_eq!(solve(&mut points, &sketch.constraints, options()), Ok(()));
    for (p, (point, target)) in points.iter().zip(&sketch.targets).enumerate() {
        for (coord, actual, expected) in
            [("x", point.x, target.x), ("y", point.y, target.y)]
        {
            let difference = (actual - expected).abs();
            assert!(
                actual.is_finite() && difference <= POSITION_TOLERANCE,
                "point {p} coord {coord} off={difference:e}"
            );
        }
    }
    let mut max_residual = 0.0_f64;
    for residual in sketch.constraints.iter().flat_map(|c| c.residual(&points)) {
        assert!(residual.is_finite(), "nonfinite residual");
        max_residual = max_residual.max(residual.abs());
    }
    assert!(
        max_residual <= options().residual_tolerance,
        "max residual={max_residual:e}"
    );
}

#[test]
fn reference30_is_fully_constrained_at_the_solution() {
    let sketch = parse_sketch(FIXTURE).expect("valid reference fixture");
    let reference = analyse(&sketch).expect("reference analysis");
    assert_eq!(reference.status, Status::FullyConstrained);
    assert_eq!(reference.unknowns, 30);
    assert_eq!(reference.equations, 30);
    assert_eq!(reference.rank, 30);
    assert_eq!(reference.dof, 0);
    assert!(reference.redundant.is_empty());
    let mut points = sketch.start.clone();
    assert_eq!(solve(&mut points, &sketch.constraints, options()), Ok(()));
    let solved = analyse_at(&points, &sketch.constraints).expect("solved analysis");
    assert_eq!(solved.status, reference.status);
    assert_eq!(solved.rank, reference.rank);
    assert_eq!(solved.dof, reference.dof);
}

#[test]
fn reference30_distinguishes_free_translation_redundancy_and_conflict() {
    let sketch = parse_sketch(FIXTURE).unwrap();
    let mut points = sketch.start.clone();

    // Removing the only x anchor leaves global horizontal translation free.
    let unanchored = &sketch.constraints[1..];
    let free = analyse_at(&sketch.targets, unanchored).unwrap();
    assert_eq!(free.status, Status::Underconstrained);
    assert_eq!((free.equations, free.rank, free.dof), (29, 29, 1));
    assert!(free.redundant.is_empty());
    assert_eq!(
        solve(&mut points, unanchored, options()),
        Err(SolveError::RankDeficient)
    );
    assert_eq!(points, sketch.start);

    // A second dimension on the first segment adds no rank. Length 5 is
    // consistent with the original, but length 6 must fail transactionally.
    for distance in [5.0, 6.0] {
        let mut constraints = sketch.constraints.clone();
        constraints.push(Constraint::Distance {
            a: 0,
            b: 1,
            distance,
        });
        let extra = analyse_at(&sketch.targets, &constraints).unwrap();
        assert_eq!(extra.status, Status::Overconstrained);
        assert_eq!((extra.equations, extra.rank, extra.dof), (31, 30, 0));
        assert_eq!(extra.redundant, [30]);
        assert!((extra.residual_inf - (distance - 5.0)).abs() <= 1e-12);
        let mut points = sketch.start.clone();
        let result = solve(&mut points, &constraints, options());
        if distance == 5.0 {
            assert_eq!(result, Ok(()));
            assert!(analyse_at(&points, &constraints).unwrap().residual_inf <= 1e-12);
            for (point, target) in points.iter().zip(&sketch.targets) {
                assert!((point.x - target.x).abs() <= POSITION_TOLERANCE);
                assert!((point.y - target.y).abs() <= POSITION_TOLERANCE);
            }
        } else {
            assert_eq!(result, Err(SolveError::DidNotConverge));
            assert_eq!(points, sketch.start);
        }
    }
}
