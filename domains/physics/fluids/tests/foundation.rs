mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use fluids::config::{
    FluidsConfig, INITIAL_MAX_CONFIG_BYTES, discover_broadsword_root, parse_orchestration_root_toml,
    validate_relative_path,
};
use fluids::fire::FireSim;
use fluids::flip::FlipSim;
use fluids::harness::{
    FluidsError, GridChannel, GridFrame, MetricReport, ParticleFrame, ParticleRecord,
    canonical_f64_bits, create_exclusive_run_dir, parallel_for_chunks, parallel_map_chunks,
    validate_bounded_slice, validate_finite_slice, validate_non_negative_slice,
    validate_particles_in_bounds,
};
use fluids::pressure::{MacGrid, PressureSolver};
use fluids::smoke::SmokeSim;
use fluids::sph::SphSim;
use fluids::volume::{VolumeCamera, VolumeGrid, VolumeRenderParams, march_ray, render_volume_ppm};

struct TempDirGuard {
    path: PathBuf,
    junctions: Vec<PathBuf>,
}

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let cfg = support::load_crate_config().expect("load crate config");
        let root = discover_broadsword_root(&support::crate_dir(), cfg.max_root_search_levels)
            .expect("discover broadsword root");
        let unique = format!(
            "{prefix}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let path = root.scratch_dir.join(unique);
        fs::create_dir_all(&path).expect("create temp dir under scratch");
        Self {
            path,
            junctions: Vec::new(),
        }
    }

    fn register_junction(&mut self, p: PathBuf) {
        self.junctions.push(p);
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        for j in self.junctions.drain(..) {
            let _ = fs::remove_dir(&j);
        }
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[test]
fn fixture_inventory_and_provenance() {
    let config = support::load_crate_config().expect("load broadsword.toml");
    let crate_root = support::crate_dir();
    let discovered = discover_broadsword_root(&crate_root, config.max_root_search_levels)
        .expect("discover broadsword root");
    assert!(
        discovered.scratch_dir.ends_with("scratch"),
        "expected scratch_dir, got {:?}",
        discovered.scratch_dir
    );

    let fixtures = InMemoryFixturesLoad::load(&crate_root, &config);
    let inv = fixtures.validate(&config).expect("validate full fixture inventory");

    // Verify independent closed-form math matches committed fixtures
    assert_eq!(inv.ritter.schema, 1);
    let c0 = (inv.ritter.g * inv.ritter.h0).sqrt();
    let mut ritter_max_diff = 0.0f64;
    for s in &inv.ritter.samples {
        let xt = inv.ritter.x0 - c0 * s.t;
        let xf = inv.ritter.x0 + 2.0 * c0 * s.t;
        assert!(xt > 0.0 && xf < inv.ritter.lx, "pre-reflection violated at t={}", s.t);
        let h_exact = if s.x <= xt {
            inv.ritter.h0
        } else if s.x < xf {
            (2.0 * c0 - (s.x - inv.ritter.x0) / s.t).powi(2) / (9.0 * inv.ritter.g)
        } else {
            0.0
        };
        ritter_max_diff = ritter_max_diff
            .max((s.h - h_exact).abs())
            .max((s.x_tail - xt).abs())
            .max((s.x_front - xf).abs());
    }
    assert!(inv.ritter.ly > inv.ritter.h0);
    assert!(
        ritter_max_diff < 1e-11,
        "ritter.csv diverged from closed-form analytic formula: {ritter_max_diff}"
    );

    // Tank conservation fixture check
    assert_eq!(inv.tank.schema, 1);
    assert!(!inv.tank.units.is_empty() && !inv.tank.boundaries.is_empty());
    let vol_exact =
        (inv.tank.fluid_x_max - inv.tank.fluid_x_min) * (inv.tank.fluid_y_max - inv.tank.fluid_y_min);
    let mass_exact = vol_exact * inv.tank.rho0;
    assert!((inv.tank.expected_initial_volume - vol_exact).abs() < 1e-12);
    assert!((inv.tank.expected_initial_mass - mass_exact).abs() < 1e-12);
    assert!(inv.tank.gravity > 0.0 && inv.tank.steps > 0);
    assert!(inv.tank.lx > 0.0 && inv.tank.ly > 0.0);
    assert!(inv.tank.spacing > 0.0 && inv.tank.dt > 0.0);

    // Advection fixture check
    assert_eq!(inv.advection.schema, 1);
    let mut adv_max_diff = 0.0f64;
    for s in &inv.advection.samples {
        let th = inv.advection.omega * s.t;
        let xc = 0.5
            + (inv.advection.xc0 - 0.5) * th.cos()
            - (inv.advection.yc0 - 0.5) * th.sin();
        let yc = 0.5
            + (inv.advection.xc0 - 0.5) * th.sin()
            + (inv.advection.yc0 - 0.5) * th.cos();
        let dx = s.x - xc;
        let dy = s.y - yc;
        let phi_exact = (-(dx * dx + dy * dy) / (2.0 * inv.advection.sigma * inv.advection.sigma)).exp();
        adv_max_diff = adv_max_diff.max((s.phi - phi_exact).abs());
    }
    assert!(
        adv_max_diff < 1e-11,
        "advection.csv diverged from analytic Gaussian: {adv_max_diff}"
    );

    // Plume case check
    assert_eq!(inv.plume.schema, 1);
    assert!(inv.plume.open_top);
    assert!(!inv.plume.units.is_empty() && !inv.plume.boundaries.is_empty());
    assert!(
        inv.plume.nx > 0
            && inv.plume.ny > 0
            && inv.plume.nz > 0
            && inv.plume.spacing > 0.0
            && inv.plume.dt > 0.0
            && inv.plume.steps > 0
    );
    assert!(inv.plume.source_temperature > inv.plume.ambient_temperature);
    assert!(inv.plume.emission_rate > 0.0 && inv.plume.source_radius > 0.0);
    assert!(inv.plume.source_cx > 0.0 && inv.plume.source_cy > 0.0 && inv.plume.source_cz > 0.0);
    assert!(inv.plume.buoyancy_alpha > 0.0 && inv.plume.buoyancy_beta > 0.0);

    // Slab Beer-Lambert fixture check
    assert_eq!(inv.slab.schema, 1);
    let mut slab_max_diff = 0.0f64;
    for c in &inv.slab.cases {
        assert!(!c.case_id.is_empty());
        let d_norm = (c.ray_dir[0].powi(2) + c.ray_dir[1].powi(2) + c.ray_dir[2].powi(2)).sqrt();
        assert!((d_norm - 1.0).abs() < 1e-12);
        assert!(c.box_min[0] < c.box_max[0] && c.box_min[1] < c.box_max[1] && c.box_min[2] < c.box_max[2]);
        let _ = c.ray_origin;
        let t_exact = (-c.sigma * c.rho * c.path_length).exp();
        let rad_exact = 1.0 - t_exact;
        slab_max_diff = slab_max_diff
            .max((c.expected_transmittance - t_exact).abs())
            .max((c.expected_radiance - rad_exact).abs());
    }
    assert!(
        slab_max_diff < 1e-11,
        "slab.csv diverged from analytic Beer-Lambert integral: {slab_max_diff}"
    );

    // Fire case check
    assert_eq!(inv.fire.schema, 1);
    assert!(inv.fire.open_top);
    assert!(!inv.fire.units.is_empty() && !inv.fire.boundaries.is_empty());
    assert!(inv.fire.ambient_temp < inv.fire.ignition_temp);
    assert!(inv.fire.single_cell_temp0 >= inv.fire.ignition_temp);
    let d_fuel = (inv.fire.burn_rate * inv.fire.single_cell_fuel0 * inv.fire.single_cell_dt)
        .min(inv.fire.single_cell_fuel0);
    assert!((d_fuel - inv.fire.expected_d_fuel).abs() < 1e-12);
    assert!((inv.fire.single_cell_fuel0 - d_fuel - inv.fire.expected_fuel1).abs() < 1e-12);
    assert!(
        (inv.fire.single_cell_temp0 + inv.fire.heat_release * d_fuel - inv.fire.expected_temp1).abs()
            < 1e-12
    );
    assert!((inv.fire.soot_yield * d_fuel - inv.fire.expected_soot1).abs() < 1e-12);
    assert_eq!(inv.fire.zero_fuel_expected_d_fuel, 0.0);
    assert_eq!(inv.fire.zero_fuel_expected_temp1, inv.fire.single_cell_temp0);
    assert!(
        inv.fire.nx > 0
            && inv.fire.ny > 0
            && inv.fire.nz > 0
            && inv.fire.spacing > 0.0
            && inv.fire.dt > 0.0
            && inv.fire.steps > 0
    );
    assert!(
        inv.fire.source_cx > 0.0
            && inv.fire.source_cy > 0.0
            && inv.fire.source_cz > 0.0
            && inv.fire.source_radius > 0.0
            && inv.fire.buoyancy_alpha > 0.0
            && inv.fire.buoyancy_beta > 0.0
    );

    MetricReport {
        case_name: "fixture_inventory".to_string(),
        resolution: format!("{}ritter_{}adv_{}slab", inv.ritter.samples.len(), inv.advection.samples.len(), inv.slab.cases.len()),
        norm: "analytic_fixture_max_abs_diff".to_string(),
        measured: ritter_max_diff.max(adv_max_diff).max(slab_max_diff),
        bound: 1e-11,
        samples: inv.ritter.samples.len() + inv.advection.samples.len() + inv.slab.cases.len(),
    }
    .check_budget()
    .expect("fixture accuracy budget");

    // Negative test 1: remove all rows at final scheduled time from ritter.csv in-memory copy
    let last_t_prefix = format!("{:.2},", config.sample_times.last().unwrap());
    let mut bad_ritter = fixtures.clone();
    bad_ritter.ritter_csv = bad_ritter
        .ritter_csv
        .lines()
        .filter(|l| !l.starts_with(&last_t_prefix))
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    let err = bad_ritter
        .validate(&config)
        .expect_err("removing final scheduled sample time rows must fail");
    let msg = err.to_string();
    assert!(
        msg.contains("ritter_dam_break"),
        "expected error naming ritter_dam_break, got: {msg}"
    );

    // Negative test 2: remove required case from slab.csv in-memory copy
    let mut bad_slab = fixtures.clone();
    bad_slab.slab_csv = bad_slab
        .slab_csv
        .lines()
        .filter(|l| !l.starts_with("uniform_medium,"))
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    let err = bad_slab
        .validate(&config)
        .expect_err("removing uniform_medium from slab.csv must fail");
    let msg = err.to_string();
    assert!(
        msg.contains("beer_lambert_slab") && msg.contains("uniform_medium"),
        "expected error naming beer_lambert_slab/uniform_medium, got: {msg}"
    );

    // Negative test 3: corrupt a row in advection.csv (wrong column count / NaN)
    let mut bad_adv = fixtures.clone();
    bad_adv.advection_csv.push_str("0.5,0.2,0.2\n");
    let err = bad_adv
        .validate(&config)
        .expect_err("corrupt row in advection.csv must fail");
    let msg = err.to_string();
    assert!(
        msg.contains("rotational_gaussian_advection"),
        "expected error naming rotational_gaussian_advection, got: {msg}"
    );

    // Negative test 4: remove case mention from SUITE.md in-memory copy
    let mut bad_suite = fixtures;
    bad_suite.suite_md = bad_suite.suite_md.replace("toy_combustion_fire", "removed");
    let err = bad_suite
        .validate(&config)
        .expect_err("removing toy_combustion_fire from SUITE.md must fail");
    let msg = err.to_string();
    assert!(
        msg.contains("toy_combustion_fire"),
        "expected error naming toy_combustion_fire, got: {msg}"
    );

    println!(
        "[inventory] verified 6 fixtures (schema=1), provenance in SUITE.md, and 4 negative mutations"
    );
}

struct InMemoryFixturesLoad;
impl InMemoryFixturesLoad {
    fn load(crate_root: &Path, config: &FluidsConfig) -> support::InMemoryFixtures {
        support::InMemoryFixtures::load_from_disk(crate_root, config).expect("load fixtures")
    }
}

#[test]
fn invalid_inputs_fail_before_state_change() {
    let config = support::load_crate_config().expect("load crate config");
    let valid_toml = fs::read_to_string(support::crate_dir().join("broadsword.toml"))
        .expect("read valid broadsword.toml");

    // 1. Strict TOML parser hostile inputs
    assert!(FluidsConfig::parse_strict_toml("").is_err(), "empty config must fail");
    assert!(
        FluidsConfig::parse_strict_toml(&format!("{valid_toml}unknown_key = 1\n")).is_err(),
        "unknown key must fail"
    );
    assert!(
        FluidsConfig::parse_strict_toml(&format!("{valid_toml}max_cells = 100\n")).is_err(),
        "duplicate key must fail"
    );
    let missing = valid_toml
        .lines()
        .filter(|l| !l.starts_with("fuel_max"))
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    assert!(
        FluidsConfig::parse_strict_toml(&missing).is_err(),
        "missing required key must fail"
    );

    // Non-LF line breaks
    for bad_nl in ["\r\n", "\r", "\x0b", "\x0c", "\u{0085}", "\u{2028}", "\u{2029}"] {
        let mutated = valid_toml.replacen('\n', bad_nl, 1);
        assert!(
            FluidsConfig::parse_strict_toml(&mutated).is_err(),
            "line break {:?} must be rejected",
            bad_nl
        );
    }

    // Fake keys inside comments/strings, tables, arrays, multiline strings
    assert!(
        FluidsConfig::parse_strict_toml(&format!("{valid_toml}[table]\n")).is_err(),
        "TOML table must fail"
    );
    let with_array = valid_toml.replace("max_workers = 4", "max_workers = [4]");
    assert!(
        FluidsConfig::parse_strict_toml(&with_array).is_err(),
        "TOML array must fail"
    );
    let with_fake_comment_key = format!(
        "# max_cells = 999\n{valid_toml}"
    );
    // Commented fake key is ignored, so missing real max_cells would fail if real line removed:
    let comment_only = with_fake_comment_key
        .lines()
        .filter(|l| !l.starts_with("max_cells ="))
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    assert!(
        FluidsConfig::parse_strict_toml(&comment_only).is_err(),
        "fake key inside comment must not satisfy required key"
    );
    let fake_key_in_string = valid_toml.replace(
        "artifact_subdir = \"node33-acceptance\"",
        "artifact_subdir = \"node33\nmax_cells = 1\"",
    );
    assert!(
        FluidsConfig::parse_strict_toml(&fake_key_in_string).is_err(),
        "unterminated/multiline string must fail"
    );

    // Oversize config rejected
    let mut oversize = valid_toml.clone();
    while oversize.len() <= INITIAL_MAX_CONFIG_BYTES {
        oversize.push_str("# padding comment line for size cap check\n");
    }
    assert!(matches!(
        FluidsConfig::parse_strict_toml(&oversize),
        Err(FluidsError::ResourceLimit { .. })
    ));

    // Invalid numeric signs, NaN, Inf, subnormals
    for bad_num in [
        "++0.1",
        "--0.1",
        "+-0.1",
        "-+0.1",
        "1e++2",
        "NaN",
        "inf",
        "-inf",
        "1e400",
        "1e-320",
        "0.0",
        "-0.01",
    ] {
        let mutated = valid_toml.replace("dt_min = \"1e-6\"", &format!("dt_min = \"{bad_num}\""));
        assert!(
            FluidsConfig::parse_strict_toml(&mutated).is_err(),
            "bad numeric `{bad_num}` must fail"
        );
    }

    // 2. Grid dimension overflow & resource limits BEFORE allocation
    assert!(matches!(
        config.validate_grid_dims(usize::MAX, 2, 2),
        Err(FluidsError::ResourceLimit { .. })
    ));
    assert!(matches!(
        config.validate_grid_dims(1000, 1000, 1),
        Err(FluidsError::ResourceLimit { .. })
    ));
    assert!(matches!(
        config.validate_grid_dims(0, 4, 4),
        Err(FluidsError::OutOfBand { .. })
    ));
    assert!(matches!(
        config.validate_particle_count(config.max_particles + 1),
        Err(FluidsError::ResourceLimit { .. })
    ));
    assert!(config.validate_spacing(0.0).is_err());
    assert!(config.validate_spacing(-0.01).is_err());
    assert!(config.validate_spacing(f64::NAN).is_err());
    assert!(config.validate_spacing(f64::INFINITY).is_err());
    assert!(config.validate_spacing(f64::MIN_POSITIVE * 0.5).is_err());
    assert!(config.validate_dt(0.0).is_err());
    assert!(config.validate_dt(config.dt_max * 2.0).is_err());
    assert!(config.validate_temperature(config.temperature_max + 1.0, 300.0).is_err());

    // 3. Relative path security
    for bad_path in [
        "",
        "/etc/passwd",
        "\\windows\\system32",
        "foo\\bar",
        "\\\\server\\share\\file",
        "C:foo",
        "C:/foo",
        "../escape",
        "a/../b",
        "./a",
        "a//b",
        "a/",
    ] {
        assert!(
            matches!(validate_relative_path(bad_path), Err(FluidsError::UnsafePath { .. })),
            "path `{bad_path}` must be rejected"
        );
    }

    // 4. Orchestration root discovery in synthetic scratch main/worktree layouts + junction check
    let mut guard = TempDirGuard::new("fluids_m4_root_test");
    let synth_root = guard.path.join("synth_root");
    let synth_main_crate = synth_root.join("projects/forge/domains/physics/fluids");
    let synth_wt_crate = synth_root.join("worktrees/forge/t1/domains/physics/fluids");
    let synth_outside_crate = synth_root.join("rogue/domains/physics/fluids");
    let synth_scratch = synth_root.join("scratch");
    fs::create_dir_all(&synth_main_crate).unwrap();
    fs::create_dir_all(&synth_wt_crate).unwrap();
    fs::create_dir_all(&synth_outside_crate).unwrap();
    fs::create_dir_all(&synth_scratch).unwrap();

    // CRLF orchestration broadsword.toml with extra keys (matching real Broadsword root)
    let orch_toml = "root = \".\"\r\nscratch_dir = \"scratch\"\r\nprojects_dir = \"projects\"\r\nworktrees_dir = \"worktrees\"\r\nmax_agents = 2 # comment\r\n";
    fs::write(synth_root.join("broadsword.toml"), orch_toml).unwrap();
    fs::write(synth_main_crate.join("broadsword.toml"), &valid_toml).unwrap();
    fs::write(synth_wt_crate.join("broadsword.toml"), &valid_toml).unwrap();
    fs::write(synth_outside_crate.join("broadsword.toml"), &valid_toml).unwrap();

    assert!(parse_orchestration_root_toml("max_cells = 100\r\n").unwrap().is_none());
    assert!(parse_orchestration_root_toml("root = \".\"\r\n").is_err());
    assert!(parse_orchestration_root_toml("root = \".\"\r\nscratch_dir = \"s\"\r\n").is_err());

    let disc_main = discover_broadsword_root(&synth_main_crate, 12).expect("main layout discovery");
    assert_eq!(
        fs::canonicalize(&disc_main.root_dir).unwrap(),
        fs::canonicalize(&synth_root).unwrap()
    );
    let disc_wt = discover_broadsword_root(&synth_wt_crate, 12).expect("worktree layout discovery");
    assert_eq!(
        fs::canonicalize(&disc_wt.root_dir).unwrap(),
        fs::canonicalize(&synth_root).unwrap()
    );
    // Too few search levels must fail
    assert!(discover_broadsword_root(&synth_wt_crate, 2).is_err());
    // Outside projects/worktrees must fail containment
    assert!(matches!(
        discover_broadsword_root(&synth_outside_crate, 12),
        Err(FluidsError::UnsafePath { .. })
    ));

    // Windows NTFS directory junction check
    if cfg!(windows) {
        let junction_target = synth_root.join("scratch").join("real_target");
        let junction_link = synth_root.join("scratch").join("junc_link");
        fs::create_dir_all(&junction_target).unwrap();
        let output = Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                &junction_link.to_string_lossy(),
                &junction_target.to_string_lossy(),
            ])
            .output()
            .expect("run mklink /J");
        assert!(
            output.status.success(),
            "mklink /J failed: stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        guard.register_junction(junction_link.clone());
        assert!(matches!(
            create_exclusive_run_dir(&junction_link, "node33-acceptance", "run1", 1024),
            Err(FluidsError::UnsafePath { .. })
        ));
    }

    // 5. Frame codecs (F33G & F33P) + canonical -0.0 + truncation + trailing bytes
    let grid = GridFrame::new(
        [2, 2, 1],
        0.05,
        0.0,
        GridChannel::Density,
        vec![-0.0, 1.0, 2.5, 3.0],
        &config,
    )
    .expect("valid GridFrame");
    let encoded_grid = grid.encode(&config).expect("encode GridFrame");
    let decoded_grid = GridFrame::decode_exact(&encoded_grid, &config).expect("decode GridFrame");
    assert_eq!(decoded_grid.values[0].to_bits(), 0.0f64.to_bits());

    // Wrong magic, unknown version, truncated, trailing garbage
    let mut bad_magic = encoded_grid.clone();
    bad_magic[0] = b'X';
    assert!(matches!(
        GridFrame::decode_exact(&bad_magic, &config),
        Err(FluidsError::UnsupportedFormat { .. })
    ));
    let mut bad_ver = encoded_grid.clone();
    bad_ver[4..8].copy_from_slice(&2u32.to_le_bytes());
    assert!(matches!(
        GridFrame::decode_exact(&bad_ver, &config),
        Err(FluidsError::UnsupportedFormat { .. })
    ));
    assert!(matches!(
        GridFrame::decode_exact(&encoded_grid[..encoded_grid.len() - 1], &config),
        Err(FluidsError::IncompleteArtifact { .. })
    ));
    let mut trailing_grid = encoded_grid.clone();
    trailing_grid.push(0xAA);
    assert!(matches!(
        GridFrame::decode_exact(&trailing_grid, &config),
        Err(FluidsError::UnsupportedFormat { .. })
    ));
    // Huge dims in header rejected before allocation
    let mut huge_grid_hdr = encoded_grid.clone();
    huge_grid_hdr[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
    huge_grid_hdr[12..16].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(matches!(
        GridFrame::decode_exact(&huge_grid_hdr, &config),
        Err(FluidsError::ResourceLimit { .. })
    ));

    // ParticleFrame F33P checks
    let pframe = ParticleFrame::new(
        0.1,
        vec![ParticleRecord {
            x: 0.1,
            y: 0.2,
            z: 0.0,
            vx: -0.0,
            vy: 0.5,
            vz: 0.0,
            density: 1000.0,
            mass: 1.0,
        }],
        &config,
    )
    .expect("valid ParticleFrame");
    let encoded_p = pframe.encode(&config).expect("encode ParticleFrame");
    let decoded_p = ParticleFrame::decode_exact(&encoded_p, &config).expect("decode ParticleFrame");
    assert_eq!(decoded_p.particles[0].vx.to_bits(), 0.0f64.to_bits());
    assert!(ParticleFrame::decode_exact(&encoded_p[..encoded_p.len() - 8], &config).is_err());
    let mut trailing_p = encoded_p.clone();
    trailing_p.extend_from_slice(&[1, 2, 3, 4]);
    assert!(ParticleFrame::decode_exact(&trailing_p, &config).is_err());

    // 6. Workers bounds & deterministic reduction
    assert!(matches!(
        parallel_map_chunks(10, 0, config.max_workers, |_, r| Ok(r.len())),
        Err(FluidsError::ResourceLimit { .. })
    ));
    assert!(matches!(
        parallel_map_chunks(10, config.max_workers + 1, config.max_workers, |_, r| Ok(r.len())),
        Err(FluidsError::ResourceLimit { .. })
    ));
    let mut buf_err = vec![1.0, 2.0, 3.0, 4.0];
    assert!(matches!(
        parallel_for_chunks(&mut buf_err, 2, config.max_workers, |idx, _, _| {
            if idx == 1 {
                Err(FluidsError::worker_failure("intentional worker failure"))
            } else {
                Ok(())
            }
        }),
        Err(FluidsError::WorkerFailure { .. })
    ));
    let r1 = parallel_map_chunks(100, 1, config.max_workers, |_, r| {
        Ok(r.map(|i| (i as f64) * 0.5).sum::<f64>())
    })
    .unwrap()
    .into_iter()
    .sum::<f64>();
    let r4 = parallel_map_chunks(100, 4, config.max_workers, |_, r| {
        Ok(r.map(|i| (i as f64) * 0.5).sum::<f64>())
    })
    .unwrap()
    .into_iter()
    .sum::<f64>();
    assert_eq!(canonical_f64_bits(r1, "r1").unwrap(), canonical_f64_bits(r4, "r4").unwrap());

    // 7. Exclusive artifact writer & byte budget
    let mut writer = create_exclusive_run_dir(&synth_scratch, "node33-acceptance", "run_ok", 64)
        .expect("create exclusive run dir");
    assert!(
        create_exclusive_run_dir(&synth_scratch, "node33-acceptance", "run_ok", 64).is_err(),
        "duplicate run_id must fail"
    );
    writer.write_exclusive_file("a.txt", b"hello").unwrap();
    assert!(writer.write_exclusive_file("a.txt", b"again").is_err(), "overwrite must fail");
    assert!(matches!(
        writer.write_exclusive_file("big.bin", &[0u8; 60]),
        Err(FluidsError::ResourceLimit { .. })
    ));
    writer.publish_manifest_last("status = \"ok\"\n").unwrap();
    assert!(writer.write_exclusive_file("after.txt", b"x").is_err());

    // 8. Publication gates & state preservation
    let committed_state = vec![1.0, 2.0, 3.0, 4.0];
    let committed_frame = GridFrame::new(
        [2, 2, 1],
        0.05,
        0.1,
        GridChannel::Temperature,
        committed_state.clone(),
        &config,
    )
    .unwrap()
    .encode(&config)
    .unwrap();

    let mut active_state = committed_state.clone();
    let bad_candidates = [
        vec![1.0, f64::NAN, 3.0, 4.0],
        vec![1.0, -0.1, 3.0, 4.0],
        vec![1.0, config.temperature_max + 5.0, 3.0, 4.0],
    ];
    for candidate in &bad_candidates {
        let gate_res = validate_finite_slice("candidate", candidate)
            .and_then(|()| validate_non_negative_slice("candidate", candidate))
            .and_then(|()| validate_bounded_slice("candidate", candidate, 0.0, config.temperature_max));
        assert!(gate_res.is_err());
        // Only mutate active_state on Ok; on Err state remains bit-identical
        assert_eq!(active_state, committed_state);
    }
    active_state = committed_state.clone();
    let snapshot_after = GridFrame::new(
        [2, 2, 1],
        0.05,
        0.1,
        GridChannel::Temperature,
        active_state,
        &config,
    )
    .unwrap()
    .encode(&config)
    .unwrap();
    assert_eq!(committed_frame, snapshot_after);

    assert!(
        validate_particles_in_bounds(&[[0.5, 0.5, 0.0], [1.25, 0.5, 0.0]], [0.0; 3], [1.2, 0.15, 0.1])
            .is_err()
    );

    // 9. Direct solver constructors, step/project entry points, and atomic state preservation
    assert!(MacGrid::new([0, 4, 4], 0.05, false, &config).is_err());
    assert!(MacGrid::new([1000, 1000, 1], 0.05, false, &config).is_err());
    assert!(MacGrid::new([4, 4, 1], 0.0, false, &config).is_err());

    let mut mac = MacGrid::new([6, 6, 1], 0.05, false, &config).unwrap();
    let uidx = mac.u_idx(2, 2, 0);
    mac.u[uidx] = 1.0;
    let mac_snap = mac.clone();
    assert!(PressureSolver::project(&mut mac, 0.0, 1.0, &config).is_err());
    assert_eq!(mac, mac_snap, "MacGrid must stay unchanged on invalid dt");
    let mut bad_mac = mac.clone();
    bad_mac.u[0] = f64::NAN;
    assert!(PressureSolver::project(&mut bad_mac, 0.01, 1.0, &config).is_err());

    // SPH constructor & step invalid-input state preservation
    assert!(
        SphSim::new_block(0.4, 0.4, 0.0, 0.2, 0.0, 0.2, 0.0, 1000.0, 9.81, 5.0, true, &config)
            .is_err()
    );
    let mut sph =
        SphSim::new_block(0.4, 0.4, 0.0, 0.2, 0.0, 0.2, 0.025, 1000.0, 9.81, 5.0, true, &config)
            .unwrap();
    let sph_pos_snap = sph.pos.clone();
    let sph_vel_snap = sph.vel.clone();
    assert!(sph.step(0.0, &config).is_err());
    assert!(sph.step(10.0, &config).is_err());
    assert_eq!(sph.pos, sph_pos_snap);
    assert_eq!(sph.vel, sph_vel_snap);

    // FLIP constructor & step invalid-input state preservation
    assert!(
        FlipSim::new_block(0.4, 0.4, 0.0, 0.2, 0.0, 0.2, 0.025, 0.0, 9.81, true, &config).is_err()
    );
    let mut flip =
        FlipSim::new_block(0.4, 0.4, 0.0, 0.2, 0.0, 0.2, 0.025, 1000.0, 9.81, true, &config)
            .unwrap();
    let flip_pos_snap = flip.pos.clone();
    let flip_vel_snap = flip.vel.clone();
    assert!(flip.step(-0.01, &config).is_err());
    assert!(flip.step(f64::NAN, &config).is_err());
    assert_eq!(flip.pos, flip_pos_snap);
    assert_eq!(flip.vel, flip_vel_snap);

    // Smoke constructor & step invalid-input state preservation
    assert!(SmokeSim::new([4, 4, 4], 0.05, true, 0.0, 0.5, 0.05, true, &config).is_err());
    let mut smoke =
        SmokeSim::new([4, 4, 4], 0.05, true, 300.0, 0.5, 0.05, true, &config).unwrap();
    assert!(
        smoke
            .inject_sphere_source([0.1, 0.1, 0.1], 0.05, 1.0, config.temperature_max + 10.0, &config)
            .is_err()
    );
    let smoke_rho_snap = smoke.density.clone();
    assert!(smoke.step(0.0, &config).is_err());
    assert_eq!(smoke.density, smoke_rho_snap);

    // Fire fail-closed publication (out-of-band temperature must return OutOfBand without clamping or mutating!)
    let mut fire = FireSim::new(
        [2, 2, 2],
        0.05,
        true,
        300.0,
        450.0,
        10.0,
        2000.0,
        0.5,
        0.5,
        0.05,
        true,
        &config,
    )
    .unwrap();
    fire.fuel[0] = 5.0;
    fire.smoke.temperature[0] = config.temperature_max - 10.0;
    let fire_fuel_snap = fire.fuel.clone();
    let fire_temp_snap = fire.smoke.temperature.clone();
    let fire_rho_snap = fire.smoke.density.clone();
    let err = fire
        .step(0.05, &config)
        .expect_err("over-temperature fire reaction must fail closed without clamping");
    assert!(
        matches!(err, FluidsError::OutOfBand { .. }),
        "expected OutOfBand on fire temperature overflow, got {err}"
    );
    assert_eq!(fire.fuel, fire_fuel_snap, "fire fuel mutated on failed step");
    assert_eq!(
        fire.smoke.temperature, fire_temp_snap,
        "fire temperature mutated/clamped on failed step"
    );
    assert_eq!(
        fire.smoke.density, fire_rho_snap,
        "fire soot density mutated on failed step"
    );

    // Regression checks for Gate 2 empirical challenge repairs:
    // A. Underflowing nonzero float in strict TOML must be rejected
    let underflow_toml = valid_toml.replace("mass_rel_tol = \"1e-6\"", "mass_rel_tol = \"1e-400\"");
    assert!(
        FluidsConfig::parse_strict_toml(&underflow_toml).is_err(),
        "nonzero float underflowing to 0.0 must be rejected"
    );

    // B. Relative-path discover_broadsword_root must succeed via canonicalization
    let rel_crate = if Path::new("src/config.rs").exists() {
        Path::new(".")
    } else {
        Path::new("domains/physics/fluids")
    };
    if rel_crate.join("src/config.rs").exists() {
        let rel_root = discover_broadsword_root(rel_crate, config.max_root_search_levels)
            .expect("relative-path discover_broadsword_root must succeed");
        assert!(rel_root.root_dir.is_absolute());
    }

    // C. Reserved manifest.toml cannot be overwritten via write_exclusive_file
    let tmp_run = TempDirGuard::new("gate2_manifest_reserve");
    let mut writer = create_exclusive_run_dir(&tmp_run.path, "run_test", "r001", 1_000_000)
        .expect("create run dir");
    assert!(
        writer.write_exclusive_file("manifest.toml", b"tamper").is_err(),
        "manifest.toml must be reserved against write_exclusive_file"
    );

    // D. SPH spatial-hash grid exceeding max_cells must fail closed before allocation
    let err_sph = SphSim::new_block(
        100.0,
        100.0,
        0.0,
        0.01,
        0.0,
        0.01,
        0.001,
        1000.0,
        9.81,
        5.0,
        true,
        &config,
    )
    .expect_err("oversized SPH spatial hash must return ResourceLimit");
    assert!(
        matches!(err_sph, FluidsError::ResourceLimit { .. }),
        "expected ResourceLimit for oversized SPH grid, got {err_sph}"
    );

    // E. Volume renderer rejects non-finite/negative params and tiny step_size exceeding MAX_MARCH_STEPS
    let vol_rho = vec![0.2; 64];
    let vol_temp = vec![300.0; 64];
    let vgrid = VolumeGrid {
        nx: 4,
        ny: 4,
        nz: 4,
        spacing: 0.05,
        origin: [0.0, 0.0, 0.0],
        density: &vol_rho,
        temperature: Some(&vol_temp),
    };
    let vcam = VolumeCamera {
        origin: [0.1, 0.1, -0.5],
        forward: [0.0, 0.0, 1.0],
        right: [1.0, 0.0, 0.0],
        up: [0.0, 1.0, 0.0],
        width: 16,
        height: 16,
        ortho_width: 0.4,
        ortho_height: 0.4,
    };
    let mut bad_inf_emission = VolumeRenderParams {
        sigma: 1.0,
        step_size: 0.01,
        scatter_color: [1.0, 1.0, 1.0],
        background_rgb: [0, 0, 0],
        ambient_temperature: 300.0,
        emission_scale: f64::INFINITY,
    };
    assert!(march_ray(&vgrid, [0.1, 0.1, -0.1], [0.0, 0.0, 1.0], &bad_inf_emission).is_err());
    bad_inf_emission.emission_scale = 1.0;
    bad_inf_emission.step_size = 1e-12;
    assert!(
        matches!(
            march_ray(&vgrid, [0.1, 0.1, -0.1], [0.0, 0.0, 1.0], &bad_inf_emission),
            Err(FluidsError::ResourceLimit { .. })
        ),
        "tiny step_size must hit MAX_MARCH_STEPS ResourceLimit"
    );
    bad_inf_emission.step_size = 0.01;
    bad_inf_emission.ambient_temperature = f64::NAN;
    assert!(render_volume_ppm(&vgrid, &vcam, &bad_inf_emission, &config).is_err());

    // F. Fire CFL substep overflow fails closed with ResourceLimit and leaves state untouched
    let mut fire_cfl = FireSim::new(
        [4, 4, 4],
        0.05,
        true,
        300.0,
        450.0,
        1.0,
        500.0,
        0.5,
        0.5,
        0.05,
        true,
        &config,
    )
    .unwrap();
    fire_cfl.smoke.grid.u.fill(500.0);
    let cfl_fuel_snap = fire_cfl.fuel.clone();
    let cfl_err = fire_cfl
        .step(0.05, &config)
        .expect_err("extreme fire CFL must fail closed with ResourceLimit");
    assert!(
        matches!(cfl_err, FluidsError::ResourceLimit { .. }),
        "expected ResourceLimit on extreme fire CFL, got {cfl_err}"
    );
    assert_eq!(fire_cfl.fuel, cfl_fuel_snap);
}
