//! Independent checks on the numerical quantities passed between Sim domains.
//! All loads, meshes and block inputs in these tests are synthetic SI cases.

use std::{f64::consts::PI, path::Path};

use block_sim::{BlockDiagram, BlockKind};
use cfd::{CfdError, MacCavity};
use fem::{ElasticMaterial, FemConfig, TetMesh, Vec3};
use matrix_lang::NotebookDocument;
use multiphysics::{
    AxialRestraint, BoundaryFace, CoupledThermalProblem, CoupledThermoElasticProblem,
    MultiPhysicsConfig, ThermalBox, ThermalGeometry, ThermalMaterial,
};
use sim_studio::{FaultTarget, SimStudioApp, run_trace_notebook};

#[track_caller]
fn near(value: f64, expected: f64, tol: f64) {
    assert!(
        (value - expected).abs() <= tol,
        "{value:e} vs {expected:e}, tolerance {tol:e}"
    );
}

// Build -div(grad(p)) by adding the flux across each interior face once
// with opposite signs in its two cells. The boundary flux is zero.
fn pressure_residual(grid: &MacCavity, p: &[f64], rhs: &[f64]) -> f64 {
    let mut balance = rhs.to_vec();
    let mut face = |a: usize, b: usize, h: f64| {
        let flux = (p[a] - p[b]) / h.powi(2);
        balance[a] -= flux;
        balance[b] += flux;
    };
    for k in 0..grid.nx * grid.ny {
        if k % grid.nx != 0 {
            face(k, k - 1, grid.dx);
        }
        if k >= grid.nx {
            face(k, k - grid.nx, grid.dy);
        }
    }
    assert!(balance.iter().all(|v| v.is_finite()));
    balance.into_iter().map(f64::abs).fold(0., f64::max)
}

fn divergence(grid: &MacCavity) -> f64 {
    let mut worst = 0_f64;
    for (row, faces) in grid.u.chunks_exact(grid.nx + 1).enumerate() {
        for (col, pair) in faces.windows(2).enumerate() {
            let bottom = row * grid.nx + col;
            let net = (pair[1] - pair[0]) * grid.dy
                + (grid.v[bottom + grid.nx] - grid.v[bottom]) * grid.dx;
            assert!(net.is_finite());
            worst = worst.max(net.abs() / (grid.dx * grid.dy));
        }
    }
    worst
}

#[test]
fn cavity_projection_and_studio_snapshot_use_the_same_lid_impulse() {
    let (nx, ny, dt) = (12, 9, 0.005);
    let initial = MacCavity::new(nx, ny, 1., 1., 100., 1., 256).unwrap();
    // Starting from rest only the top tangential ghost contributes. All
    // internal top-row faces get the same kick, so only two cells have a source.
    let kick = 2. * 0.01 * dt / initial.dy.powi(2);
    let mut rhs = vec![0.; nx * ny];
    rhs[nx * (ny - 1)] = -kick / (dt * initial.dx);
    rhs[nx * ny - 1] = kick / (dt * initial.dx);

    let mut regular = initial.clone();
    let mut rb = initial.clone();
    let default_div = regular.step(dt, 320, 1.75).unwrap();
    let rb_div = rb.step_red_black(dt, 320, 1.75, 1).unwrap();
    for (grid, reported) in [(&regular, default_div), (&rb, rb_div)] {
        assert_eq!(grid.p[0], 0.);
        let residual = pressure_residual(grid, &grid.p, &rhs);
        assert!(residual < 1e-9, "pressure residual {residual:e}");
        near(divergence(grid), reported, 1e-14);
        near(reported, dt * residual, 1e-13);
        assert!(grid.sample_u_vertical_centerline(1. - 0.5 * grid.dy) > 0.);
        assert!(grid.sample_u_vertical_centerline(0.5) < 0.);
        // A closed cavity carries no net horizontal flow across any cut.
        for i in 0..=nx {
            let flow = grid
                .u
                .chunks_exact(nx + 1)
                .map(|row| row[i] * grid.dy)
                .sum();
            near(flow, 0., 1e-11);
        }
    }
    for (a, b) in regular
        .p
        .iter()
        .chain(&regular.u)
        .chain(&regular.v)
        .zip(rb.p.iter().chain(&rb.u).chain(&rb.v))
    {
        near(*a, *b, 1e-10);
    }

    // Use the inventory's ordinary sweep count to distinguish the Studio
    // default from the opt-in ordering even when both are converged.
    let snapshot = SimStudioApp::solve_cfd_field(nx, ny, 100., 1., 1).unwrap();
    let mut from_rest = initial.clone();
    let div = from_rest.step(dt, 80, 1.75).unwrap();
    assert!(div <= 1e-5);
    assert_eq!(snapshot.pressure, from_rest.p);
    near(snapshot.max_div, divergence(&from_rest), 1e-14);
    for k in 0..nx * ny {
        let left = k + k / nx;
        let u = (from_rest.u[left] + from_rest.u[left + 1]) / 2.;
        let v = (from_rest.v[k] + from_rest.v[k + nx]) / 2.;
        near(snapshot.u_center[k], u, 1e-14);
        near(snapshot.v_center[k], v, 1e-14);
        near(snapshot.speed[k], u.hypot(v), 1e-14);
    }
}

#[test]
fn manufactured_neumann_mode_refines_in_the_optional_pressure_solver() {
    // cos(pi*x) cos(2*pi*y) has zero wall-normal derivative. Its continuous
    // negative Laplacian is 5*pi^2 times that mode on the unit cavity.
    let errors = [8, 16, 32].map(|n| {
        let grid = MacCavity::new(n, n, 1., 1., 100., 1., 256).unwrap();
        let exact: Vec<_> = (0..n * n)
            .map(|k| {
                let x = (k % n) as f64 + 0.5;
                let y = (k / n) as f64 + 0.5;
                (PI * x * grid.dx).cos() * (2. * PI * y * grid.dy).cos()
            })
            .collect();
        let rhs: Vec<_> = exact.iter().map(|v| 5. * PI * PI * v).collect();
        let p = grid.solve_pressure_red_black(&rhs, 1024, 1.75, 1).unwrap();
        assert!(pressure_residual(&grid, &p, &rhs) < 1e-8);
        let sq: f64 = p
            .iter()
            .zip(&exact)
            .map(|(p, v)| (p - v + exact[0]).powi(2))
            .sum();
        (sq / p.len() as f64).sqrt()
    });
    for pair in errors.windows(2) {
        let order = (pair[0] / pair[1]).log2();
        assert!((1.8..2.2).contains(&order), "RMS {errors:?}, order {order}");
    }
}

#[test]
fn rejected_cavity_steps_leave_the_accepted_velocity_and_pressure_intact() {
    let mut grid = MacCavity::new(8, 6, 1., 1., 100., 1., 256).unwrap();
    grid.step(0.005, 80, 1.75).unwrap();
    let prior = grid.clone();
    assert_eq!(grid.step(1., 80, 1.75), Err(CfdError::UnstableCfl));
    assert!(grid.step_red_black(0.005, 80, 1.75, 0).is_err());
    assert_eq!((&grid.u, &grid.v, &grid.p), (&prior.u, &prior.v, &prior.p));
    for (lid, steps) in [(-1., 1), (f64::NAN, 1), (1., 0)] {
        let error = SimStudioApp::solve_cfd_field(8, 6, 100., lid, steps).unwrap_err();
        assert_eq!(error.target(), Some(FaultTarget::Cfd));
    }
}

#[test]
fn studio_thermal_slice_balances_generated_power_and_restrained_reactions() {
    let spec = ThermalBox {
        size_m: [0.12, 0.04, 0.02],
        cells: [4, 2, 2],
        conductivity_w_m_k: 30.,
        end_k: [300., 330.],
        reference_k: 295.,
        heat_source_w_m3: 0.,
        young_pa: 100e9,
        poisson: 0.25,
        alpha_per_k: 10e-6,
        restraint: AxialRestraint::BothEnds,
    };
    let area = 0.04 * 0.02;
    let conducted = 30. * area * 30. / 0.12;
    let expected_force = 100e9 * area * 10e-6 * (315. - 295.);
    let linear = SimStudioApp::solve_multiphysics_thermal(spec).unwrap();
    assert_eq!(
        (linear.nx, linear.ny, linear.nz, linear.slice_z),
        (4, 2, 2, 1)
    );
    assert_eq!(linear.slice_temperatures_k.len(), 15);
    for (index, &temp) in linear.slice_temperatures_k.iter().enumerate() {
        near(temp, 300. + (index % 5) as f64 * 7.5, 1e-7);
    }
    for (end, sign) in [(0, 1.), (1, -1.)] {
        near(linear.heat_in_w[end], -sign * conducted, 1e-7);
        near(linear.axial_reactions_n[end], sign * expected_force, 1e-3);
    }

    let source = ThermalBox {
        heat_source_w_m3: 200_000.,
        ..spec
    };
    let heated = SimStudioApp::solve_multiphysics_thermal(source).unwrap();
    let power = 200_000. * 0.12 * area;
    near(heated.generated_w, power, 1e-9);
    near(heated.heat_in_w[0], -conducted - power / 2., 1e-7);
    near(heated.heat_in_w[1], conducted - power / 2., 1e-7);
    assert!(heated.slice_temperatures_k[7] > linear.slice_temperatures_k[7]);
    assert!(heated.axial_reactions_n[0] > linear.axial_reactions_n[0]);
    near(heated.axial_reactions_n.iter().sum(), 0., 1e-3);

    let free = SimStudioApp::solve_multiphysics_thermal(ThermalBox {
        restraint: AxialRestraint::Free,
        ..source
    })
    .unwrap();
    assert_eq!(free.slice_temperatures_k, heated.slice_temperatures_k);
    for force in free.axial_reactions_n {
        near(force, 0., 1e-3);
    }
    let err = SimStudioApp::solve_multiphysics_thermal(ThermalBox {
        conductivity_w_m_k: 0.,
        ..source
    })
    .unwrap_err();
    assert_eq!(err.target(), Some(FaultTarget::Multiphysics));
}

#[test]
fn prescribed_flux_drives_elasticity_and_added_traction_obeys_superposition() {
    // This is explicit one-way coupling. The imposed flux is a boundary
    // condition on the solid, independent of the separate cavity example.
    let base = Path::new(env!("CARGO_MANIFEST_DIR"));
    let physics = MultiPhysicsConfig::load_from_crate_dir(&base.join("../multiphysics")).unwrap();
    let fem = FemConfig::load_from_crate_dir(&base.join("../fem")).unwrap();
    let mesh = TetMesh::structured_box(0.12, 0.04, 0.02, 4, 2, 1);
    let nodes = &mesh.nodes;
    let mut thermal = CoupledThermalProblem::new(
        ThermalGeometry::Tet(mesh.clone()),
        vec![ThermalMaterial::conductive(25.)],
        vec![0; mesh.tets.len()],
    );
    let loaded = thermal.boundary_faces_where(|p| (p.x - 0.12).abs() < 1e-12);
    assert_eq!(loaded.len(), 4);
    for (i, p) in nodes.iter().enumerate() {
        if p.x == 0. {
            thermal.fix_temperature(i, 300.);
        }
    }
    for &face in &loaded {
        thermal.add_heat_flux(face, 2500.);
    }
    let steady = thermal.solve_steady(&physics).unwrap();
    for (temp, p) in steady.temperatures_k.iter().zip(nodes) {
        near(*temp, 300. + 100. * p.x, 1e-7);
    }
    near(steady.energy.prescribed_flux_w, 2., 1e-9);
    near(steady.energy.dirichlet_w, -2., 1e-7);
    assert!(steady.energy.relative_residual < 1e-7);

    // Zero Poisson ratio gives an exact affine displacement increment
    // from uniform axial traction even with a fully clamped left face.
    let mat = ElasticMaterial {
        youngs_pa: 100e9,
        poisson: 0.,
        alpha_per_k: 10e-6,
    };
    let mut mechanics = CoupledThermoElasticProblem::new(&thermal, vec![mat], 300.).unwrap();
    for (i, p) in nodes.iter().enumerate() {
        if p.x == 0. {
            mechanics.clamp_node(i);
        }
    }
    let baseline = mechanics.solve(&steady, &fem).unwrap();
    assert!(
        baseline
            .elastic
            .displacements
            .iter()
            .any(|x| x.abs() > 1e-7)
    );
    for face in loaded {
        let BoundaryFace::Triangle(indices) = face else {
            panic!("expected tet face")
        };
        mechanics.add_traction(indices, Vec3::new(2.5e6, 0., 0.));
    }
    let result = mechanics.solve(&steady, &fem).unwrap();
    assert_eq!(result.temperatures_k, steady.temperatures_k);
    assert_eq!(result.thermal_energy, steady.energy);
    near(result.elastic.applied_force.x, 2000., 1e-9);
    near(result.elastic.reaction_force.x, -2000., 1e-4);
    near(result.elastic.force_residual.length(), 0., 1e-4);
    near(result.elastic.moment_residual.length(), 0., 1e-5);
    for (i, p) in nodes.iter().enumerate() {
        let delta = result.elastic.displacement(i) - baseline.elastic.displacement(i);
        near(delta.x, p.x * 2.5e6 / 100e9, 1e-12);
        near(delta.y, 0., 1e-12);
        near(delta.z, 0., 1e-12);
    }
    let mut incomplete = steady.clone();
    incomplete.temperatures_k.pop();
    assert!(mechanics.solve(&incomplete, &fem).is_err());
    assert_eq!(mechanics.solve(&steady, &fem).unwrap(), result);
}

#[test]
fn feedback_response_is_injected_by_scope_and_never_saved_as_authored_code() {
    // A proportional controller drives 0.5*y' + y = 3*(2-y), y(0) = 0.
    let mut graph = BlockDiagram::new(8);
    let setpoint = graph.add_block(BlockKind::Constant(2.)).unwrap();
    let error = graph
        .add_block(BlockKind::SumDiff {
            pos: setpoint,
            neg: 3,
        })
        .unwrap();
    let effort = graph
        .add_block(BlockKind::Gain {
            input: error,
            k: 3.,
        })
        .unwrap();
    let output = graph
        .add_block(BlockKind::FirstOrderLag {
            input: effort,
            tau: 0.5,
            init: 0.,
        })
        .unwrap();
    assert_eq!(output, 3);
    let observed = graph.add_block(BlockKind::Scope { input: output }).unwrap();
    let drive = graph.add_block(BlockKind::Scope { input: effort }).unwrap();
    let trace = graph.simulate_rk4(1. / 256., 128).unwrap();
    let source = "schema=matrix-notebook-v1\n%% observed plot=signal\naverage = mean(signal)\n";
    let mut notebook = NotebookDocument::parse(source).unwrap();
    for scope in [observed, drive] {
        run_trace_notebook(&mut notebook, &trace, scope, "time", "signal").unwrap();
        let t = &notebook.value("time").unwrap().data;
        let signal = &notebook.value("signal").unwrap().data;
        assert_eq!((t.len(), signal.len()), (129, 129));
        let mut sum = 0.;
        for (i, (&time, &value)) in t.iter().zip(signal).enumerate() {
            near(time, i as f64 / 256., 1e-14);
            let y = 1.5 * (1. - (-8. * time).exp());
            let exact = if scope == observed { y } else { 3. * (2. - y) };
            near(value, exact, 2e-8);
            sum += exact;
        }
        near(notebook.value("average").unwrap().data[0], sum / 129., 2e-8);
        assert!(notebook.plot("observed").is_some());
        assert_eq!(notebook.write(), source);
    }
    let mut cold = NotebookDocument::parse(&notebook.write()).unwrap();
    assert!(cold.run().is_err());
    assert!(cold.outputs_csv().is_none());
    run_trace_notebook(&mut cold, &trace, observed, "time", "signal").unwrap();
    let mut ambiguous = trace.clone();
    ambiguous.scope_samples.push(trace.scope_samples[0].clone());
    let err = run_trace_notebook(&mut cold, &ambiguous, observed, "time", "signal").unwrap_err();
    assert_eq!(err.target(), Some(FaultTarget::BlockSim));
    assert!(cold.value("signal").is_none() && cold.plot("observed").is_none());
    assert!(cold.outputs_csv().is_none());
    run_trace_notebook(&mut cold, &trace, observed, "time", "signal").unwrap();
    near(
        cold.value("signal").unwrap().data[128],
        1.5 * (1. - (-4_f64).exp()),
        2e-8,
    );
}
