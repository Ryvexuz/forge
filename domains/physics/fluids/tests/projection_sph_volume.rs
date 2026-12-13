mod support;

use std::f64::consts::PI;

use fluids::harness::MetricReport;
use fluids::harness::FluidsError;
use fluids::pressure::{CellKind, MacGrid, PressureSolver};
use fluids::sph::SphSim;
use fluids::volume::{
    VolumeCamera, VolumeGrid, VolumeRenderParams, decode_ppm_p6, march_ray, render_volume_ppm,
};

#[test]
fn projection_matches_manufactured_field() {
    let config = support::load_crate_config().expect("load crate config");
    let dt = 0.01;
    let rho = 1.2;

    // 1. Closed-wall (all-Neumann) gauge-fixed manufactured field
    let nx = 12;
    let ny = 12;
    let nz = 12;
    let h = 0.05;
    let lx = (nx as f64) * h;
    let ly = (ny as f64) * h;
    let lz = (nz as f64) * h;

    let mut grid = MacGrid::new([nx, ny, nz], h, false, &config).expect("create MacGrid");
    let mut phi_exact = vec![0.0; nx * ny * nz];
    for k in 0..nz {
        let z = (k as f64 + 0.5) * h;
        for j in 0..ny {
            let y = (j as f64 + 0.5) * h;
            for i in 0..nx {
                let x = (i as f64 + 0.5) * h;
                let c = grid.cell_idx(i, j, k);
                phi_exact[c] =
                    (PI * x / lx).cos() * (PI * y / ly).cos() * (PI * z / lz).cos();
            }
        }
    }

    // Set u = +grad_discrete(phi_exact) so projection subtracts grad(phi_exact) and recovers u = 0, p_gauge = rho/dt * (phi - phi[0])
    for k in 0..nz {
        for j in 0..ny {
            for i in 1..nx {
                let idx = grid.u_idx(i, j, k);
                grid.u[idx] =
                    (phi_exact[grid.cell_idx(i, j, k)] - phi_exact[grid.cell_idx(i - 1, j, k)]) / h;
            }
        }
    }
    for k in 0..nz {
        for j in 1..ny {
            for i in 0..nx {
                let idx = grid.v_idx(i, j, k);
                grid.v[idx] =
                    (phi_exact[grid.cell_idx(i, j, k)] - phi_exact[grid.cell_idx(i, j - 1, k)]) / h;
            }
        }
    }
    for k in 1..nz {
        for j in 0..ny {
            for i in 0..nx {
                let idx = grid.w_idx(i, j, k);
                grid.w[idx] =
                    (phi_exact[grid.cell_idx(i, j, k)] - phi_exact[grid.cell_idx(i, j, k - 1)]) / h;
            }
        }
    }

    // Unprojected negative control: must exceed divergence_tol
    let pre_div = grid.dt_divergence_rms(dt).expect("pre-projection div");
    assert!(
        pre_div > config.divergence_tol,
        "unprojected field must exceed divergence_tol: {pre_div}"
    );

    let stats = PressureSolver::project(&mut grid, dt, rho, &config)
        .expect("closed-wall gauge-fixed projection");
    assert_eq!(grid.p[0], 0.0, "gauge anchor cell p[0] must be 0.0");

    // Verify recovered pressure matches shifted manufactured p_exact
    let p0 = phi_exact[0] * (rho / dt);
    let mut p_err_sq = 0.0;
    let mut p_ref_sq = 0.0;
    for c in 0..phi_exact.len() {
        let p_ref = phi_exact[c] * (rho / dt) - p0;
        let diff = grid.p[c] - p_ref;
        p_err_sq += diff * diff;
        p_ref_sq += p_ref * p_ref;
    }
    let p_rel_err = (p_err_sq / p_ref_sq).sqrt();
    assert!(p_rel_err < 1e-4, "manufactured pressure rel err {p_rel_err}");

    MetricReport {
        case_name: "projection_closed_wall_manufactured".to_string(),
        resolution: format!("{nx}x{ny}x{nz}"),
        norm: "dt_div_rms".to_string(),
        measured: stats.dt_div_rms,
        bound: config.divergence_tol,
        samples: stats.fluid_cells,
    }
    .check_budget()
    .expect("closed-wall divergence budget");

    MetricReport {
        case_name: "projection_closed_wall_manufactured".to_string(),
        resolution: format!("{nx}x{ny}x{nz}"),
        norm: "pcg_rel_residual".to_string(),
        measured: stats.rel_residual,
        bound: config.residual_tol,
        samples: stats.iterations,
    }
    .check_budget()
    .expect("closed-wall residual budget");

    // 2. Zero-RHS case (no division by zero)
    let mut zero_grid = MacGrid::new([8, 8, 8], h, false, &config).expect("zero grid");
    let zero_stats = PressureSolver::project(&mut zero_grid, dt, rho, &config)
        .expect("zero-RHS projection must succeed");
    assert_eq!(zero_stats.iterations, 0);
    assert_eq!(zero_stats.abs_residual, 0.0);
    assert_eq!(zero_stats.rel_residual, 0.0);
    assert!(zero_grid.p.iter().all(|&v| v == 0.0));

    // 3. Open-top Dirichlet p=0 outflow case (central upward jet exits top boundary)
    let mut open_grid = MacGrid::new([8, 12, 8], h, true, &config).expect("open-top grid");
    for k in 3..5 {
        for i in 3..5 {
            for j in 4..12 {
                let idx = open_grid.v_idx(i, j, k);
                open_grid.v[idx] = 1.0;
            }
        }
    }
    let open_stats = PressureSolver::project(&mut open_grid, dt, rho, &config)
        .expect("open-top projection");
    MetricReport {
        case_name: "projection_open_top".to_string(),
        resolution: "8x12x8".to_string(),
        norm: "dt_div_rms".to_string(),
        measured: open_stats.dt_div_rms,
        bound: config.divergence_tol,
        samples: open_stats.fluid_cells,
    }
    .check_budget()
    .expect("open-top divergence budget");
    let top_outflow: f64 = (0..8)
        .flat_map(|k| (0..8).map(move |i| (i, k)))
        .map(|(i, k)| open_grid.v[open_grid.v_idx(i, 12, k)].max(0.0))
        .sum();
    assert!(
        top_outflow > 0.1,
        "open-top must allow positive upward outflow, got {top_outflow}"
    );

    // 4. Iteration-limit NonConvergence + atomic state preservation
    let mut tight_cfg = config.clone();
    tight_cfg.max_iterations = 1;
    let mut fail_grid = MacGrid::new([10, 10, 10], h, false, &config).expect("fail grid");
    // Place an obstacle cell and a localized velocity jump so 1 Jacobi-PCG iteration cannot reach 1e-6
    let obs = fail_grid.cell_idx(5, 5, 5);
    fail_grid.cells[obs] = CellKind::Solid;
    let uidx = fail_grid.u_idx(3, 4, 5);
    fail_grid.u[uidx] = 2.5;
    let snapshot_u = fail_grid.u.clone();
    let snapshot_v = fail_grid.v.clone();
    let snapshot_w = fail_grid.w.clone();
    let snapshot_p = fail_grid.p.clone();

    let err = PressureSolver::project(&mut fail_grid, dt, rho, &tight_cfg)
        .expect_err("1 iteration must fail with NonConvergence");
    assert!(
        matches!(err, FluidsError::NonConvergence { .. }),
        "expected NonConvergence, got {err}"
    );
    assert_eq!(fail_grid.u, snapshot_u, "u mutated on failed projection");
    assert_eq!(fail_grid.v, snapshot_v, "v mutated on failed projection");
    assert_eq!(fail_grid.w, snapshot_w, "w mutated on failed projection");
    assert_eq!(fail_grid.p, snapshot_p, "p mutated on failed projection");
}

#[test]
fn sph_dam_break_is_bitwise_stable_across_worker_counts() {
    let parallel = support::load_crate_config().unwrap();
    assert_eq!(parallel.max_workers, 4);
    let mut serial = parallel.clone();
    serial.max_workers = 1;
    // Uneven work distribution and several integrator substeps exercise chunk boundaries.
    let mut a = SphSim::new_block(
        0.94, 0.05, 0.0, 0.027, 0.0, 0.015, 0.001, 1000.0, 9.81, 4.5, true, &serial,
    )
    .unwrap();
    let mut b = a.clone();
    let initial_front = a.front_x();
    let mut substeps = 0;
    assert_eq!(a.pos.len(), 405);
    for step in 1..=12 {
        let count = a.step(0.0025, &serial).unwrap();
        assert_eq!(count, b.step(0.0025, &parallel).unwrap());
        substeps += count;
        for (name, left, right) in [
            ("positions", a.pos.as_flattened(), b.pos.as_flattened()),
            ("velocities", a.vel.as_flattened(), b.vel.as_flattened()),
            ("density", a.rho.as_slice(), b.rho.as_slice()),
            ("pressure", a.pressure.as_slice(), b.pressure.as_slice()),
        ] {
            assert!(
                left.iter()
                    .map(|x| x.to_bits())
                    .eq(right.iter().map(|x| x.to_bits())),
                "{name} diverged at step {step}"
            );
        }
    }
    assert!(substeps > 12);
    assert!(a.front_x() > initial_front, "dam front did not advance");
    println!(
        "sph worker parity workers=1,4 particles={} steps=12 substeps={substeps} front0={initial_front:.9} front1={:.9}",
        a.pos.len(),
        a.front_x()
    );
}

#[test]
fn sph_dam_break_and_mass_budget() {
    let config = support::load_crate_config().expect("load crate config");
    let fixtures = support::InMemoryFixtures::load_from_disk(&support::crate_dir(), &config)
        .expect("load fixtures");
    let inv = fixtures.validate(&config).expect("validate fixtures");

    let mut ritter_failures: Vec<String> = Vec::new();
    for res in [config.coarse_resolution, config.fine_resolution] {
        let dx = inv.ritter.h0 / (res as f64);
        let mut sim = SphSim::new_block(
            inv.ritter.lx,
            inv.ritter.ly,
            0.0,
            inv.ritter.x0,
            0.0,
            inv.ritter.h0,
            dx,
            1000.0,
            inv.ritter.g,
            4.5,
            true,
            &config,
        )
        .expect("create SPH Ritter sim");

        let dt_step = if res > 24 { 0.00125 } else { 0.0025 };
        let bin_half = 0.025;
        let mut current_step = 0usize;

        for &target_t in &config.sample_times {
            let target_steps = (target_t / dt_step).round() as usize;
            while current_step < target_steps {
                if let Err(e) = sim.step(dt_step, &config) {
                    let (max_i, max_r) = sim.rho.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1)).unwrap();
                    let (min_i, min_r) = sim.rho.iter().enumerate().min_by(|a, b| a.1.total_cmp(b.1)).unwrap();
                    let (mv_i, max_v) = sim.vel.iter().enumerate().map(|(i, v)| (i, v[0].hypot(v[1]))).max_by(|a, b| a.1.total_cmp(&b.1)).unwrap();
                    panic!(
                        "SPH step failed at res={res} t={:.4}: {e} | max_rho[{max_i}]={max_r:.2} at {:?} | min_rho[{min_i}]={min_r:.2} at {:?} | max_v[{mv_i}]={max_v:.3} at {:?}",
                        sim.time, sim.pos[max_i], sim.pos[min_i], sim.pos[mv_i]
                    );
                }
                current_step += 1;
            }

            let time_rows: Vec<_> = inv
                .ritter
                .samples
                .iter()
                .filter(|s| (s.t - target_t).abs() < 1e-9)
                .collect();
            assert!(!time_rows.is_empty());

            let x_front_ref = time_rows[0].x_front;
            let x_front_sim = sim.front_x();
            assert!(
                x_front_sim < inv.ritter.lx - 0.05,
                "SPH Ritter front hit/neared right wall at t={target_t}: x_front_sim={x_front_sim}, lx={}",
                inv.ritter.lx
            );
            let front_rel_err = (x_front_sim - x_front_ref).abs() / (x_front_ref - inv.ritter.x0);
            if let Err(e) = (MetricReport {
                case_name: format!("sph_ritter_t{target_t:.2}"),
                resolution: format!("res={res}(dx={dx:.6})"),
                norm: "front_rel_err".to_string(),
                measured: front_rel_err,
                bound: config.front_rel_tol,
                samples: 1,
            }
            .check_budget())
            {
                ritter_failures.push(e.to_string());
            }

            let mut l1_num = 0.0;
            let mut l1_den = 0.0;
            for row in &time_rows {
                let h_sim = sim.height_at_x(row.x, bin_half);
                l1_num += (h_sim - row.h).abs();
                l1_den += row.h;
            }
            let height_l1_err = l1_num / l1_den;
            if let Err(e) = (MetricReport {
                case_name: format!("sph_ritter_t{target_t:.2}"),
                resolution: format!("res={res}(dx={dx:.6})"),
                norm: "height_l1_err".to_string(),
                measured: height_l1_err,
                bound: config.height_l1_tol,
                samples: time_rows.len(),
            }
            .check_budget())
            {
                ritter_failures.push(e.to_string());
            }
        }
    }
    assert!(
        ritter_failures.is_empty(),
        "SPH Ritter budget failures:\n{}",
        ritter_failures.join("\n")
    );

    // Enclosed tank conservation & genuine fluid continuity test
    let mut tank_sim = SphSim::new_block(
        inv.tank.lx,
        inv.tank.ly,
        inv.tank.fluid_x_min,
        inv.tank.fluid_x_max,
        inv.tank.fluid_y_min,
        inv.tank.fluid_y_max,
        inv.tank.spacing,
        inv.tank.rho0,
        inv.tank.gravity,
        10.0,
        true,
        &config,
    )
    .expect("create SPH tank sim");
    let m0 = tank_sim.total_mass();
    let init_err = (m0 - inv.tank.expected_initial_mass).abs() / inv.tank.expected_initial_mass;
    assert!(init_err <= config.mass_rel_tol);

    let c0 = tank_sim.continuity_metrics();
    assert!(
        (c0.mean_rho_ratio - 1.0).abs() < 0.02,
        "initial mean_rho / rest_density out of band: {}",
        c0.mean_rho_ratio
    );
    let sample_stride = (inv.tank.steps / 5).max(1);
    let mut max_rho_ratio_err = (c0.mean_rho_ratio - 1.0).abs();
    let mut max_eff_vol_drift = 0.0_f64;
    let mut min_bbox_area = c0.bbox_area;
    let mut max_bbox_area = c0.bbox_area;
    let mut max_div_rms = c0.velocity_divergence_rms;
    let mut step_rho_ratios = vec![c0.mean_rho_ratio];

    for step in 0..inv.tank.steps {
        tank_sim.step(inv.tank.dt, &config).expect("SPH tank step");
        if (step + 1) % sample_stride == 0 || step + 1 == inv.tank.steps {
            let cm = tank_sim.continuity_metrics();
            max_rho_ratio_err = max_rho_ratio_err.max((cm.mean_rho_ratio - 1.0).abs());
            max_eff_vol_drift =
                max_eff_vol_drift.max((cm.effective_volume - c0.effective_volume).abs() / c0.effective_volume);
            min_bbox_area = min_bbox_area.min(cm.bbox_area);
            max_bbox_area = max_bbox_area.max(cm.bbox_area);
            max_div_rms = max_div_rms.max(cm.velocity_divergence_rms);
            step_rho_ratios.push(cm.mean_rho_ratio);
        }
    }
    let m_end = tank_sim.total_mass();
    let mass_drift = (m_end - m0).abs() / m0;
    // 1) Particle-mass invariance (constant particle mass array check)
    MetricReport {
        case_name: "sph_closed_tank".to_string(),
        resolution: format!("spacing={}", inv.tank.spacing),
        norm: "particle_mass_rel_drift".to_string(),
        measured: mass_drift,
        bound: config.mass_rel_tol,
        samples: tank_sim.pos.len(),
    }
    .check_budget()
    .expect("SPH tank particle-mass invariance budget");

    // 2) Genuine density/volume continuity & divergence checks over simulation steps
    MetricReport {
        case_name: "sph_closed_tank_continuity".to_string(),
        resolution: format!("spacing={}", inv.tank.spacing),
        norm: "max_abs_mean_rho_over_rho0_err".to_string(),
        measured: max_rho_ratio_err,
        bound: 0.03,
        samples: step_rho_ratios.len(),
    }
    .check_budget()
    .expect("SPH closed tank density continuity budget");

    MetricReport {
        case_name: "sph_closed_tank_continuity".to_string(),
        resolution: format!("spacing={}", inv.tank.spacing),
        norm: "max_effective_volume_rel_drift".to_string(),
        measured: max_eff_vol_drift,
        bound: 0.03,
        samples: step_rho_ratios.len(),
    }
    .check_budget()
    .expect("SPH closed tank effective volume continuity budget");

    let tank_domain_area = inv.tank.lx * inv.tank.ly;
    assert!(
        min_bbox_area >= 0.80 * c0.bbox_area && max_bbox_area <= tank_domain_area,
        "SPH tank fluid bbox area drifted out of physical bounds: min={min_bbox_area:.6} max={max_bbox_area:.6} init={:.6} domain={tank_domain_area:.6}",
        c0.bbox_area
    );
    let step_vol_strain_rms = max_div_rms * inv.tank.dt;
    MetricReport {
        case_name: "sph_closed_tank_continuity".to_string(),
        resolution: format!("spacing={}", inv.tank.spacing),
        norm: "max_dt_velocity_div_rms".to_string(),
        measured: step_vol_strain_rms,
        bound: 0.05,
        samples: step_rho_ratios.len(),
    }
    .check_budget()
    .expect("SPH closed tank step velocity divergence budget");
    // Verify density does not monotonically diverge toward the end of the run
    let final_rho_err = (step_rho_ratios.last().unwrap() - 1.0).abs();
    assert!(
        final_rho_err < 0.03,
        "final mean_rho/rho0 diverged: {}",
        step_rho_ratios.last().unwrap()
    );

    // Continuity negative control: disabling pressure leaves particle mass invariant (0.0 drift)
    // while fluid bounding area collapses under gravity (proving particle-mass-only check is blind).
    let mut no_p_tank = SphSim::new_block(
        inv.tank.lx,
        inv.tank.ly,
        inv.tank.fluid_x_min,
        inv.tank.fluid_x_max,
        inv.tank.fluid_y_min,
        inv.tank.fluid_y_max,
        inv.tank.spacing,
        inv.tank.rho0,
        inv.tank.gravity,
        10.0,
        false,
        &config,
    )
    .expect("create pressure-disabled tank SPH");
    for _ in 0..inv.tank.steps {
        if no_p_tank.step(inv.tank.dt, &config).is_err() {
            break;
        }
    }
    let no_p_mass_drift = (no_p_tank.total_mass() - m0).abs() / m0;
    assert!(no_p_mass_drift <= config.mass_rel_tol);
    let no_p_cm = no_p_tank.continuity_metrics();
    assert!(
        no_p_cm.bbox_area < 0.55 * c0.bbox_area,
        "pressure-disabled closed tank must fail volume/area continuity even though particle mass is constant: area={:.6} vs init={:.6}",
        no_p_cm.bbox_area,
        c0.bbox_area
    );

    let frame = tank_sim.to_particle_frame(&config).expect("particle frame");
    assert_eq!(frame.particles.len(), tank_sim.pos.len());

    // Negative control: disabling pressure fails Ritter dam break
    let dx = inv.ritter.h0 / 8.0;
    let mut no_p_sim = SphSim::new_block(
        inv.ritter.lx,
        inv.ritter.ly,
        0.0,
        inv.ritter.x0,
        0.0,
        inv.ritter.h0,
        dx,
        1000.0,
        inv.ritter.g,
        5.0,
        false,
        &config,
    )
    .expect("create pressure-disabled SPH");
    let t_last = *config.sample_times.last().unwrap();
    let dt_no_p = if config.coarse_resolution >= 24 { 0.00125 } else { 0.0025 };
    let steps_last = (t_last / dt_no_p).round() as usize;
    let mut collapsed_oob = false;
    for _ in 0..steps_last {
        match no_p_sim.step(dt_no_p, &config) {
            Ok(_) => {}
            Err(FluidsError::OutOfBand { .. }) => {
                collapsed_oob = true;
                break;
            }
            Err(err) => panic!("unexpected no-pressure SPH error: {err:?}"),
        }
    }
    if !collapsed_oob {
        let x_front_ref_last = inv
            .ritter
            .samples
            .iter()
            .find(|s| (s.t - t_last).abs() < 1e-9)
            .unwrap()
            .x_front;
        let no_p_front_err =
            (no_p_sim.front_x() - x_front_ref_last).abs() / (x_front_ref_last - inv.ritter.x0);
        assert!(
            no_p_front_err > config.front_rel_tol,
            "pressure-disabled SPH must fail Ritter front budget, got {no_p_front_err}"
        );
    }
}

#[test]
fn volume_render_matches_analytic_integral() {
    let config = support::load_crate_config().expect("load crate config");
    let fixtures = support::InMemoryFixtures::load_from_disk(&support::crate_dir(), &config)
        .expect("load fixtures");
    let inv = fixtures.validate(&config).expect("validate fixtures");

    let mut max_rel_err = 0.0f64;
    for c in &inv.slab.cases {
        let nx_ref = 8usize;
        // Slab box could be non-cubic (translated_hit has z in [0, 0.5], x in [1, 2], y in [0, 1]).
        // For general box dims, set grid spacing to min extent / n and size nx, ny, nz accordingly.
        let lx = c.box_max[0] - c.box_min[0];
        let ly = c.box_max[1] - c.box_min[1];
        let lz = c.box_max[2] - c.box_min[2];
        let spacing = lx.min(ly).min(lz) / (nx_ref as f64);
        let gnx = (lx / spacing).round() as usize;
        let gny = (ly / spacing).round() as usize;
        let gnz = (lz / spacing).round() as usize;
        let density = vec![c.rho; gnx * gny * gnz];
        let grid = VolumeGrid {
            nx: gnx,
            ny: gny,
            nz: gnz,
            spacing,
            origin: c.box_min,
            density: &density,
            temperature: None,
        };
        let params = VolumeRenderParams {
            sigma: c.sigma,
            step_size: 0.25 * spacing,
            scatter_color: [1.0, 1.0, 1.0],
            background_rgb: [0, 0, 0],
            ambient_temperature: 300.0,
            emission_scale: 0.0,
        };
        let res = march_ray(&grid, c.ray_origin, c.ray_dir, &params).expect("march ray");
        let t_err = (res.transmittance - c.expected_transmittance).abs();
        let r_err = (res.radiance[0] - c.expected_radiance).abs();
        max_rel_err = max_rel_err.max(t_err).max(r_err);
        if c.rho == 0.0 || c.path_length == 0.0 {
            assert_eq!(res.transmittance, 1.0);
            assert_eq!(res.radiance, [0.0, 0.0, 0.0]);
        }
    }
    MetricReport {
        case_name: "volume_beer_lambert_slab".to_string(),
        resolution: "8x8x8_to_16x16x8".to_string(),
        norm: "max_abs_transmittance_radiance_err".to_string(),
        measured: max_rel_err,
        bound: config.image_tol,
        samples: inv.slab.cases.len(),
    }
    .check_budget()
    .expect("slab Beer-Lambert budget");

    // Full PPM P6 render tests: empty-volume exact background, density sensitivity, translated shift
    let bg = [17u8, 34, 51];
    let cam = VolumeCamera {
        origin: [0.5, 0.5, -1.0],
        forward: [0.0, 0.0, 1.0],
        right: [1.0, 0.0, 0.0],
        up: [0.0, 1.0, 0.0],
        width: 16,
        height: 16,
        ortho_width: 2.0,
        ortho_height: 2.0,
    };
    let make_params = |sigma: f64| VolumeRenderParams {
        sigma,
        step_size: 0.025,
        scatter_color: [1.0, 1.0, 1.0],
        background_rgb: bg,
        ambient_temperature: 300.0,
        emission_scale: 0.0,
    };

    let empty_density = vec![0.0; 8 * 8 * 8];
    let empty_grid = VolumeGrid {
        nx: 8,
        ny: 8,
        nz: 8,
        spacing: 0.125,
        origin: [0.0, 0.0, 0.0],
        density: &empty_density,
        temperature: None,
    };
    let empty_ppm = render_volume_ppm(&empty_grid, &cam, &make_params(1.0), &config)
        .expect("render empty volume");
    let decoded_empty = decode_ppm_p6(&empty_ppm).expect("decode empty PPM");
    assert_eq!(decoded_empty.width, 16);
    assert_eq!(decoded_empty.height, 16);
    for px in decoded_empty.pixels.as_chunks::<3>().0 {
        assert_eq!(px, &bg, "empty volume must emit exact background RGB");
    }

    // Density sensitivity: thin vs dense
    let thin_density = vec![0.5; 8 * 8 * 8];
    let dense_density = vec![2.5; 8 * 8 * 8];
    let thin_grid = VolumeGrid {
        density: &thin_density,
        ..empty_grid.clone()
    };
    let dense_grid = VolumeGrid {
        density: &dense_density,
        ..empty_grid
    };
    let thin_ppm =
        decode_ppm_p6(&render_volume_ppm(&thin_grid, &cam, &make_params(1.0), &config).unwrap())
            .unwrap();
    let dense_ppm =
        decode_ppm_p6(&render_volume_ppm(&dense_grid, &cam, &make_params(1.0), &config).unwrap())
            .unwrap();
    // Center pixel (8, 8) hits [0,1]^3 while corner pixel (0, 0) at (-0.9375, 0.9375) misses!
    let corner_idx = 0;
    assert_eq!(&thin_ppm.pixels[corner_idx..corner_idx + 3], &bg);
    let center_idx = (8 * 16 + 8) * 3;
    assert_ne!(&thin_ppm.pixels[center_idx..center_idx + 3], &bg);
    assert!(
        dense_ppm.pixels[center_idx] > thin_ppm.pixels[center_idx],
        "denser scattering medium must increase brightness over dark background"
    );

    // Translated density shift: move box to [0.6, 1.6] in X so pixel at x=0.1 misses and x=1.1 hits
    let shifted_grid = VolumeGrid {
        nx: 8,
        ny: 8,
        nz: 8,
        spacing: 0.125,
        origin: [0.6, 0.0, 0.0],
        density: &dense_density,
        temperature: None,
    };
    let shifted_ppm = decode_ppm_p6(
        &render_volume_ppm(&shifted_grid, &cam, &make_params(1.0), &config).unwrap(),
    )
    .unwrap();
    assert_ne!(shifted_ppm.pixels, dense_ppm.pixels);
    // Pixel near x=0.125 (px=5 -> u = -0.156 -> x = 0.5 - 0.3125 = 0.1875) misses shifted box [0.6, 1.6]
    let left_idx = (8 * 16 + 5) * 3;
    assert_eq!(&shifted_ppm.pixels[left_idx..left_idx + 3], &bg);
    // Pixel near x=1.125 (px=13 -> u = 0.34375 -> x = 0.5 + 0.6875 = 1.1875) hits shifted box
    let right_idx = (8 * 16 + 13) * 3;
    assert_ne!(&shifted_ppm.pixels[right_idx..right_idx + 3], &bg);
}
