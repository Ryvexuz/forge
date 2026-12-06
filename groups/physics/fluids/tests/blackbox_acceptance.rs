use std::path::Path;

use fluids::config::{FluidsConfig, discover_broadsword_root};
use fluids::fire::FireSim;
use fluids::harness::{
    FluidsError, GridChannel, GridFrame, ParticleFrame, ParticleRecord,
};
use fluids::pressure::{CellKind, MacGrid, PressureSolver};
use fluids::smoke::SmokeSim;
use fluids::volume::{
    VolumeCamera, VolumeGrid, VolumeRenderParams, decode_ppm_p6, render_volume_ppm,
};

fn crate_dir() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

#[test]
fn blackbox_config_discovery_and_frame_roundtrip() {
    let config =
        FluidsConfig::load_from_crate_dir(crate_dir()).expect("load fluids broadsword.toml");
    let discovered = discover_broadsword_root(crate_dir(), config.max_root_search_levels)
        .expect("discover broadsword root");
    assert!(
        discovered.scratch_dir.ends_with("scratch"),
        "expected scratch_dir to end with 'scratch', got {}",
        discovered.scratch_dir.display()
    );
    assert_eq!(discovered.scratch_dir, discovered.root_dir.join("scratch"));

    // 1. GridFrame (F33G) round-trip + truncation / trailing-garbage rejection.
    let dims = [4, 3, 2];
    let n_cells = dims[0] * dims[1] * dims[2];
    let grid_vals: Vec<f64> = (0..n_cells).map(|i| (i as f64) * 0.125).collect();
    let grid_frame = GridFrame::new(
        dims,
        0.05,
        0.25,
        GridChannel::Density,
        grid_vals,
        &config,
    )
    .expect("construct GridFrame");

    let grid_bytes = grid_frame.encode(&config).expect("encode F33G");
    assert!(grid_bytes.starts_with(b"F33G"));
    let decoded_grid =
        GridFrame::decode_exact(&grid_bytes, &config).expect("decode F33G round-trip");
    assert_eq!(decoded_grid, grid_frame);

    let mut grid_trailing = grid_bytes.clone();
    grid_trailing.extend_from_slice(&[0xAA, 0xBB]);
    assert!(matches!(
        GridFrame::decode_exact(&grid_trailing, &config),
        Err(FluidsError::UnsupportedFormat { .. })
    ));
    assert!(matches!(
        GridFrame::decode_exact(&grid_bytes[..grid_bytes.len() - 1], &config),
        Err(FluidsError::IncompleteArtifact { .. })
    ));

    // 2. ParticleFrame (F33P) round-trip + truncation / trailing-garbage rejection.
    let particles = vec![
        ParticleRecord {
            x: 0.1,
            y: 0.2,
            z: 0.3,
            vx: 1.0,
            vy: -0.5,
            vz: 0.25,
            density: 1000.0,
            mass: 0.008,
        },
        ParticleRecord {
            x: 0.4,
            y: 0.15,
            z: 0.2,
            vx: -0.25,
            vy: 0.75,
            vz: -0.1,
            density: 998.5,
            mass: 0.008,
        },
    ];
    let p_frame = ParticleFrame::new(0.5, particles, &config).expect("construct ParticleFrame");
    let p_bytes = p_frame.encode(&config).expect("encode F33P");
    assert!(p_bytes.starts_with(b"F33P"));
    let decoded_p =
        ParticleFrame::decode_exact(&p_bytes, &config).expect("decode F33P round-trip");
    assert_eq!(decoded_p, p_frame);

    let mut p_trailing = p_bytes.clone();
    p_trailing.push(0x00);
    assert!(matches!(
        ParticleFrame::decode_exact(&p_trailing, &config),
        Err(FluidsError::UnsupportedFormat { .. })
    ));
    assert!(matches!(
        ParticleFrame::decode_exact(&p_bytes[..p_bytes.len() - 4], &config),
        Err(FluidsError::IncompleteArtifact { .. })
    ));
}

#[test]
fn blackbox_pressure_solver_open_top_and_nonconvergence() {
    let config =
        FluidsConfig::load_from_crate_dir(crate_dir()).expect("load fluids broadsword.toml");
    let dt = 0.01;
    let rho = 1.0;

    // 1. Open-top grid projection reduces divergence within budget.
    let mut grid = MacGrid::new([6, 6, 4], 0.1, true, &config).expect("create open-top MacGrid");
    for k in 0..grid.nz {
        for j in 0..grid.ny {
            for i in 1..grid.nx {
                let idx = grid.u_idx(i, j, k);
                grid.u[idx] = ((i as f64) * 0.3) - ((j as f64) * 0.15);
            }
        }
    }
    for k in 0..grid.nz {
        for j in 1..=grid.ny {
            for i in 0..grid.nx {
                let idx = grid.v_idx(i, j, k);
                grid.v[idx] = 0.25 * (j as f64) / (grid.ny as f64);
            }
        }
    }

    let pre_div = grid.dt_divergence_rms(dt).expect("pre-projection div");
    assert!(pre_div > config.divergence_tol);

    let stats = PressureSolver::project(&mut grid, dt, rho, &config)
        .expect("open-top pressure projection should succeed");
    assert!(stats.fluid_cells > 0);
    assert!(stats.rel_residual <= config.residual_tol);
    assert!(stats.dt_div_rms <= config.divergence_tol);
    assert!(grid.dt_divergence_rms(dt).expect("post div") <= config.divergence_tol);
    assert!(grid.u.iter().all(|v| v.is_finite()));
    assert!(grid.v.iter().all(|v| v.is_finite()));
    assert!(grid.w.iter().all(|v| v.is_finite()));
    assert!(grid.p.iter().all(|v| v.is_finite()));

    // 2. NonConvergence with max_iterations = 1 leaves grid state completely unchanged.
    let mut hard_grid =
        MacGrid::new([16, 16, 8], 0.05, true, &config).expect("create larger MacGrid");
    for k in 0..hard_grid.nz {
        for j in 0..hard_grid.ny {
            for i in 1..hard_grid.nx {
                let idx = hard_grid.u_idx(i, j, k);
                hard_grid.u[idx] = ((i + j * 3 + k * 7) as f64).sin();
            }
        }
    }
    // Keep top row Air so there's a mixed boundary system that needs >1 PCG iteration.
    for k in 0..hard_grid.nz {
        for i in 0..hard_grid.nx {
            let top = hard_grid.cell_idx(i, hard_grid.ny - 1, k);
            hard_grid.cells[top] = CellKind::Air;
        }
    }
    let snapshot_before = hard_grid.clone();
    let mut one_iter_cfg = config.clone();
    one_iter_cfg.max_iterations = 1;

    let err = PressureSolver::project(&mut hard_grid, dt, rho, &one_iter_cfg)
        .expect_err("1-iteration PCG must fail with NonConvergence");
    assert!(
        matches!(err, FluidsError::NonConvergence { .. }),
        "expected NonConvergence, got {err:?}"
    );
    assert_eq!(
        hard_grid, snapshot_before,
        "failed PressureSolver::project must leave MacGrid unchanged"
    );
}

#[test]
fn blackbox_smoke_and_fire_zero_fuel_and_oob_fail_closed() {
    let config =
        FluidsConfig::load_from_crate_dir(crate_dir()).expect("load fluids broadsword.toml");
    let dt = 0.01;
    let ambient = 300.0;

    // 1. SmokeSim steps cleanly and satisfies projection divergence tolerance.
    let mut smoke =
        SmokeSim::new([6, 8, 6], 0.1, true, ambient, 0.2, 0.05, true, &config)
            .expect("construct SmokeSim");
    smoke
        .inject_sphere_source([0.3, 0.2, 0.3], 0.15, 2.0, 500.0, &config)
        .expect("inject smoke source");
    for step in 0..5 {
        let stats = smoke
            .step(dt, &config)
            .unwrap_or_else(|e| panic!("smoke step {step} failed: {e}"));
        assert!(stats.dt_div_rms <= config.divergence_tol);
        assert!(smoke.density.iter().all(|&d| d.is_finite() && d >= 0.0));
        assert!(
            smoke
                .temperature
                .iter()
                .all(|&t| t.is_finite() && t >= ambient)
        );
    }
    assert!(smoke.time > 0.0);

    // 2. FireSim with zero fuel leaves temperature unchanged and burns zero fuel.
    let mut zero_fuel_fire = FireSim::new(
        [6, 6, 6],
        0.1,
        true,
        ambient,
        500.0,
        2.0,
        400.0,
        0.5,
        0.1,
        0.05,
        true,
        &config,
    )
    .expect("construct FireSim");

    let consumed_react = zero_fuel_fire
        .reaction_only_step(dt, &config)
        .expect("zero-fuel reaction_only_step");
    assert_eq!(consumed_react, 0.0);
    assert!(
        zero_fuel_fire
            .smoke
            .temperature
            .iter()
            .all(|&t| t == ambient),
        "zero-fuel reaction must not raise temperature"
    );

    let stats_zero = zero_fuel_fire
        .step(dt, &config)
        .expect("zero-fuel full step");
    assert_eq!(stats_zero.fuel_consumed, 0.0);
    assert!(
        zero_fuel_fire
            .smoke
            .temperature
            .iter()
            .all(|&t| t == ambient),
        "zero-fuel step must leave temperature unchanged"
    );
    assert!(
        zero_fuel_fire.smoke.density.iter().all(|&d| d == 0.0),
        "zero-fuel step must produce zero soot"
    );

    // 3. Out-of-band heat_release fails with FluidsError::OutOfBand without clamping or mutating state.
    assert!(matches!(
        FireSim::new(
            [6, 6, 6],
            0.1,
            true,
            ambient,
            500.0,
            2.0,
            1e9,
            0.5,
            0.1,
            0.05,
            true,
            &config,
        ),
        Err(FluidsError::OutOfBand { .. })
    ));

    let mut oob_fire = FireSim::new(
        [6, 6, 6],
        0.1,
        true,
        ambient,
        500.0,
        10.0,
        1e5,
        0.5,
        0.1,
        0.05,
        true,
        &config,
    )
    .expect("construct bounded FireSim");
    oob_fire
        .inject_fuel_and_heat([0.3, 0.3, 0.3], 0.2, 5.0, 600.0, &config)
        .expect("inject fuel and heat");

    // Configure heat_release so combustion produces temperature > config.temperature_max (1e4).
    oob_fire.heat_release = 5e5;
    let fuel_before = oob_fire.fuel.clone();
    let temp_before = oob_fire.smoke.temperature.clone();
    let rho_before = oob_fire.smoke.density.clone();
    let time_before = oob_fire.smoke.time;

    let react_err = oob_fire
        .reaction_only_step(dt, &config)
        .expect_err("out-of-band heat_release reaction_only_step must fail");
    assert!(
        matches!(react_err, FluidsError::OutOfBand { .. }),
        "expected OutOfBand, got {react_err:?}"
    );
    assert_eq!(oob_fire.fuel, fuel_before);
    assert_eq!(oob_fire.smoke.temperature, temp_before);
    assert_eq!(oob_fire.smoke.density, rho_before);
    assert_eq!(oob_fire.smoke.time, time_before);

    let step_err = oob_fire
        .step(dt, &config)
        .expect_err("out-of-band heat_release step must fail");
    assert!(
        matches!(step_err, FluidsError::OutOfBand { .. }),
        "expected OutOfBand, got {step_err:?}"
    );
    assert_eq!(oob_fire.fuel, fuel_before);
    assert_eq!(oob_fire.smoke.temperature, temp_before);
    assert_eq!(oob_fire.smoke.density, rho_before);
    assert_eq!(oob_fire.smoke.time, time_before);
}

#[test]
fn blackbox_volume_render_empty_and_nonempty_ppm() {
    let config =
        FluidsConfig::load_from_crate_dir(crate_dir()).expect("load fluids broadsword.toml");

    let nx = 4;
    let ny = 4;
    let nz = 4;
    let spacing = 0.1;
    let empty_density = vec![0.0; nx * ny * nz];
    let empty_grid = VolumeGrid {
        nx,
        ny,
        nz,
        spacing,
        origin: [0.0, 0.0, 0.0],
        density: &empty_density,
        temperature: None,
    };

    let camera = VolumeCamera {
        origin: [0.2, 0.2, -0.5],
        forward: [0.0, 0.0, 1.0],
        right: [1.0, 0.0, 0.0],
        up: [0.0, 1.0, 0.0],
        width: 16,
        height: 12,
        ortho_width: 0.6,
        ortho_height: 0.45,
    };
    let bg = [17u8, 42u8, 99u8];
    let params = VolumeRenderParams {
        sigma: 2.0,
        step_size: 0.02,
        scatter_color: [0.9, 0.9, 0.95],
        background_rgb: bg,
        ambient_temperature: 300.0,
        emission_scale: 0.0,
    };

    // 1. Empty volume renders exact configured background RGB everywhere.
    let empty_ppm =
        render_volume_ppm(&empty_grid, &camera, &params, &config).expect("render empty volume");
    assert!(empty_ppm.starts_with(b"P6\n16 12\n255\n"));
    let decoded_empty = decode_ppm_p6(&empty_ppm).expect("decode empty PPM");
    assert_eq!(decoded_empty.width, 16);
    assert_eq!(decoded_empty.height, 12);
    assert_eq!(decoded_empty.pixels.len(), 16 * 12 * 3);
    let (rgb_chunks, rem) = decoded_empty.pixels.as_chunks::<3>();
    assert!(rem.is_empty());
    for rgb in rgb_chunks {
        assert_eq!(
            rgb, &bg,
            "empty volume pixel drifted from configured background"
        );
    }

    // 2. Non-empty volume produces valid P6 PPM bytes distinct from background.
    let full_density = vec![2.5; nx * ny * nz];
    let full_grid = VolumeGrid {
        nx,
        ny,
        nz,
        spacing,
        origin: [0.0, 0.0, 0.0],
        density: &full_density,
        temperature: None,
    };
    let full_ppm =
        render_volume_ppm(&full_grid, &camera, &params, &config).expect("render non-empty volume");
    assert!(full_ppm.starts_with(b"P6\n16 12\n255\n"));
    let decoded_full = decode_ppm_p6(&full_ppm).expect("decode non-empty PPM");
    assert_eq!(decoded_full.width, 16);
    assert_eq!(decoded_full.height, 12);
    assert_eq!(decoded_full.pixels.len(), 16 * 12 * 3);
    assert_ne!(
        decoded_full.pixels, decoded_empty.pixels,
        "non-empty absorbing/scattering volume must differ from empty background"
    );
}
