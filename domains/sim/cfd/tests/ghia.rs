//! The cavity against every row of the published centreline tables.
//! `examples/ghia_check.rs` repeats this on a finer grid in a release build.
use cfd::ghia::{GHIA_CASES, GhiaReport, compare_with_ghia};
use cfd::{CfdError, FlowBoundary, TurbulenceModel, TurbulentFlow, TurbulentFlowConfig};
use std::thread;

fn run(case: usize, n: usize, upwind: f64) -> GhiaReport {
    let report = compare_with_ghia(&GHIA_CASES[case], n, upwind, 1e-4, 100.0).unwrap();
    println!(
        "re={} n={n} upwind={upwind} time={:.1} u={:.5?} v={:.5?}",
        report.re, report.time, report.u_error, report.v_error
    );
    assert!(report.max_div < 1e-10, "divergence {:e}", report.max_div);
    report
}

#[test]
fn reynolds_100_matches_all_34_published_velocities_and_converges() {
    let [coarse, fine] = thread::scope(|scope| {
        [16, 32]
            .map(|n| scope.spawn(move || run(0, n, 0.0)))
            .map(|run| run.join().unwrap())
    });
    let v = |r: &GhiaReport| r.v_error.unwrap();
    // Published to five decimals from a 129 x 129 grid.
    assert!(fine.u_error.max < 0.02 && fine.u_error.rms < 0.01);
    assert!(v(&fine).max < 0.02 && v(&fine).rms < 0.01);
    // Halving the cells must bring the flow closer.
    assert!(coarse.u_error.rms > 2.0 * fine.u_error.rms);
    assert!(v(&coarse).rms > v(&fine).rms);
}

/// The default flux's dissipation is harmless at Reynolds number 100. At 400
/// it blurs the boundary layers, which central differences resolve.
#[test]
fn reynolds_400_needs_the_flux_without_added_viscosity() {
    let [central, smoothed] = thread::scope(|scope| {
        [0.0, 0.2]
            .map(|upwind| scope.spawn(move || run(1, 32, upwind)))
            .map(|run| run.join().unwrap())
    });
    assert!(central.u_error.rms < 0.02);
    assert!(smoothed.u_error.rms > 1.5 * central.u_error.rms);
}

/// The published columns differ far more between speeds than the solver does
/// from the right one, so a wrong viscosity cannot pass.
#[test]
fn a_cavity_at_another_reynolds_number_does_not_match() {
    let report = run(0, 32, 0.0);
    let worst = report
        .u
        .iter()
        .zip(&GHIA_CASES[1].u)
        .map(|(a, b)| (a - b).abs())
        .fold(0.0, f64::max);
    assert!(worst > 0.1, "{worst}");
}

#[test]
fn an_unsteady_cavity_and_a_bad_upwind_share_are_errors() {
    assert!(matches!(
        compare_with_ghia(&GHIA_CASES[0], 16, 0.0, 1e-4, 0.5),
        Err(CfdError::InvalidPhysics("cavity did not become steady"))
    ));
    for bad in [-0.1, 1.1, f64::NAN] {
        let flow = TurbulentFlow::new(
            TurbulentFlowConfig {
                nx: 8,
                ny: 8,
                lx: 1.0,
                ly: 1.0,
                nu: 0.01,
                boundary: FlowBoundary::cavity(1.0),
                turbulence: TurbulenceModel::Laminar,
                body_force: [0.0, 0.0],
            },
            vec![false; 64],
        )
        .unwrap();
        assert!(flow.with_upwind(bad).is_err());
    }
}
