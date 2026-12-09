use gpu::compute_rt::{
    GpuBvhNode, GpuLut3D, GpuPathTracer, GpuRtAreaLight, GpuRtMaterial, GpuRtTriangle, RtCamera,
    RtEnvironment, RtLutDomain, RtRenderParams, RtScene, RtToneMapMode, compute_rmse_hdr,
    compute_rmse_rgba8, cornell_pbr_test_scene, cpu_trace_scene,
};
use gpu::{BackendKind, GpuDevice, compute_rt_shader_hash};

fn make_test_aces_log2_lut3d(size: u32) -> GpuLut3D {
    let domain = RtLutDomain::Log2Shaper {
        epsilon: 1.0 / 256.0,
        max_linear: 16.0,
    };
    let ratio = (16.0_f64 + 1.0 / 256.0) / (1.0 / 256.0);
    let eps = 1.0_f64 / 256.0;
    let inv = 1.0_f32 / ((size - 1) as f32);
    let mut entries = Vec::with_capacity((size * size * size) as usize);

    let aces_narkowicz = |x: f32| -> f32 {
        ((x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14)).clamp(0.0, 1.0)
    };
    let srgb_oetf = |c: f32| -> f32 {
        let x = c.clamp(0.0, 1.0);
        if x <= 0.003_130_8 {
            x * 12.92
        } else {
            1.055 * x.powf(1.0 / 2.4) - 0.055
        }
    };

    for b in 0..size {
        let lb = (eps * (ratio.powf(f64::from((b as f32) * inv)) - 1.0)) as f32;
        for g in 0..size {
            let lg = (eps * (ratio.powf(f64::from((g as f32) * inv)) - 1.0)) as f32;
            for r in 0..size {
                let lr = (eps * (ratio.powf(f64::from((r as f32) * inv)) - 1.0)) as f32;
                entries.push([
                    srgb_oetf(aces_narkowicz(lr)),
                    srgb_oetf(aces_narkowicz(lg)),
                    srgb_oetf(aces_narkowicz(lb)),
                    1.0,
                ]);
            }
        }
    }
    GpuLut3D::new(size, domain, true, entries).expect("valid test 3D LUT")
}

#[test]
fn compute_rt_pod_layouts_and_shader_validation() {
    assert_eq!(std::mem::size_of::<GpuBvhNode>(), 32);
    assert_eq!(std::mem::size_of::<GpuRtTriangle>(), 96);
    assert_eq!(std::mem::size_of::<GpuRtMaterial>(), 48);
    assert_eq!(std::mem::size_of::<GpuRtAreaLight>(), 64);
    assert_ne!(compute_rt_shader_hash(), 0);

    let pt = GpuPathTracer::new().expect("GpuPathTracer::new must initialize on active backend");
    let dev = GpuDevice::new(pt.backend()).expect("GpuDevice::new for active backend");
    dev.validate_wgsl_sources().expect("all WGSL shaders including compute_rt.wgsl must validate");

    // Also validate explicit Vulkan or DX12 when available via GpuDevice.
    if let Ok(vk) = GpuDevice::new(BackendKind::Vulkan) {
        vk.validate_wgsl_sources().unwrap();
    }
    if let Ok(dx) = GpuDevice::new(BackendKind::Dx12) {
        dx.validate_wgsl_sources().unwrap();
    }
}

#[test]
fn compute_rt_deterministic_reproducibility_and_progressive_accumulation() {
    let (mut scene, cam, env) = cornell_pbr_test_scene();
    let mut pt = GpuPathTracer::new().expect("init GpuPathTracer");
    pt.upload_scene(&mut scene).expect("upload scene");

    let params = RtRenderParams {
        width: 64,
        height: 64,
        samples_per_dispatch: 8,
        sample_offset: 0,
        max_bounces: 5,
        base_seed: 2026,
        reset_accum: true,
        exposure_scale: 1.0,
        tone_map: RtToneMapMode::AcesFilmic,
        readback_hdr: true,
    };

    let run_a = pt.render(&cam, &env, &params).expect("render run A");
    let run_b = pt.render(&cam, &env, &params).expect("render run B");
    assert_eq!(run_a.total_rays, run_b.total_rays);
    assert_eq!(run_a.display_rgba8, run_b.display_rgba8, "same seed must be bit-for-bit identical");
    assert_eq!(run_a.hdr_rgba32f, run_b.hdr_rgba32f, "same seed HDR must be bit-for-bit identical");

    let mut diff_seed = params;
    diff_seed.base_seed = 9999;
    let run_diff = pt.render(&cam, &env, &diff_seed).expect("render diff seed");
    assert_ne!(run_a.display_rgba8, run_diff.display_rgba8, "different seed must alter noise pattern");

    // Progressive 4 + 4 samples must match single-shot 8 samples!
    let p1 = RtRenderParams {
        samples_per_dispatch: 4,
        sample_offset: 0,
        reset_accum: true,
        ..params
    };
    let p2 = RtRenderParams {
        samples_per_dispatch: 4,
        sample_offset: 4,
        reset_accum: false,
        ..params
    };
    let prog1 = pt.render(&cam, &env, &p1).unwrap();
    assert_eq!(prog1.total_samples, 4);
    let prog2 = pt.render(&cam, &env, &p2).unwrap();
    assert_eq!(prog2.total_samples, 8);

    let (prog_rmse, prog_max) = compute_rmse_hdr(
        run_a.hdr_rgba32f.as_ref().unwrap(),
        prog2.hdr_rgba32f.as_ref().unwrap(),
    );
    assert!(
        prog_rmse < 1e-5 && prog_max < 1e-4,
        "progressive accumulation diverged from single-shot: rmse={prog_rmse} max={prog_max}"
    );
}

#[test]
fn compute_rt_cornell_pbr_gpu_vs_cpu_parity_and_mc_convergence() {
    let (mut scene, cam, env) = cornell_pbr_test_scene();
    let mut pt = GpuPathTracer::new().expect("init GpuPathTracer");
    pt.upload_scene(&mut scene).expect("upload scene");

    let params = RtRenderParams {
        width: 64,
        height: 64,
        samples_per_dispatch: 16,
        sample_offset: 0,
        max_bounces: 5,
        base_seed: 4242,
        reset_accum: true,
        exposure_scale: 1.0,
        tone_map: RtToneMapMode::AcesFilmic,
        readback_hdr: true,
    };

    let gpu_out = pt.render(&cam, &env, &params).expect("GPU Cornell render");
    let cpu_out = cpu_trace_scene(&mut scene, &cam, &env, None, &params).expect("CPU Cornell render");

    let (hdr_rmse, hdr_max) = compute_rmse_hdr(
        gpu_out.hdr_rgba32f.as_ref().unwrap(),
        cpu_out.hdr_rgba32f.as_ref().unwrap(),
    );
    let (rgba8_rmse, rgba8_worst) = compute_rmse_rgba8(&gpu_out.display_rgba8, &cpu_out.display_rgba8);

    println!(
        "CORNELL PBR PARITY ({} / {}): 64x64@16spp | gpu_rays={} cpu_rays={} | \
         hdr_rmse={hdr_rmse:.5e} hdr_max={hdr_max:.5e} | rgba8_rmse={rgba8_rmse:.5e} worst_u8={rgba8_worst} | \
         gpu={:.2}ms ({:.2} Mrays/s) cpu={:.2}ms ({:.2} Mrays/s)",
        pt.backend(),
        pt.adapter_name(),
        gpu_out.total_rays,
        cpu_out.total_rays,
        gpu_out.wall_ms,
        gpu_out.mrays_per_sec,
        cpu_out.wall_ms,
        cpu_out.mrays_per_sec,
    );

    assert!(
        hdr_rmse < 0.02,
        "GPU vs CPU HDR RMSE too high on {}: {hdr_rmse}",
        pt.backend()
    );
    assert!(
        rgba8_rmse < 0.015,
        "GPU vs CPU RGBA8 RMSE too high on {}: {rgba8_rmse}",
        pt.backend()
    );

    // Monte Carlo convergence check: 4 spp vs 32 spp against 128 spp CPU reference on 32x32.
    let ref_params = RtRenderParams {
        width: 32,
        height: 32,
        samples_per_dispatch: 128,
        base_seed: 777,
        ..params
    };
    let cpu_ref = cpu_trace_scene(&mut scene, &cam, &env, None, &ref_params).unwrap();
    let gpu_4 = pt
        .render(
            &cam,
            &env,
            &RtRenderParams {
                samples_per_dispatch: 4,
                base_seed: 101,
                ..ref_params
            },
        )
        .unwrap();
    let gpu_32 = pt
        .render(
            &cam,
            &env,
            &RtRenderParams {
                samples_per_dispatch: 32,
                base_seed: 202,
                ..ref_params
            },
        )
        .unwrap();
    let (rmse_4, _) = compute_rmse_hdr(gpu_4.hdr_rgba32f.as_ref().unwrap(), cpu_ref.hdr_rgba32f.as_ref().unwrap());
    let (rmse_32, _) = compute_rmse_hdr(gpu_32.hdr_rgba32f.as_ref().unwrap(), cpu_ref.hdr_rgba32f.as_ref().unwrap());
    println!("MC CONVERGENCE (32x32 vs 128spp CPU ref): 4spp_rmse={rmse_4:.5e}, 32spp_rmse={rmse_32:.5e}");
    assert!(
        rmse_32 < rmse_4,
        "expected 32 spp Monte Carlo RMSE ({rmse_32}) < 4 spp RMSE ({rmse_4})"
    );
}

#[test]
fn compute_rt_dome_sun_thinlens_and_lut3d_parity() {
    let mut scene = RtScene::new();
    let ground = scene.add_material(GpuRtMaterial::diffuse([0.55, 0.52, 0.48]));
    let chrome = scene.add_material(GpuRtMaterial::metallic_roughness([0.85, 0.87, 0.90], 0.95, 0.12));
    let ceramic = scene.add_material(GpuRtMaterial::metallic_roughness([0.75, 0.22, 0.18], 0.0, 0.25));

    scene.add_quad([-8.0, 0.0, 8.0], [8.0, 0.0, 8.0], [8.0, 0.0, -8.0], [-8.0, 0.0, -8.0], ground);
    scene.add_uv_sphere([-0.6, 0.6, 0.0], 0.6, 16, 24, chrome);
    scene.add_uv_sphere([0.8, 0.5, -1.2], 0.5, 16, 24, ceramic);

    let env = RtEnvironment {
        enabled: true,
        zenith: [0.35, 0.55, 0.95],
        horizon: [0.75, 0.80, 0.88],
        sun_enabled: true,
        sun_dir: [0.45, 0.78, 0.42],
        sun_half_angle_rad: 3.0_f32.to_radians(),
        sun_radiance: [14.0, 12.5, 10.5],
    };

    let cam_pinhole = RtCamera::look_at(
        [0.0, 1.35, 3.8],
        [0.0, 0.65, -0.3],
        [0.0, 1.0, 0.0],
        45.0_f32.to_radians(),
        0.0,
        3.8,
    );
    let cam_dof = RtCamera::look_at(
        [0.0, 1.35, 3.8],
        [0.0, 0.65, -0.3],
        [0.0, 1.0, 0.0],
        45.0_f32.to_radians(),
        0.06,
        3.8,
    );

    let lut = make_test_aces_log2_lut3d(33);
    let mut pt = GpuPathTracer::new().expect("init GpuPathTracer");
    pt.upload_scene(&mut scene).expect("upload outdoor scene");
    pt.set_lut3d(Some(&lut)).expect("upload 3D LUT");

    let params = RtRenderParams {
        width: 64,
        height: 48,
        samples_per_dispatch: 8,
        sample_offset: 0,
        max_bounces: 4,
        base_seed: 8080,
        reset_accum: true,
        exposure_scale: 1.0,
        tone_map: RtToneMapMode::Lut3D,
        readback_hdr: true,
    };

    let gpu_dof = pt.render(&cam_dof, &env, &params).expect("GPU dome+LUT+DoF render");
    let cpu_dof = cpu_trace_scene(&mut scene, &cam_dof, &env, Some(&lut), &params).expect("CPU dome+LUT+DoF render");
    let (hdr_rmse, _) = compute_rmse_hdr(
        gpu_dof.hdr_rgba32f.as_ref().unwrap(),
        cpu_dof.hdr_rgba32f.as_ref().unwrap(),
    );
    let (lut_rgba8_rmse, _) = compute_rmse_rgba8(&gpu_dof.display_rgba8, &cpu_dof.display_rgba8);

    println!(
        "DOME+SUN+DOF+LUT3D PARITY ({} / {}): 64x48@8spp | hdr_rmse={hdr_rmse:.5e} lut_rgba8_rmse={lut_rgba8_rmse:.5e}",
        pt.backend(),
        pt.adapter_name()
    );
    assert!(hdr_rmse < 0.02, "outdoor hdr_rmse too high: {hdr_rmse}");
    assert!(lut_rgba8_rmse < 0.015, "outdoor lut_rgba8_rmse too high: {lut_rgba8_rmse}");

    let gpu_pin = pt.render(&cam_pinhole, &env, &params).unwrap();
    assert_ne!(gpu_dof.display_rgba8, gpu_pin.display_rgba8, "thin-lens aperture must affect image");
}

#[test]
fn compute_rt_benchmark_mrays_per_sec() {
    let (mut scene, cam, env) = cornell_pbr_test_scene();
    let mut pt = GpuPathTracer::new().expect("init GpuPathTracer");
    pt.upload_scene(&mut scene).expect("upload scene");

    let lut = make_test_aces_log2_lut3d(33);
    pt.set_lut3d(Some(&lut)).expect("upload LUT");

    // Warmup dispatch (compiles/caches pipeline on driver)
    let warmup = RtRenderParams {
        width: 64,
        height: 64,
        samples_per_dispatch: 2,
        sample_offset: 0,
        max_bounces: 5,
        base_seed: 1,
        reset_accum: true,
        exposure_scale: 1.0,
        tone_map: RtToneMapMode::Lut3D,
        readback_hdr: false,
    };
    pt.render(&cam, &env, &warmup).unwrap();

    // Benchmark 128x128 @ 16 spp (~1M+ rays; fast enough on DX12 WARP while saturating GPU waves)
    let bench = RtRenderParams {
        width: 128,
        height: 128,
        samples_per_dispatch: 16,
        sample_offset: 0,
        max_bounces: 5,
        base_seed: 31415,
        reset_accum: true,
        exposure_scale: 1.0,
        tone_map: RtToneMapMode::Lut3D,
        readback_hdr: false,
    };
    let out = pt.render(&cam, &env, &bench).expect("benchmark render");
    assert!(out.total_rays >= 128 * 128 * 16);
    assert!(out.mrays_per_sec > 0.0 && out.wall_ms > 0.0);

    println!(
        "BENCH COMPUTE_RT ({} / {}): 128x128@16spp | total_rays={} | wall_ms={:.2} | mrays_per_sec={:.2}",
        pt.backend(),
        pt.adapter_name(),
        out.total_rays,
        out.wall_ms,
        out.mrays_per_sec
    );
}
