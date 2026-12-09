mod support;

use fluids::fire::FireSim;
use fluids::flip::FlipSim;
use fluids::harness::MetricReport;
use fluids::smoke::SmokeSim;

#[test]
fn flip_dam_break_and_volume_budget() {
    let config = support::load_crate_config().expect("load crate config");
    let fixtures = support::InMemoryFixtures::load_from_disk(&support::crate_dir(), &config)
        .expect("load fixtures");
    let inv = fixtures.validate(&config).expect("validate fixtures");

    // 1. Analytic constant & linear velocity P2G/G2P transfer verification (including wall/corner particles)
    let mut xfer_sim = FlipSim::new_block(
        0.4,
        0.4,
        0.0,
        0.4,
        0.0,
        0.2,
        0.025,
        1000.0,
        9.81,
        true,
        &config,
    )
    .expect("create transfer check FLIP");
    // Constant field (vx=1.5, vy=-0.75)
    for pv in &mut xfer_sim.vel {
        pv[0] = 1.5;
        pv[1] = -0.75;
    }
    let p2g = xfer_sim.p2g_transfer_velocity().expect("P2G constant");
    let mut const_err = 0.0f64;
    for &p in &xfer_sim.pos {
        let s = xfer_sim.g2p_sample_velocity(&p2g.u, &p2g.v, p);
        const_err = const_err.max((s[0] - 1.5).abs()).max((s[1] + 0.75).abs());
    }
    assert!(const_err < 1e-12, "constant P2G/G2P error {const_err}");

    // Linear field (vx = 0.5 + 2.0*x - 1.0*y, vy = -0.25 + 1.5*x + 3.0*y)
    let lin_u = |x: f64, y: f64| 0.5 + 2.0 * x - 1.0 * y;
    let lin_v = |x: f64, y: f64| -0.25 + 1.5 * x + 3.0 * y;
    for (p, pv) in xfer_sim.pos.iter().zip(xfer_sim.vel.iter_mut()) {
        pv[0] = lin_u(p[0], p[1]);
        pv[1] = lin_v(p[0], p[1]);
    }
    // 1a. Sample grid-evaluated linear field via G2P (exact linear reproduction inside face-center convex hull)
    let h = xfer_sim.grid.spacing;
    let nx = xfer_sim.grid.nx;
    let ny = xfer_sim.grid.ny;
    let mut u_lin_grid = vec![0.0; (nx + 1) * ny];
    for j in 0..ny {
        let y = (j as f64 + 0.5) * h;
        for i in 0..=nx {
            let x = (i as f64) * h;
            u_lin_grid[i + (nx + 1) * j] = lin_u(x, y);
        }
    }
    let mut v_lin_grid = vec![0.0; nx * (ny + 1)];
    for j in 0..=ny {
        let y = (j as f64) * h;
        for i in 0..nx {
            let x = (i as f64 + 0.5) * h;
            v_lin_grid[i + nx * j] = lin_v(x, y);
        }
    }
    let mut lin_err = 0.0f64;
    for &p in &xfer_sim.pos {
        if p[0] >= 0.5 * h && p[0] <= 0.4 - 0.5 * h && p[1] >= 0.5 * h && p[1] <= 0.2 - 0.5 * h {
            let s = xfer_sim.g2p_sample_velocity(&u_lin_grid, &v_lin_grid, p);
            lin_err = lin_err
                .max((s[0] - lin_u(p[0], p[1])).abs())
                .max((s[1] - lin_v(p[0], p[1])).abs());
        }
    }
    MetricReport {
        case_name: "flip_analytic_transfer".to_string(),
        resolution: "16x16".to_string(),
        norm: "max_abs_const_linear_err".to_string(),
        measured: const_err.max(lin_err),
        bound: 1e-11,
        samples: xfer_sim.pos.len(),
    }
    .check_budget()
    .expect("FLIP analytic linear/constant transfer budget");

    // 1b. Actual P2G -> G2P round-trip on the particle-initialized linear field
    let p2g_lin = xfer_sim
        .p2g_transfer_velocity()
        .expect("FLIP linear P2G transfer");
    let mut p2g_lin_interior_err = 0.0f64;
    let mut p2g_lin_full_err = 0.0f64;
    for &p in &xfer_sim.pos {
        let s = xfer_sim.g2p_sample_velocity(&p2g_lin.u, &p2g_lin.v, p);
        let err = (s[0] - lin_u(p[0], p[1]))
            .abs()
            .max((s[1] - lin_v(p[0], p[1])).abs());
        p2g_lin_full_err = p2g_lin_full_err.max(err);
        if p[0] >= 2.0 * h && p[0] <= 0.4 - 2.0 * h && p[1] >= 2.0 * h && p[1] <= 0.2 - 2.0 * h {
            p2g_lin_interior_err = p2g_lin_interior_err.max(err);
        }
    }
    MetricReport {
        case_name: "flip_p2g_g2p_linear_interior".to_string(),
        resolution: "16x16".to_string(),
        norm: "max_abs_roundtrip_err".to_string(),
        measured: p2g_lin_interior_err,
        bound: 1e-3,
        samples: xfer_sim.pos.len(),
    }
    .check_budget()
    .expect("FLIP linear P2G->G2P interior round-trip budget");
    assert!(
        p2g_lin_full_err < 0.05,
        "FLIP linear P2G->G2P full-domain error too large: {p2g_lin_full_err}"
    );

    // 2. Thin-layer Ritter dam-break at coarse and fine resolutions
    let mut ritter_failures: Vec<String> = Vec::new();
    for res in [config.coarse_resolution, config.fine_resolution] {
        let dx = inv.ritter.h0 / (res as f64);
        let mut sim = FlipSim::new_block(
            inv.ritter.lx,
            inv.ritter.ly,
            0.0,
            inv.ritter.x0,
            0.0,
            inv.ritter.h0,
            dx,
            1000.0,
            inv.ritter.g,
            true,
            &config,
        )
        .expect("create FLIP Ritter sim");

        let dt_step = 0.005_f64;
        let bin_half = 0.025;
        let mut current_step = 0usize;

        for &target_t in &config.sample_times {
            let target_steps = (target_t / dt_step).round() as usize;
            while current_step < target_steps {
                sim.step(dt_step, &config).expect("FLIP step");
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
                "FLIP Ritter front hit/neared right wall at t={target_t}: x_front_sim={x_front_sim}, lx={}",
                inv.ritter.lx
            );
            let front_rel_err = (x_front_sim - x_front_ref).abs() / (x_front_ref - inv.ritter.x0);
            if let Err(e) = (MetricReport {
                case_name: format!("flip_ritter_t{target_t:.2}"),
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
                case_name: format!("flip_ritter_t{target_t:.2}"),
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
        "FLIP Ritter budget failures:\n{}",
        ritter_failures.join("\n")
    );

    // 3. Enclosed tank grid-reconstructed occupied-volume conservation
    let mut tank_sim = FlipSim::new_block(
        inv.tank.lx,
        inv.tank.ly,
        inv.tank.fluid_x_min,
        inv.tank.fluid_x_max,
        inv.tank.fluid_y_min,
        inv.tank.fluid_y_max,
        inv.tank.spacing,
        inv.tank.rho0,
        inv.tank.gravity,
        true,
        &config,
    )
    .expect("create FLIP tank sim");
    let (_, v0) = tank_sim
        .reconstruct_occupied_volume()
        .expect("reconstruct initial occupied volume");
    let init_vol_err = (v0 - inv.tank.expected_initial_volume).abs() / inv.tank.expected_initial_volume;
    assert!(init_vol_err <= config.mass_rel_tol);

    for _ in 0..inv.tank.steps {
        tank_sim.step(inv.tank.dt, &config).expect("FLIP tank step");
    }
    let (_, v_end) = tank_sim
        .reconstruct_occupied_volume()
        .expect("reconstruct final occupied volume");
    let vol_drift = (v_end - v0).abs() / v0;
    MetricReport {
        case_name: "flip_closed_tank".to_string(),
        resolution: format!("spacing={}", inv.tank.spacing),
        norm: "grid_reconstructed_volume_rel_drift".to_string(),
        measured: vol_drift,
        bound: config.mass_rel_tol,
        samples: tank_sim.grid.cells.len(),
    }
    .check_budget()
    .expect("FLIP tank volume conservation budget");
    let frame = tank_sim.to_particle_frame(&config).expect("FLIP particle frame");
    assert_eq!(frame.particles.len(), tank_sim.pos.len());

    // 4. Negative control: disabling transfer leaves dam unpropagated and fails Ritter front budget
    let dx = inv.ritter.h0 / (config.coarse_resolution as f64);
    let mut no_xfer_sim = FlipSim::new_block(
        inv.ritter.lx,
        inv.ritter.ly,
        0.0,
        inv.ritter.x0,
        0.0,
        inv.ritter.h0,
        dx,
        1000.0,
        inv.ritter.g,
        false,
        &config,
    )
    .expect("create transfer-disabled FLIP");
    let t_last = *config.sample_times.last().unwrap();
    let steps_last = (t_last / 0.005).round() as usize;
    for _ in 0..steps_last {
        no_xfer_sim.step(0.005, &config).expect("no-xfer FLIP step");
    }
    let x_front_ref_last = inv
        .ritter
        .samples
        .iter()
        .find(|s| (s.t - t_last).abs() < 1e-9)
        .unwrap()
        .x_front;
    let no_xfer_err =
        (no_xfer_sim.front_x() - x_front_ref_last).abs() / (x_front_ref_last - inv.ritter.x0);
    assert!(
        no_xfer_err > config.front_rel_tol,
        "transfer-disabled FLIP must fail Ritter front budget, got {no_xfer_err}"
    );
}

#[test]
fn smoke_transport_projection_and_buoyancy() {
    let config = support::load_crate_config().expect("load crate config");
    let fixtures = support::InMemoryFixtures::load_from_disk(&support::crate_dir(), &config)
        .expect("load fixtures");
    let inv = fixtures.validate(&config).expect("validate fixtures");

    // 1. Manufactured rotational Gaussian scalar advection vs advection.csv
    let n_adv = 64usize;
    let h_adv = 1.0 / (n_adv as f64);
    let mut adv_sim = SmokeSim::new(
        [n_adv, n_adv, 1],
        h_adv,
        false,
        300.0,
        0.0,
        0.0,
        false,
        &config,
    )
    .expect("create advection SmokeSim");

    // Set exact solid-body rotational velocity u = -omega*(y-0.5), v = omega*(x-0.5)
    for j in 0..n_adv {
        let y = (j as f64 + 0.5) * h_adv;
        for i in 0..=n_adv {
            let _x = (i as f64) * h_adv;
            let idx = adv_sim.grid.u_idx(i, j, 0);
            adv_sim.grid.u[idx] = -inv.advection.omega * (y - 0.5);
        }
    }
    for j in 0..=n_adv {
        let _y = (j as f64) * h_adv;
        for i in 0..n_adv {
            let x = (i as f64 + 0.5) * h_adv;
            let idx = adv_sim.grid.v_idx(i, j, 0);
            adv_sim.grid.v[idx] = inv.advection.omega * (x - 0.5);
        }
    }
    let sig2 = 2.0 * inv.advection.sigma * inv.advection.sigma;
    for j in 0..n_adv {
        let y = (j as f64 + 0.5) * h_adv;
        for i in 0..n_adv {
            let x = (i as f64 + 0.5) * h_adv;
            let dx = x - inv.advection.xc0;
            let dy = y - inv.advection.yc0;
            let c = adv_sim.grid.cell_idx(i, j, 0);
            adv_sim.density[c] = (-(dx * dx + dy * dy) / sig2).exp();
        }
    }

    let dt_adv = 0.005;
    let mut step_adv = 0usize;
    let mut max_adv_l2 = 0.0f64;
    let mut times: Vec<f64> = inv.advection.samples.iter().map(|s| s.t).collect();
    times.sort_by(|a, b| a.total_cmp(b));
    times.dedup_by(|a, b| (*a - *b).abs() < 1e-9);

    for t_sample in times {
        let target_step = (t_sample / dt_adv).round() as usize;
        while step_adv < target_step {
            adv_sim
                .step_scalar_advection_only(dt_adv, &config)
                .expect("advect step");
            step_adv += 1;
        }
        let rows: Vec<_> = inv
            .advection
            .samples
            .iter()
            .filter(|s| (s.t - t_sample).abs() < 1e-9)
            .collect();
        let mut err_sq = 0.0;
        let mut ref_sq = 0.0;
        for r in &rows {
            let val = adv_sim.sample_scalar_at(&adv_sim.density, [r.x, r.y, 0.5 * h_adv]);
            let d = val - r.phi;
            err_sq += d * d;
            ref_sq += r.phi * r.phi;
        }
        let rel_l2 = (err_sq / ref_sq).sqrt();
        max_adv_l2 = max_adv_l2.max(rel_l2);
        MetricReport {
            case_name: format!("smoke_advection_t{t_sample:.1}"),
            resolution: format!("{n_adv}x{n_adv}"),
            norm: "normalized_l2_err".to_string(),
            measured: rel_l2,
            bound: config.advection_tol,
            samples: rows.len(),
        }
        .check_budget()
        .expect("smoke advection budget");
    }

    // 2. Buoyant 3D plume simulation (plume.case) + open-top outflow + buoyancy-off negative control
    let run_plume = |buoyancy_enabled: bool| -> (SmokeSim, f64, f64) {
        let mut sim = SmokeSim::new(
            [inv.plume.nx, inv.plume.ny, inv.plume.nz],
            inv.plume.spacing,
            inv.plume.open_top,
            inv.plume.ambient_temperature,
            inv.plume.buoyancy_alpha,
            inv.plume.buoyancy_beta,
            buoyancy_enabled,
            &config,
        )
        .expect("create SmokeSim plume");

        let mut max_div = 0.0f64;
        for _ in 0..inv.plume.steps {
            sim.inject_sphere_source(
                [inv.plume.source_cx, inv.plume.source_cy, inv.plume.source_cz],
                inv.plume.source_radius,
                inv.plume.emission_rate * inv.plume.dt,
                inv.plume.source_temperature,
                &config,
            )
            .expect("inject smoke source");
            let stats = sim.step(inv.plume.dt, &config).expect("smoke step");
            max_div = max_div.max(stats.dt_div_rms);
        }
        let centroid_y = sim.density_centroid_y();
        (sim, centroid_y, max_div)
    };

    let (plume_on, centroid_on, max_div_on) = run_plume(true);
    let (_plume_off, centroid_off, max_div_off) = run_plume(false);

    assert!(plume_on.total_density() > 0.0, "plume must emit positive density");
    assert!(
        centroid_on > inv.plume.source_cy + 0.10,
        "buoyant plume centroid_y={centroid_on} must rise significantly above source_cy={}",
        inv.plume.source_cy
    );
    assert!(
        centroid_on > centroid_off + 0.08,
        "buoyancy toggle must raise centroid: on={centroid_on} off={centroid_off}"
    );
    assert!(
        plume_on.top_outflow_flux() > 0.0,
        "open-top plume must produce positive upward outflow flux"
    );

    MetricReport {
        case_name: "smoke_plume_projection".to_string(),
        resolution: format!("{}x{}x{}", inv.plume.nx, inv.plume.ny, inv.plume.nz),
        norm: "max_step_dt_div_rms".to_string(),
        measured: max_div_on.max(max_div_off),
        bound: config.divergence_tol,
        samples: inv.plume.steps,
    }
    .check_budget()
    .expect("smoke plume divergence budget");
}

#[test]
fn fire_source_and_transport_budget() {
    let config = support::load_crate_config().expect("load crate config");
    let fixtures = support::InMemoryFixtures::load_from_disk(&support::crate_dir(), &config)
        .expect("load fixtures");
    let inv = fixtures.validate(&config).expect("validate fixtures");

    // 1. Single-cell closed-form reaction balance
    let mut single = FireSim::new(
        [1, 1, 1],
        inv.fire.spacing,
        false,
        inv.fire.ambient_temp,
        inv.fire.ignition_temp,
        inv.fire.burn_rate,
        inv.fire.heat_release,
        inv.fire.soot_yield,
        inv.fire.buoyancy_alpha,
        inv.fire.buoyancy_beta,
        true,
        &config,
    )
    .expect("create single-cell FireSim");
    single.fuel[0] = inv.fire.single_cell_fuel0;
    single.smoke.temperature[0] = inv.fire.single_cell_temp0;

    let consumed = single
        .reaction_only_step(inv.fire.single_cell_dt, &config)
        .expect("single-cell reaction step");
    let react_err = (consumed - inv.fire.expected_d_fuel)
        .abs()
        .max((single.fuel[0] - inv.fire.expected_fuel1).abs())
        .max((single.smoke.temperature[0] - inv.fire.expected_temp1).abs())
        .max((single.smoke.density[0] - inv.fire.expected_soot1).abs());
    MetricReport {
        case_name: "fire_single_cell_balance".to_string(),
        resolution: "1x1x1".to_string(),
        norm: "max_abs_balance_err".to_string(),
        measured: react_err,
        bound: 1e-12,
        samples: 4,
    }
    .check_budget()
    .expect("single-cell fire balance");

    // 2. Zero-fuel negative control: cannot spontaneously burn
    let mut zero_fuel = FireSim::new(
        [1, 1, 1],
        inv.fire.spacing,
        false,
        inv.fire.ambient_temp,
        inv.fire.ignition_temp,
        inv.fire.burn_rate,
        inv.fire.heat_release,
        inv.fire.soot_yield,
        inv.fire.buoyancy_alpha,
        inv.fire.buoyancy_beta,
        true,
        &config,
    )
    .expect("create zero-fuel FireSim");
    zero_fuel.fuel[0] = 0.0;
    zero_fuel.smoke.temperature[0] = inv.fire.single_cell_temp0;
    let z_consumed = zero_fuel
        .reaction_only_step(inv.fire.single_cell_dt, &config)
        .expect("zero-fuel step");
    assert_eq!(z_consumed, inv.fire.zero_fuel_expected_d_fuel);
    assert_eq!(
        zero_fuel.smoke.temperature[0],
        inv.fire.zero_fuel_expected_temp1
    );
    assert_eq!(zero_fuel.smoke.density[0], 0.0);

    // 3. Reaction-disabled negative control
    let mut no_react = FireSim::new(
        [1, 1, 1],
        inv.fire.spacing,
        false,
        inv.fire.ambient_temp,
        inv.fire.ignition_temp,
        inv.fire.burn_rate,
        inv.fire.heat_release,
        inv.fire.soot_yield,
        inv.fire.buoyancy_alpha,
        inv.fire.buoyancy_beta,
        false,
        &config,
    )
    .expect("create reaction-disabled FireSim");
    no_react.fuel[0] = inv.fire.single_cell_fuel0;
    no_react.smoke.temperature[0] = inv.fire.single_cell_temp0;
    let nr_consumed = no_react
        .reaction_only_step(inv.fire.single_cell_dt, &config)
        .expect("no-reaction step");
    assert_eq!(nr_consumed, 0.0);
    assert_eq!(no_react.fuel[0], inv.fire.single_cell_fuel0);
    assert_eq!(no_react.smoke.temperature[0], inv.fire.single_cell_temp0);

    // 4. Coupled 3D fire transport: nonincreasing fuel without injection, positive heat release, rising hot smoke
    let mut fire = FireSim::new(
        [inv.fire.nx, inv.fire.ny, inv.fire.nz],
        inv.fire.spacing,
        inv.fire.open_top,
        inv.fire.ambient_temp,
        inv.fire.ignition_temp,
        inv.fire.burn_rate,
        inv.fire.heat_release,
        inv.fire.soot_yield,
        inv.fire.buoyancy_alpha,
        inv.fire.buoyancy_beta,
        true,
        &config,
    )
    .expect("create 3D FireSim");
    fire.inject_fuel_and_heat(
        [inv.fire.source_cx, inv.fire.source_cy, inv.fire.source_cz],
        inv.fire.source_radius,
        1.0,
        600.0,
        &config,
    )
    .expect("inject initial fire fuel");

    let mut prev_fuel = fire.total_fuel();
    assert!(prev_fuel > 0.0);
    let mut total_consumed = 0.0;
    let mut max_div = 0.0f64;
    let mut peak_temp = inv.fire.ambient_temp;

    for _ in 0..inv.fire.steps {
        let stats = fire.step(inv.fire.dt, &config).expect("fire 3D step");
        total_consumed += stats.fuel_consumed;
        max_div = max_div.max(stats.projection.dt_div_rms);
        peak_temp = peak_temp.max(stats.peak_temperature);
        let cur_fuel = fire.total_fuel();
        assert!(
            cur_fuel <= prev_fuel + 1e-12,
            "total fuel must be nonincreasing without injection: cur={cur_fuel} prev={prev_fuel}"
        );
        prev_fuel = cur_fuel;
    }

    assert!(total_consumed > 0.0, "fire must consume fuel");
    assert!(
        peak_temp > 600.0,
        "fire heat release must raise temperature above initial 600K, got {peak_temp}"
    );
    assert!(
        fire.smoke.total_density() > 0.0 && fire.smoke.density_centroid_y() > inv.fire.source_cy,
        "fire must produce rising hot soot"
    );

    MetricReport {
        case_name: "fire_coupled_3d_projection".to_string(),
        resolution: format!("{}x{}x{}", inv.fire.nx, inv.fire.ny, inv.fire.nz),
        norm: "max_step_dt_div_rms".to_string(),
        measured: max_div,
        bound: config.divergence_tol,
        samples: inv.fire.steps,
    }
    .check_budget()
    .expect("fire 3D divergence budget");
}

#[test]
fn flip_empirical_constant_sensitivity() {
    use fluids::flip::{DEFAULT_PIC_FLIP_BLEND_TAU_S, DEFAULT_THIN_SHEET_GRAVITY_SCALE};

    let config = support::load_crate_config().expect("load crate config");
    let fixtures = support::InMemoryFixtures::load_from_disk(&support::crate_dir(), &config)
        .expect("load fixtures");
    let inv = fixtures.validate(&config).expect("validate fixtures");

    let run_dam = |thin_scale: f64, tau_s: f64| -> (f64, f64) {
        let dx = inv.ritter.h0 / (config.coarse_resolution as f64);
        let mut sim = FlipSim::new_block(
            inv.ritter.lx,
            inv.ritter.ly,
            0.0,
            inv.ritter.x0,
            0.0,
            inv.ritter.h0,
            dx,
            1000.0,
            inv.ritter.g,
            true,
            &config,
        )
        .expect("create FLIP sensitivity sim");
        sim.thin_sheet_gravity_scale = thin_scale;
        sim.pic_flip_blend_tau_s = tau_s;

        let dt_step = 0.005_f64;
        let n_steps = (0.54 / dt_step).round() as usize;
        for _ in 0..n_steps {
            sim.step(dt_step, &config).expect("FLIP step");
        }
        let ke: f64 = sim
            .vel
            .iter()
            .map(|v| 0.5 * sim.rho0 * sim.particle_volume * (v[0] * v[0] + v[1] * v[1]))
            .sum();
        (sim.front_x(), ke)
    };

    // 1. Sensitivity to `thin_sheet_gravity_scale` (default 0.72)
    let (front_lo, ke_lo) = run_dam(0.50, DEFAULT_PIC_FLIP_BLEND_TAU_S);
    let (front_def, ke_def) = run_dam(DEFAULT_THIN_SHEET_GRAVITY_SCALE, DEFAULT_PIC_FLIP_BLEND_TAU_S);
    let (front_hi, ke_hi) = run_dam(1.00, DEFAULT_PIC_FLIP_BLEND_TAU_S);
    assert!(
        (front_hi - front_def).abs() > 1e-4 || (ke_hi - ke_def).abs() > 1e-3,
        "thin_sheet_gravity_scale=1.0 vs 0.72 must measurably change dam-break dynamics: front=({front_lo:.4}, {front_def:.4}, {front_hi:.4}) ke=({ke_lo:.3}, {ke_def:.3}, {ke_hi:.3})"
    );
    assert!(
        (front_lo - front_def).abs() > 1e-4 || (ke_lo - ke_def).abs() > 1e-3,
        "thin_sheet_gravity_scale=0.50 vs 0.72 must measurably change dam-break dynamics"
    );

    // 2. Sensitivity to `pic_flip_blend_tau_s` (default 0.30s in exp(-sub_dt / tau))
    // On a zero-gravity closed-tank vortex field, smaller tau produces smaller flip_alpha
    // (more PIC damping) and strictly lower retained kinetic energy & sub-grid velocity variance.
    let run_vortex_ke = |tau_s: f64| -> (f64, f64) {
        let mut sim = FlipSim::new_block(
            0.4, 0.4, 0.0, 0.4, 0.0, 0.4, 0.025, 1000.0, 0.0, true, &config,
        )
        .expect("create vortex FLIP sim");
        sim.flip_ratio = 0.50;
        sim.pic_flip_blend_tau_s = tau_s;
        for (p, pv) in sim.pos.iter().zip(sim.vel.iter_mut()) {
            let x = p[0] / 0.4;
            let y = p[1] / 0.4;
            pv[0] = (std::f64::consts::PI * x).sin() * (std::f64::consts::PI * y).cos() * 2.0;
            pv[1] = -(std::f64::consts::PI * x).cos() * (std::f64::consts::PI * y).sin() * 2.0;
        }
        for _ in 0..20 {
            sim.step(0.005, &config).expect("vortex FLIP step");
        }
        let ke: f64 = sim
            .vel
            .iter()
            .map(|v| 0.5 * sim.rho0 * sim.particle_volume * (v[0] * v[0] + v[1] * v[1]))
            .sum();
        let p2g = sim.p2g_transfer_velocity().expect("p2g");
        let disp: f64 = sim
            .pos
            .iter()
            .zip(sim.vel.iter())
            .map(|(&p, &v)| {
                let g = sim.g2p_sample_velocity(&p2g.u, &p2g.v, p);
                let dx = v[0] - g[0];
                let dy = v[1] - g[1];
                dx * dx + dy * dy
            })
            .sum::<f64>()
            / (sim.pos.len() as f64);
        (ke, disp)
    };
    let (ke_damped, disp_damped) = run_vortex_ke(0.005);
    let (ke_mid, disp_mid) = run_vortex_ke(DEFAULT_PIC_FLIP_BLEND_TAU_S);
    let (ke_undamped, disp_undamped) = run_vortex_ke(10.0);
    assert!(
        ke_damped < ke_mid && ke_mid < ke_undamped,
        "smaller pic_flip_blend_tau_s must increase PIC viscous damping (reduce KE): ke_damped={ke_damped:.6} < ke_mid={ke_mid:.6} < ke_undamped={ke_undamped:.6}"
    );
    assert!(
        disp_damped < disp_mid && disp_mid < disp_undamped,
        "smaller pic_flip_blend_tau_s must damp particle-vs-grid dispersion: disp_damped={disp_damped:.6} < disp_mid={disp_mid:.6} < disp_undamped={disp_undamped:.6}"
    );
}
