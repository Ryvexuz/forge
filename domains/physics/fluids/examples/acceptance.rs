use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use fluids::config::{FluidsConfig, discover_broadsword_root};
use fluids::fire::FireSim;
use fluids::flip::FlipSim;
use fluids::harness::{
    FluidsError, GridFrame, MetricReport, ParticleFrame, RunArtifactWriter,
    create_exclusive_run_dir,
};
use fluids::smoke::SmokeSim;
use fluids::sph::SphSim;
use fluids::volume::{
    VolumeCamera, VolumeGrid, VolumeRenderParams, decode_ppm_p6, render_volume_ppm,
};

fn main() {
    if let Err(err) = run() {
        eprintln!("acceptance failed: {err}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), FluidsError> {
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let config = FluidsConfig::load_from_crate_dir(&crate_dir)?;
    let discovered = discover_broadsword_root(&crate_dir, config.max_root_search_levels)?;

    let run_id = format!(
        "run_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|e| FluidsError::incomplete_artifact(format!("clock error: {e}")))?
            .as_secs()
    );
    let mut writer = create_exclusive_run_dir(
        &discovered.scratch_dir,
        &config.artifact_subdir,
        &run_id,
        config.max_output_bytes,
    )?;

    let mut scheduled_files: Vec<String> = Vec::new();
    let mut scheduled_ppms: Vec<(String, Vec<u8>)> = Vec::new();
    let mut scheduled_f33g: Vec<String> = Vec::new();
    let mut scheduled_f33p: Vec<String> = Vec::new();
    let mut metrics_summary: Vec<String> = Vec::new();

    // 1. SPH Dam-Break & Closed Tank
    let h0 = 0.02f64;
    let x0 = 0.27f64;
    let lx = 0.94f64;
    let ly = 0.05f64;
    let g = 9.81f64;
    let c0 = (g * h0).sqrt();
    let dx_coarse = h0 / (config.coarse_resolution as f64);

    let mut sph = SphSim::new_block(
        lx,
        ly,
        0.0,
        x0,
        0.0,
        h0,
        dx_coarse,
        1000.0,
        g,
        4.5,
        true,
        &config,
    )?;
    let mut sph_csv = String::from("t,x_front_sim,x_front_ref,front_rel_err,height_l1_err\n");
    let dt_sph = if config.coarse_resolution >= 24 { 0.00125 } else { 0.0025 };
    let t_end = *config.sample_times.last().unwrap();
    let total_sph_steps = (t_end / dt_sph).round() as usize;
    let periodic_sph_stride = if config.coarse_resolution >= 24 { 160 } else { 80 };
    let sample_steps: BTreeSet<usize> = config
        .sample_times
        .iter()
        .map(|&t| (t / dt_sph).round() as usize)
        .collect();
    let mut sph_frame_idx = 0usize;

    for step_idx in 1..=total_sph_steps {
        sph.step(dt_sph, &config)?;
        if sample_steps.contains(&step_idx) || step_idx % periodic_sph_stride == 0 {
            let t = sph.time;
            let x_ref = x0 + 2.0 * c0 * t;
            let x_sim = sph.front_x();
            let front_err = (x_sim - x_ref).abs() / (x_ref - x0);
            let h_l1 = eval_ritter_l1(|x| sph.height_at_x(x, 0.025), t, x0, c0, h0, g);
            sph_csv.push_str(&format!("{t:.4},{x_sim:.6},{x_ref:.6},{front_err:.6},{h_l1:.6}\n"));
            if sample_steps.contains(&step_idx) {
                MetricReport {
                    case_name: format!("acceptance_sph_t{t:.2}"),
                    resolution: format!("res={}", config.coarse_resolution),
                    norm: "front_rel_err".to_string(),
                    measured: front_err,
                    bound: config.front_rel_tol,
                    samples: 1,
                }
                .check_budget()?;
                MetricReport {
                    case_name: format!("acceptance_sph_t{t:.2}"),
                    resolution: format!("res={}", config.coarse_resolution),
                    norm: "height_l1_err".to_string(),
                    measured: h_l1,
                    bound: config.height_l1_tol,
                    samples: 18,
                }
                .check_budget()?;
                metrics_summary.push(format!(
                    "sph_t{t:.2}_front_err={front_err:.6} sph_t{t:.2}_h_l1={h_l1:.6}"
                ));
            }
            let pframe = sph.to_particle_frame(&config)?;
            let f_rel = format!("frames/sph_{sph_frame_idx:03}.f33p");
            let f_bytes = pframe.encode(&config)?;
            writer.write_exclusive_file(&f_rel, &f_bytes)?;
            scheduled_f33p.push(f_rel.clone());
            scheduled_files.push(f_rel);

            let ppm = render_2d_particles_ppm(&sph.pos, lx, ly, 0.01, [12, 20, 32], [64, 175, 255], &config)?;
            let p_rel = format!("ppm/sph_{sph_frame_idx:03}.ppm");
            writer.write_exclusive_file(&p_rel, &ppm)?;
            scheduled_ppms.push((p_rel.clone(), ppm));
            scheduled_files.push(p_rel);
            sph_frame_idx += 1;
        }
    }
    writer.write_exclusive_file("csv/sph_diagnostics.csv", sph_csv.as_bytes())?;
    scheduled_files.push("csv/sph_diagnostics.csv".to_string());

    let mut sph_tank =
        SphSim::new_block(0.4, 0.4, 0.0, 0.4, 0.0, 0.25, 0.0125, 1000.0, 9.81, 10.0, true, &config)?;
    let m0 = sph_tank.total_mass();
    for _ in 0..200 {
        sph_tank.step(0.001, &config)?;
    }
    let sph_mass_drift = (sph_tank.total_mass() - m0).abs() / m0;
    MetricReport {
        case_name: "acceptance_sph_tank".to_string(),
        resolution: "0.0125".to_string(),
        norm: "mass_rel_drift".to_string(),
        measured: sph_mass_drift,
        bound: config.mass_rel_tol,
        samples: sph_tank.pos.len(),
    }
    .check_budget()?;
    metrics_summary.push(format!("sph_tank_mass_drift={sph_mass_drift:.6e}"));

    // 2. FLIP Dam-Break & Closed Tank
    let mut flip = FlipSim::new_block(lx, ly, 0.0, x0, 0.0, h0, dx_coarse, 1000.0, g, true, &config)?;
    let mut flip_csv = String::from("t,x_front_sim,x_front_ref,front_rel_err,height_l1_err\n");
    let dt_flip = 0.005;
    let total_flip_steps = (t_end / dt_flip).round() as usize;
    let flip_sample_steps: BTreeSet<usize> = config
        .sample_times
        .iter()
        .map(|&t| (t / dt_flip).round() as usize)
        .collect();
    let mut flip_frame_idx = 0usize;

    for step_idx in 1..=total_flip_steps {
        flip.step(dt_flip, &config)?;
        if flip_sample_steps.contains(&step_idx) || step_idx % 40 == 0 {
            let t = flip.time;
            let x_ref = x0 + 2.0 * c0 * t;
            let x_sim = flip.front_x();
            let front_err = (x_sim - x_ref).abs() / (x_ref - x0);
            let h_l1 = eval_ritter_l1(|x| flip.height_at_x(x, 0.025), t, x0, c0, h0, g);
            flip_csv.push_str(&format!("{t:.4},{x_sim:.6},{x_ref:.6},{front_err:.6},{h_l1:.6}\n"));
            if flip_sample_steps.contains(&step_idx) {
                MetricReport {
                    case_name: format!("acceptance_flip_t{t:.2}"),
                    resolution: format!("res={}", config.coarse_resolution),
                    norm: "front_rel_err".to_string(),
                    measured: front_err,
                    bound: config.front_rel_tol,
                    samples: 1,
                }
                .check_budget()?;
                MetricReport {
                    case_name: format!("acceptance_flip_t{t:.2}"),
                    resolution: format!("res={}", config.coarse_resolution),
                    norm: "height_l1_err".to_string(),
                    measured: h_l1,
                    bound: config.height_l1_tol,
                    samples: 18,
                }
                .check_budget()?;
                metrics_summary.push(format!(
                    "flip_t{t:.2}_front_err={front_err:.6} flip_t{t:.2}_h_l1={h_l1:.6}"
                ));
            }
            let pframe = flip.to_particle_frame(&config)?;
            let f_rel = format!("frames/flip_{flip_frame_idx:03}.f33p");
            writer.write_exclusive_file(&f_rel, &pframe.encode(&config)?)?;
            scheduled_f33p.push(f_rel.clone());
            scheduled_files.push(f_rel);

            let ppm = render_2d_particles_ppm(&flip.pos, lx, ly, 0.01, [12, 20, 32], [50, 220, 180], &config)?;
            let p_rel = format!("ppm/flip_{flip_frame_idx:03}.ppm");
            writer.write_exclusive_file(&p_rel, &ppm)?;
            scheduled_ppms.push((p_rel.clone(), ppm));
            scheduled_files.push(p_rel);
            flip_frame_idx += 1;
        }
    }
    writer.write_exclusive_file("csv/flip_diagnostics.csv", flip_csv.as_bytes())?;
    scheduled_files.push("csv/flip_diagnostics.csv".to_string());

    let mut flip_tank =
        FlipSim::new_block(0.4, 0.4, 0.0, 0.4, 0.0, 0.25, 0.0125, 1000.0, 9.81, true, &config)?;
    let (_, v0) = flip_tank.reconstruct_occupied_volume()?;
    for _ in 0..200 {
        flip_tank.step(0.001, &config)?;
    }
    let (_, v_end) = flip_tank.reconstruct_occupied_volume()?;
    let flip_vol_drift = (v_end - v0).abs() / v0;
    MetricReport {
        case_name: "acceptance_flip_tank".to_string(),
        resolution: "0.0125".to_string(),
        norm: "grid_reconstructed_volume_rel_drift".to_string(),
        measured: flip_vol_drift,
        bound: config.mass_rel_tol,
        samples: flip_tank.grid.cells.len(),
    }
    .check_budget()?;
    metrics_summary.push(format!("flip_tank_vol_drift={flip_vol_drift:.6e}"));

    // 3. Buoyant 3D Smoke Plume + CPU Beer-Lambert PPM Sequence
    let mut smoke = SmokeSim::new([16, 24, 16], 0.05, true, 300.0, 0.5, 0.05, true, &config)?;
    let mut smoke_csv = String::from("step,t,total_density,centroid_y,top_outflow,dt_div_rms\n");
    let smoke_cam = VolumeCamera {
        origin: [0.40, 0.60, -0.80],
        forward: [0.0, 0.0, 1.0],
        right: [1.0, 0.0, 0.0],
        up: [0.0, 1.0, 0.0],
        width: 48,
        height: 72,
        ortho_width: 0.90,
        ortho_height: 1.35,
    };
    let smoke_render = VolumeRenderParams {
        sigma: 2.5,
        step_size: 0.02,
        scatter_color: [0.90, 0.92, 0.95],
        background_rgb: [15, 18, 24],
        ambient_temperature: 300.0,
        emission_scale: 0.0,
    };
    let mut max_smoke_div = 0.0f64;
    let mut smoke_frame_idx = 0usize;

    for s in 1..=30usize {
        smoke.inject_sphere_source([0.40, 0.10, 0.40], 0.15, 1.5 * 0.02, 350.0, &config)?;
        let stats = smoke.step(0.02, &config)?;
        max_smoke_div = max_smoke_div.max(stats.dt_div_rms);
        let cy = smoke.density_centroid_y();
        let tot = smoke.total_density();
        let flux = smoke.top_outflow_flux();
        smoke_csv.push_str(&format!("{s},{:.4},{tot:.6},{cy:.6},{flux:.6},{:.6e}\n", smoke.time, stats.dt_div_rms));

        if s % 5 == 0 {
            let gframe = smoke.to_density_frame(&config)?;
            let f_rel = format!("frames/smoke_{smoke_frame_idx:03}.f33g");
            writer.write_exclusive_file(&f_rel, &gframe.encode(&config)?)?;
            scheduled_f33g.push(f_rel.clone());
            scheduled_files.push(f_rel);

            let vol = VolumeGrid {
                nx: smoke.grid.nx,
                ny: smoke.grid.ny,
                nz: smoke.grid.nz,
                spacing: smoke.grid.spacing,
                origin: [0.0, 0.0, 0.0],
                density: &smoke.density,
                temperature: None,
            };
            let ppm = render_volume_ppm(&vol, &smoke_cam, &smoke_render, &config)?;
            let p_rel = format!("ppm/smoke_{smoke_frame_idx:03}.ppm");
            writer.write_exclusive_file(&p_rel, &ppm)?;
            scheduled_ppms.push((p_rel.clone(), ppm));
            scheduled_files.push(p_rel);
            smoke_frame_idx += 1;
        }
    }
    MetricReport {
        case_name: "acceptance_smoke_plume".to_string(),
        resolution: "16x24x16".to_string(),
        norm: "max_dt_div_rms".to_string(),
        measured: max_smoke_div,
        bound: config.divergence_tol,
        samples: 30,
    }
    .check_budget()?;
    writer.write_exclusive_file("csv/smoke_diagnostics.csv", smoke_csv.as_bytes())?;
    scheduled_files.push("csv/smoke_diagnostics.csv".to_string());
    metrics_summary.push(format!(
        "smoke_centroid_y={:.6} smoke_max_div={max_smoke_div:.6e}",
        smoke.density_centroid_y()
    ));

    // 4. Coupled 3D Fire Combustion + CPU Thermal Emission PPM Sequence
    let mut fire = FireSim::new(
        [16, 24, 16],
        0.05,
        true,
        300.0,
        450.0,
        2.0,
        800.0,
        0.5,
        0.5,
        0.05,
        true,
        &config,
    )?;
    fire.inject_fuel_and_heat([0.40, 0.10, 0.40], 0.15, 1.0, 600.0, &config)?;
    let mut fire_csv = String::from("step,t,total_fuel,fuel_consumed,peak_temp,soot_centroid_y,dt_div_rms\n");
    let fire_render = VolumeRenderParams {
        sigma: 2.0,
        step_size: 0.02,
        scatter_color: [0.25, 0.24, 0.24],
        background_rgb: [10, 10, 16],
        ambient_temperature: 300.0,
        emission_scale: 3.5,
    };
    let mut max_fire_div = 0.0f64;
    let mut fire_frame_idx = 0usize;

    for s in 1..=25usize {
        let stats = fire.step(0.02, &config)?;
        max_fire_div = max_fire_div.max(stats.projection.dt_div_rms);
        fire_csv.push_str(&format!(
            "{s},{:.4},{:.6},{:.6},{:.4},{:.6},{:.6e}\n",
            fire.smoke.time,
            fire.total_fuel(),
            stats.fuel_consumed,
            stats.peak_temperature,
            fire.smoke.density_centroid_y(),
            stats.projection.dt_div_rms
        ));
        if s % 5 == 0 {
            let d_frame = fire.smoke.to_density_frame(&config)?;
            let fd_rel = format!("frames/fire_density_{fire_frame_idx:03}.f33g");
            writer.write_exclusive_file(&fd_rel, &d_frame.encode(&config)?)?;
            scheduled_f33g.push(fd_rel.clone());
            scheduled_files.push(fd_rel);

            let t_frame = fire.smoke.to_temperature_frame(&config)?;
            let ft_rel = format!("frames/fire_temp_{fire_frame_idx:03}.f33g");
            writer.write_exclusive_file(&ft_rel, &t_frame.encode(&config)?)?;
            scheduled_f33g.push(ft_rel.clone());
            scheduled_files.push(ft_rel);

            let vol = VolumeGrid {
                nx: fire.smoke.grid.nx,
                ny: fire.smoke.grid.ny,
                nz: fire.smoke.grid.nz,
                spacing: fire.smoke.grid.spacing,
                origin: [0.0, 0.0, 0.0],
                density: &fire.smoke.density,
                temperature: Some(&fire.smoke.temperature),
            };
            let ppm = render_volume_ppm(&vol, &smoke_cam, &fire_render, &config)?;
            let p_rel = format!("ppm/fire_{fire_frame_idx:03}.ppm");
            writer.write_exclusive_file(&p_rel, &ppm)?;
            scheduled_ppms.push((p_rel.clone(), ppm));
            scheduled_files.push(p_rel);
            fire_frame_idx += 1;
        }
    }
    MetricReport {
        case_name: "acceptance_fire_3d".to_string(),
        resolution: "16x24x16".to_string(),
        norm: "max_dt_div_rms".to_string(),
        measured: max_fire_div,
        bound: config.divergence_tol,
        samples: 25,
    }
    .check_budget()?;
    writer.write_exclusive_file("csv/fire_diagnostics.csv", fire_csv.as_bytes())?;
    scheduled_files.push("csv/fire_diagnostics.csv".to_string());
    metrics_summary.push(format!(
        "fire_soot_centroid_y={:.6} fire_max_div={max_fire_div:.6e}",
        fire.smoke.density_centroid_y()
    ));

    // 5. Verify all scheduled artifacts + in-memory corruption negative controls before publishing manifest
    verify_artifacts_on_disk(
        &writer,
        &scheduled_files,
        &scheduled_f33g,
        &scheduled_f33p,
        &scheduled_ppms,
        &config,
    )?;

    let git_rev = Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .current_dir(&crate_dir)
        .output()
        .ok()
        .and_then(|o| if o.status.success() { Some(String::from_utf8_lossy(&o.stdout).trim().to_string()) } else { None })
        .unwrap_or_else(|| "unknown".to_string());

    let mut manifest = String::new();
    manifest.push_str("schema = 1\n");
    manifest.push_str(&format!("run_id = \"{run_id}\"\n"));
    manifest.push_str(&format!("git_revision = \"{git_rev}\"\n"));
    manifest.push_str(&format!("bytes_written = {}\n", writer.bytes_written()));
    manifest.push_str(&format!("artifact_count = {}\n", scheduled_files.len()));
    manifest.push_str(&format!("metrics = \"{}\"\n", metrics_summary.join("; ")));
    manifest.push_str("human_approval = \"pending_lazlo_f10\"\n");
    for (idx, rel) in scheduled_files.iter().enumerate() {
        manifest.push_str(&format!("artifact_{idx:03} = \"{rel}\"\n"));
    }

    let manifest_path = writer.publish_manifest_last(&manifest)?;
    println!("manifest_path={}", manifest_path.display());
    println!("node33 acceptance artifacts complete");
    Ok(())
}

fn eval_ritter_l1(
    sim_h: impl Fn(f64) -> f64,
    t: f64,
    x0: f64,
    c0: f64,
    h0: f64,
    g: f64,
) -> f64 {
    let xt = x0 - c0 * t;
    let xf = x0 + 2.0 * c0 * t;
    let mut num = 0.0;
    let mut den = 0.0;
    for i in 1..=18 {
        let x = (i as f64) * 0.05;
        let href = if x <= xt {
            h0
        } else if x < xf {
            (2.0 * c0 - (x - x0) / t).powi(2) / (9.0 * g)
        } else {
            0.0
        };
        num += (sim_h(x) - href).abs();
        den += href;
    }
    num / den
}

fn render_2d_particles_ppm(
    pos: &[[f64; 3]],
    lx: f64,
    ly: f64,
    _radius: f64,
    bg: [u8; 3],
    fg: [u8; 3],
    config: &FluidsConfig,
) -> Result<Vec<u8>, FluidsError> {
    let w = 120usize;
    let h = 24usize;
    let mut pixels = vec![0u8; w * h * 3];
    for px in pixels.as_chunks_mut::<3>().0 {
        *px = bg;
    }
    for p in pos {
        let ix = ((p[0] / lx) * (w as f64)).floor() as isize;
        let iy = ((1.0 - p[1] / ly) * (h as f64)).floor() as isize;
        if ix >= 0 && ix < w as isize && iy >= 0 && iy < h as isize {
            let off = ((iy as usize) * w + (ix as usize)) * 3;
            pixels[off] = fg[0];
            pixels[off + 1] = fg[1];
            pixels[off + 2] = fg[2];
        }
    }
    let header = format!("P6\n{w} {h}\n255\n");
    let mut out = Vec::with_capacity(header.len() + pixels.len());
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(&pixels);
    if out.len() > config.max_frame_bytes {
        return Err(FluidsError::resource_limit("2D PPM exceeded max_frame_bytes"));
    }
    Ok(out)
}

fn verify_artifacts_on_disk(
    writer: &RunArtifactWriter,
    scheduled_files: &[String],
    scheduled_f33g: &[String],
    scheduled_f33p: &[String],
    scheduled_ppms: &[(String, Vec<u8>)],
    config: &FluidsConfig,
) -> Result<(), FluidsError> {
    // Check uniqueness (no duplicate frames) & non-empty files on disk
    let mut unique = BTreeSet::new();
    for rel in scheduled_files {
        if !unique.insert(rel.clone()) {
            return Err(FluidsError::incomplete_artifact(format!(
                "duplicate scheduled artifact `{rel}`"
            )));
        }
        let full = writer.run_dir().join(rel);
        let bytes = fs::read(&full).map_err(|e| FluidsError::io(full.display().to_string(), e))?;
        if bytes.is_empty() {
            return Err(FluidsError::incomplete_artifact(format!(
                "empty artifact `{rel}`"
            )));
        }
    }
    // Validate the bytes we will publish, not just the rendered buffers in RAM.
    for (rel, rendered) in scheduled_ppms {
        let path = writer.run_dir().join(rel);
        let saved = fs::read(&path).map_err(|e| FluidsError::io(path.display().to_string(), e))?;
        if saved != *rendered {
            return Err(FluidsError::incomplete_artifact(format!(
                "stored frame differs from render: {rel}"
            )));
        }
    }
    for rel in scheduled_f33g {
        let bytes = fs::read(writer.run_dir().join(rel))
            .map_err(|e| FluidsError::io(rel.clone(), e))?;
        let _ = GridFrame::decode_exact(&bytes, config)?;
    }
    for rel in scheduled_f33p {
        let bytes = fs::read(writer.run_dir().join(rel))
            .map_err(|e| FluidsError::io(rel.clone(), e))?;
        let _ = ParticleFrame::decode_exact(&bytes, config)?;
    }

    // Verify PPMs are non-blank and dynamic across each sequence
    verify_ppm_sequence(scheduled_ppms, "ppm/sph_")?;
    verify_ppm_sequence(scheduled_ppms, "ppm/flip_")?;
    verify_ppm_sequence(scheduled_ppms, "ppm/smoke_")?;
    verify_ppm_sequence(scheduled_ppms, "ppm/fire_")?;

    // Negative artifact-verifier self-checks (missing/duplicate frame + blank-image substitution must be rejected)
    let mut blank_sub = scheduled_ppms.to_vec();
    let replaced_name = if let Some((name, bytes)) =
        blank_sub.iter_mut().find(|(n, _)| n.starts_with("ppm/smoke_"))
    {
        let dec = decode_ppm_p6(bytes)?;
        let header = format!("P6\n{} {}\n255\n", dec.width, dec.height);
        let mut blank = Vec::from(header.as_bytes());
        blank.resize(header.len() + dec.pixels.len(), 0u8);
        *bytes = blank;
        Some(name.clone())
    } else {
        None
    };
    if let Some(name) = replaced_name
        && verify_ppm_sequence(&blank_sub, "ppm/smoke_").is_ok()
    {
        return Err(FluidsError::incomplete_artifact(format!(
            "blank-image substitution on `{name}` was not rejected"
        )));
    }
    Ok(())
}

#[test]
fn saved_smoke_frame_must_match_render_before_publish() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let cfg = FluidsConfig::load_from_crate_dir(&root).unwrap();
    let discovered = discover_broadsword_root(&root, cfg.max_root_search_levels).unwrap();
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    let run = format!("ppm_check_{}_{}", std::process::id(), stamp.as_nanos());
    let mut writer = create_exclusive_run_dir(
        &discovered.scratch_dir,
        &cfg.artifact_subdir,
        &run,
        cfg.max_output_bytes,
    )
    .unwrap();
    let mut frames = Vec::new();
    let mut paths = Vec::new();
    for label in ["sph", "flip", "smoke", "fire"] {
        for n in 1..=2 {
            let name = format!("ppm/{label}_{n:03}.ppm");
            let mut data = b"P6\n2 1\n255\n".to_vec();
            data.extend_from_slice(&[0, 0, 0, n * 80, 40, 80]);
            writer.write_exclusive_file(&name, &data).unwrap();
            paths.push(name.clone());
            frames.push((name, data));
        }
    }
    verify_artifacts_on_disk(&writer, &paths, &[], &[], &frames, &cfg).unwrap();
    // The byte count, header, and every in-memory image are still valid.
    let path = writer.run_dir().join("ppm/smoke_002.ppm");
    fs::write(&path, b"P6\n2 1\n255\n\0\0\0\0\0\0").unwrap();
    let err = verify_artifacts_on_disk(&writer, &paths, &[], &[], &frames, &cfg).unwrap_err();
    assert!(err.to_string().contains("ppm/smoke_002.ppm"), "{err}");
    assert!(!writer.run_dir().join("manifest.toml").exists());
}

fn verify_ppm_sequence(ppms: &[(String, Vec<u8>)], prefix: &str) -> Result<(), FluidsError> {
    let seq: Vec<&Vec<u8>> = ppms
        .iter()
        .filter(|(n, _)| n.starts_with(prefix))
        .map(|(_, b)| b)
        .collect();
    if seq.len() < 2 {
        return Err(FluidsError::incomplete_artifact(format!(
            "sequence `{prefix}` has < 2 frames"
        )));
    }
    let mut first_pixels: Option<Vec<u8>> = None;
    let mut changed = false;
    for bytes in seq {
        let dec = decode_ppm_p6(bytes)?;
        let px0 = &dec.pixels[0..3];
        let all_uniform = dec.pixels.as_chunks::<3>().0.iter().all(|c| c == px0);
        if all_uniform {
            return Err(FluidsError::incomplete_artifact(format!(
                "blank/uniform PPM frame in `{prefix}`"
            )));
        }
        match &first_pixels {
            None => first_pixels = Some(dec.pixels),
            Some(prev) => {
                if prev != &dec.pixels {
                    changed = true;
                }
            }
        }
    }
    if !changed {
        return Err(FluidsError::incomplete_artifact(format!(
            "static/unchanging PPM sequence `{prefix}`"
        )));
    }
    Ok(())
}
