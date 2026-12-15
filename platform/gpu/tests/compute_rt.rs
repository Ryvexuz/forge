use std::time::Instant;

#[cfg(windows)]
fn process_rss_bytes() -> u64 {
    #[repr(C)]
    struct ProcessMemoryCounters {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut core::ffi::c_void;
        fn K32GetProcessMemoryInfo(
            process: *mut core::ffi::c_void,
            ppsmem_counters: *mut ProcessMemoryCounters,
            cb: u32,
        ) -> i32;
    }
    let mut pmc = std::mem::MaybeUninit::<ProcessMemoryCounters>::zeroed();
    // SAFETY: GetCurrentProcess returns a valid pseudo-handle; pmc size is passed accurately.
    let ok = unsafe {
        let ptr = pmc.as_mut_ptr();
        (*ptr).cb = std::mem::size_of::<ProcessMemoryCounters>() as u32;
        K32GetProcessMemoryInfo(GetCurrentProcess(), ptr, (*ptr).cb)
    };
    if ok != 0 {
        // SAFETY: K32GetProcessMemoryInfo succeeded and initialized pmc.
        unsafe { pmc.assume_init().working_set_size as u64 }
    } else {
        0
    }
}

#[cfg(target_os = "linux")]
fn rss_from_status(status: &str) -> u64 {
    let bytes = |key: &str| {
        let field = status
            .lines()
            .find_map(|line| line.strip_prefix(key))
            .unwrap_or_else(|| panic!("missing {key} in /proc/self/status"));
        field
            .trim()
            .strip_suffix(" kB")
            .and_then(|kb| kb.trim().parse::<u64>().ok())
            .and_then(|kb| kb.checked_mul(1024))
            .unwrap_or_else(|| panic!("invalid {key} {field:?} in /proc/self/status"))
    };
    let rss = bytes("VmRSS:");
    assert!(
        rss > 0 && rss <= bytes("VmSize:"),
        "implausible VmRSS {rss}"
    );
    rss
}

#[cfg(target_os = "linux")]
fn process_rss_bytes() -> u64 {
    let rss = rss_from_status(&std::fs::read_to_string("/proc/self/status").expect("read procfs"));
    // Both samples (including post-upload) should cover at least one showcase HDRI.
    assert!(rss >= 128 * 64 * size_of::<[f32; 4]>() as u64, "RSS {rss}");
    rss
}

#[cfg(target_os = "linux")]
#[test]
fn rss_uses_resident_kibibytes_not_virtual_size() {
    let status = "VmSize:\t  8192 kB\nVmHWM:\t  4096 kB\nVmRSS:\t  1234 kB\n";
    assert_eq!(rss_from_status(status), 1234 * 1024);
    assert!(process_rss_bytes() > 0);
}

#[cfg(not(any(windows, target_os = "linux")))]
fn process_rss_bytes() -> u64 {
    0
}

use gpu::compute_rt::{
    GpuAddressMode, GpuBvhNode, GpuHdriEnvMap, GpuLut3D, GpuPathTracer, GpuRtAreaLight,
    GpuRtMaterial, GpuRtTriangle, GpuTextureDesc, GpuTextureFilter, GpuTextureFormat,
    MAT_FLAG_ALPHA_STOCHASTIC, MAT_FLAG_OPACITY_FROM_ALPHA, RayQueryHit, RayQueryInput,
    RayQueryInstance, RayQueryService, RayTracingBackend, RtCamera, RtEnvironment, RtLutDomain,
    RtRenderOptions, RtRenderParams, RtScene, RtToneMapMode, compute_rmse_hdr, compute_rmse_rgba8,
    cornell_pbr_test_scene, cpu_trace_scene, cpu_trace_scene_with_options,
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

fn build_textured_materials_showcase_scene() -> (RtScene, RtCamera, RtEnvironment, GpuHdriEnvMap) {
    let mut scene = RtScene::new();

    // 1. Checkerboard sRGB albedo texture (64x64) with mipmaps
    let mut checker_bytes = Vec::with_capacity(64 * 64 * 4);
    for y in 0..64_u32 {
        for x in 0..64_u32 {
            let c = (((x / 8) + (y / 8)) % 2) == 0;
            if c {
                checker_bytes.extend_from_slice(&[225, 210, 190, 255]);
            } else {
                checker_bytes.extend_from_slice(&[65, 85, 115, 255]);
            }
        }
    }
    let checker_tex = scene
        .add_texture_rgba8(
            GpuTextureDesc {
                width: 64,
                height: 64,
                format: GpuTextureFormat::Rgba8Srgb,
                filter: GpuTextureFilter::Trilinear,
                address_u: GpuAddressMode::Repeat,
                address_v: GpuAddressMode::Repeat,
                generate_mipmaps: true,
            },
            &checker_bytes,
        )
        .unwrap();

    // 2. Tangent-space wave normal map (64x64 RGBA8)
    let mut normal_bytes = Vec::with_capacity(64 * 64 * 4);
    for y in 0..64_u32 {
        for x in 0..64_u32 {
            let u = (x as f32) / 64.0 * std::f32::consts::TAU * 4.0;
            let v = (y as f32) / 64.0 * std::f32::consts::TAU * 4.0;
            let nx = (u.cos() * 0.35).clamp(-0.9, 0.9);
            let ny = (v.sin() * 0.35).clamp(-0.9, 0.9);
            let nz = (1.0 - nx * nx - ny * ny).max(0.01).sqrt();
            normal_bytes.push(((nx * 0.5 + 0.5) * 255.0).round() as u8);
            normal_bytes.push(((ny * 0.5 + 0.5) * 255.0).round() as u8);
            normal_bytes.push(((nz * 0.5 + 0.5) * 255.0).round() as u8);
            normal_bytes.push(255);
        }
    }
    let normal_tex = scene
        .add_texture_rgba8(
            GpuTextureDesc {
                width: 64,
                height: 64,
                format: GpuTextureFormat::Rgba8Unorm,
                filter: GpuTextureFilter::Bilinear,
                address_u: GpuAddressMode::Repeat,
                address_v: GpuAddressMode::Repeat,
                generate_mipmaps: true,
            },
            &normal_bytes,
        )
        .unwrap();

    // 3. Height / bump map (64x64 RGBA32F)
    let mut height_px = Vec::with_capacity(64 * 64);
    for y in 0..64_u32 {
        for x in 0..64_u32 {
            let h = 0.5 + 0.5 * ((x as f32 * 0.4).sin() * (y as f32 * 0.4).cos());
            height_px.push([h, h, h, 1.0]);
        }
    }
    let height_tex = scene
        .add_texture_rgba32f(
            GpuTextureDesc {
                width: 64,
                height: 64,
                format: GpuTextureFormat::Rgba32Float,
                filter: GpuTextureFilter::Bilinear,
                address_u: GpuAddressMode::Repeat,
                address_v: GpuAddressMode::Repeat,
                generate_mipmaps: true,
            },
            &height_px,
        )
        .unwrap();

    // 4. Iris texture (64x64 RGBA8 sRGB)
    let mut iris_bytes = Vec::with_capacity(64 * 64 * 4);
    for y in 0..64_u32 {
        for x in 0..64_u32 {
            let dx = (x as f32 + 0.5) / 64.0 - 0.5;
            let dy = (y as f32 + 0.5) / 64.0 - 0.5;
            let r = (dx * dx + dy * dy).sqrt();
            let ang = dy.atan2(dx);
            let fibers = 0.5 + 0.5 * (ang * 18.0).sin();
            if r < 0.34 {
                let ir = (45.0 + 75.0 * fibers) as u8;
                let ig = (120.0 + 85.0 * fibers) as u8;
                let ib = (195.0 + 45.0 * fibers) as u8;
                iris_bytes.extend_from_slice(&[ir, ig, ib, 255]);
            } else {
                iris_bytes.extend_from_slice(&[240, 232, 228, 255]);
            }
        }
    }
    let iris_tex = scene
        .add_texture_rgba8(
            GpuTextureDesc {
                width: 64,
                height: 64,
                format: GpuTextureFormat::Rgba8Srgb,
                filter: GpuTextureFilter::Bilinear,
                address_u: GpuAddressMode::Clamp,
                address_v: GpuAddressMode::Clamp,
                generate_mipmaps: false,
            },
            &iris_bytes,
        )
        .unwrap();

    // 5. Alpha-cutout hair/eyelash card texture (32x32 RGBA8)
    let mut card_bytes = Vec::with_capacity(32 * 32 * 4);
    for y in 0..32_u32 {
        for x in 0..32_u32 {
            let strand = ((x * 3 + y) % 5) < 2 && y > 3 && y < 29;
            let alpha = if strand { 245_u8 } else { 15_u8 };
            card_bytes.extend_from_slice(&[55, 34, 22, alpha]);
        }
    }
    let card_tex = scene
        .add_texture_rgba8(
            GpuTextureDesc {
                width: 32,
                height: 32,
                format: GpuTextureFormat::Rgba8Srgb,
                filter: GpuTextureFilter::Nearest,
                address_u: GpuAddressMode::Clamp,
                address_v: GpuAddressMode::Clamp,
                generate_mipmaps: false,
            },
            &card_bytes,
        )
        .unwrap();

    // 6. ORM packed texture (R=AO, G=Roughness, B=Metallic)
    let mut orm_bytes = Vec::with_capacity(32 * 32 * 4);
    for y in 0..32_u32 {
        for x in 0..32_u32 {
            let ao = if !(4..=27).contains(&x) || !(4..=27).contains(&y) { 140 } else { 255 };
            let rough = (80 + ((x + y) % 8) * 16).min(240) as u8;
            let met = if ((x / 8) + (y / 8)) % 2 == 0 { 240 } else { 40 };
            orm_bytes.extend_from_slice(&[ao, rough, met, 255]);
        }
    }
    let orm_tex = scene
        .add_texture_rgba8(
            GpuTextureDesc {
                width: 32,
                height: 32,
                format: GpuTextureFormat::Rgba8Unorm,
                filter: GpuTextureFilter::Bilinear,
                address_u: GpuAddressMode::Mirror,
                address_v: GpuAddressMode::Mirror,
                generate_mipmaps: true,
            },
            &orm_bytes,
        )
        .unwrap();

    let floor_mat = scene.add_material(
        GpuRtMaterial::metallic_roughness([1.0, 1.0, 1.0], 1.0, 1.0)
            .with_albedo_tex(checker_tex)
            .with_orm_packed(orm_tex)
            .with_normal_tex(normal_tex, 0.75)
            .with_uv_transform([4.0, 4.0], [0.0, 0.0]),
    );
    let skin_mat = scene.add_material(
        GpuRtMaterial::skin([0.82, 0.56, 0.44], 0.34, 0.75, [1.0, 0.35, 0.18])
            .with_height_tex(height_tex, 0.25),
    );
    let eye_mat = scene.add_material(
        GpuRtMaterial::eye([1.0, 1.0, 1.0], 1.376, 0.34, 0.11, 0.08).with_albedo_tex(iris_tex),
    );
    let mut hair_mat_raw =
        GpuRtMaterial::hair([0.32, 0.19, 0.11], 0.22, 0.32, -0.05).with_albedo_tex(card_tex);
    hair_mat_raw = hair_mat_raw.with_opacity_tex(card_tex, 0.5, false);
    hair_mat_raw.flags |= MAT_FLAG_OPACITY_FROM_ALPHA;
    let hair_mat = scene.add_material(hair_mat_raw);

    let mut cloth_mat_raw = GpuRtMaterial::cloth(
        [0.42, 0.14, 0.22],
        0.55,
        [0.95, 0.78, 0.85],
        0.35,
        0.45,
        0.20,
    )
    .with_normal_tex(normal_tex, 0.45);
    cloth_mat_raw.flags |= MAT_FLAG_ALPHA_STOCHASTIC;
    let cloth_mat = scene.add_material(cloth_mat_raw);

    let light_mat = scene.add_material(GpuRtMaterial::emissive([12.0, 11.0, 9.5]));

    // Floor + ceiling area light
    scene.add_quad([-4.0, 0.0, 4.0], [4.0, 0.0, 4.0], [4.0, 0.0, -4.0], [-4.0, 0.0, -4.0], floor_mat);
    scene.add_quad([-0.6, 3.2, -0.6], [0.6, 3.2, -0.6], [0.6, 3.2, 0.6], [-0.6, 3.2, 0.6], light_mat);

    // 4 hero objects showcasing Skin, Eye, Hair card, and Cloth
    scene.add_uv_sphere([-1.1, 0.55, 0.0], 0.55, 16, 24, skin_mat);
    scene.add_uv_sphere([0.0, 0.50, 0.2], 0.50, 16, 24, eye_mat);
    scene.add_uv_sphere([1.1, 0.55, -0.1], 0.55, 16, 24, cloth_mat);
    scene.add_quad(
        [-0.45, 0.2, 0.95],
        [0.45, 0.2, 0.95],
        [0.45, 1.15, 0.95],
        [-0.45, 1.15, 0.95],
        hair_mat,
    );

    let cam = RtCamera::look_at(
        [0.0, 1.35, 3.6],
        [0.0, 0.55, 0.1],
        [0.0, 1.0, 0.0],
        42.0_f32.to_radians(),
        0.02,
        3.5,
    );
    let hdri = GpuHdriEnvMap::studio_softbox_dome(128, 64);
    let env = RtEnvironment {
        enabled: true,
        hdri_enabled: true,
        hdri_intensity: 0.85,
        hdri_rotation_rad: 0.25,
        ..RtEnvironment::default()
    };

    (scene, cam, env, hdri)
}

#[test]
fn compute_rt_pod_layouts_and_shader_validation() {
    assert_eq!(std::mem::size_of::<GpuBvhNode>(), 32);
    assert_eq!(std::mem::size_of::<GpuRtTriangle>(), 176);
    assert_eq!(std::mem::size_of::<GpuRtMaterial>(), 192);
    assert_eq!(std::mem::size_of::<GpuRtAreaLight>(), 64);
    assert_eq!(std::mem::size_of::<RayQueryInput>(), 32);
    assert_eq!(std::mem::size_of::<RayQueryHit>(), 32);
    assert_ne!(compute_rt_shader_hash(), 0);

    let pt = GpuPathTracer::new().expect("GpuPathTracer::new must initialize on active backend");
    let dev = GpuDevice::new(pt.backend()).expect("GpuDevice::new for active backend");
    dev.validate_wgsl_sources()
        .expect("all standard WGSL shaders including compute_rt.wgsl & ray_query_bvh.wgsl must validate");

    #[cfg(target_os = "linux")]
    {
        GpuDevice::new(BackendKind::Vulkan)
            .expect("Linux Vulkan device")
            .validate_wgsl_sources()
            .unwrap();
        assert!(GpuDevice::new(BackendKind::Dx12).is_err());
        println!("DX12 is absent by design on Linux");
    }
    #[cfg(not(target_os = "linux"))]
    {
        if let Ok(vk) = GpuDevice::new(BackendKind::Vulkan) {
            vk.validate_wgsl_sources().unwrap();
        }
        if let Ok(dx) = GpuDevice::new(BackendKind::Dx12) {
            dx.validate_wgsl_sources().unwrap();
        }
    }
}

#[test]
fn ray_counts_exclude_padding_in_partial_workgroups() {
    let (mut scene, _, env) = cornell_pbr_test_scene();
    // Look away from the scene so every sample traces exactly one ray.
    let cam = RtCamera::look_at([0., 100., 0.], [0., 101., 0.], [0., 0., 1.], 0.25, 0., 1.);
    let mut pt = GpuPathTracer::new().unwrap();
    pt.upload_scene(&mut scene).unwrap();
    for (width, height, spp) in [(13, 9, 3), (13, 9, 1), (1, 1, 2)] {
        let params = RtRenderParams {
            width,
            height,
            samples_per_dispatch: spp,
            ..Default::default()
        };
        let out = pt.render(&cam, &env, &params).unwrap();
        assert_eq!(out.total_rays, u64::from(width * height * spp));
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
    assert_eq!(
        run_a.display_rgba8, run_b.display_rgba8,
        "same seed must be bit-for-bit identical"
    );
    assert_eq!(
        run_a.hdr_rgba32f, run_b.hdr_rgba32f,
        "same seed HDR must be bit-for-bit identical"
    );

    let mut diff_seed = params;
    diff_seed.base_seed = 9999;
    let run_diff = pt.render(&cam, &env, &diff_seed).expect("render diff seed");
    assert_ne!(
        run_a.display_rgba8, run_diff.display_rgba8,
        "different seed must alter noise pattern"
    );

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
        "CORNELL PBR PARITY ({} / {} / {:?}): 64x64@16spp | gpu_rays={} cpu_rays={} | \
         hdr_rmse={hdr_rmse:.5e} hdr_max={hdr_max:.5e} | rgba8_rmse={rgba8_rmse:.5e} worst_u8={rgba8_worst} | \
         gpu={:.2}ms ({:.2} Mrays/s) cpu={:.2}ms ({:.2} Mrays/s)",
        pt.backend(),
        pt.adapter_name(),
        gpu_out.active_backend,
        gpu_out.total_rays,
        cpu_out.total_rays,
        gpu_out.wall_ms,
        gpu_out.mrays_per_sec,
        cpu_out.wall_ms,
        cpu_out.mrays_per_sec,
    );

    assert!(hdr_rmse < 0.02, "GPU vs CPU HDR RMSE too high: {hdr_rmse}");
    assert!(rgba8_rmse < 0.015, "GPU vs CPU RGBA8 RMSE too high: {rgba8_rmse}");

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
    let (rmse_4, _) =
        compute_rmse_hdr(gpu_4.hdr_rgba32f.as_ref().unwrap(), cpu_ref.hdr_rgba32f.as_ref().unwrap());
    let (rmse_32, _) =
        compute_rmse_hdr(gpu_32.hdr_rgba32f.as_ref().unwrap(), cpu_ref.hdr_rgba32f.as_ref().unwrap());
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
        ..RtEnvironment::default()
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
    let cpu_dof =
        cpu_trace_scene(&mut scene, &cam_dof, &env, Some(&lut), &params).expect("CPU dome+LUT+DoF render");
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
    assert!(
        lut_rgba8_rmse < 0.015,
        "outdoor lut_rgba8_rmse too high: {lut_rgba8_rmse}"
    );

    let gpu_pin = pt.render(&cam_pinhole, &env, &params).unwrap();
    assert_ne!(
        gpu_dof.display_rgba8, gpu_pin.display_rgba8,
        "thin-lens aperture must affect image"
    );
}

#[test]
fn compute_rt_textures_skin_eye_hair_cloth_hdri_and_aovs_parity() {
    let (mut scene, cam, env, hdri) = build_textured_materials_showcase_scene();
    let mut pt = GpuPathTracer::new().expect("init GpuPathTracer");
    pt.upload_scene(&mut scene).expect("upload showcase scene");
    pt.set_hdri_env(Some(&hdri)).expect("upload HDRI 2D CDF");

    let options = RtRenderOptions {
        params: RtRenderParams {
            width: 64,
            height: 48,
            samples_per_dispatch: 8,
            sample_offset: 0,
            max_bounces: 4,
            base_seed: 5511,
            reset_accum: true,
            exposure_scale: 1.0,
            tone_map: RtToneMapMode::AcesFilmic,
            readback_hdr: true,
        },
        exposure_ev: 0.25,
        white_balance_temp_k: 5600.0,
        white_balance_tint: 0.05,
        output_aovs: true,
        readback_display: true,
    };

    let gpu_out = pt.render_with_options(&cam, &env, &options).expect("GPU showcase render");
    let cpu_out =
        cpu_trace_scene_with_options(&mut scene, &cam, &env, Some(&hdri), None, &options)
            .expect("CPU showcase render");

    let (hdr_rmse, _) = compute_rmse_hdr(
        gpu_out.hdr_rgba32f.as_ref().unwrap(),
        cpu_out.hdr_rgba32f.as_ref().unwrap(),
    );
    let (alb_rmse, _) = compute_rmse_hdr(
        gpu_out.albedo_aov.as_ref().unwrap(),
        cpu_out.albedo_aov.as_ref().unwrap(),
    );
    let (norm_rmse, _) = compute_rmse_hdr(
        gpu_out.normal_aov.as_ref().unwrap(),
        cpu_out.normal_aov.as_ref().unwrap(),
    );
    let gpu_depth = gpu_out.depth_aov.as_ref().unwrap();
    let cpu_depth = cpu_out.depth_aov.as_ref().unwrap();
    let depth_rmse = (gpu_depth
        .iter()
        .zip(cpu_depth.iter())
        .map(|(a, b)| (f64::from(*a) - f64::from(*b)).powi(2))
        .sum::<f64>()
        / (gpu_depth.len() as f64))
        .sqrt();

    println!(
        "MATERIALS+TEXTURES+HDRI+AOV PARITY ({} / {:?}): hdr_rmse={hdr_rmse:.5e} alb_rmse={alb_rmse:.5e} norm_rmse={norm_rmse:.5e} depth_rmse={depth_rmse:.5e}",
        pt.adapter_name(),
        gpu_out.active_backend
    );

    assert!(hdr_rmse < 0.035, "textured multi-material HDR RMSE too high: {hdr_rmse}");
    assert!(alb_rmse < 0.02, "albedo AOV RMSE too high: {alb_rmse}");
    assert!(norm_rmse < 0.03, "normal AOV RMSE too high: {norm_rmse}");
    assert!(depth_rmse < 0.05, "depth AOV RMSE too high: {depth_rmse}");

    // Verify AOVs contain meaningful surface hits and sky misses
    let hit_pixels = gpu_out
        .normal_aov
        .as_ref()
        .unwrap()
        .iter()
        .filter(|n| n[3] > 0.5)
        .count();
    assert!(hit_pixels > 200 && hit_pixels < gpu_depth.len());

    // Exposure EV +1.0 must double linear HDR luminance
    let ev_plus = pt
        .render_with_options(
            &cam,
            &env,
            &RtRenderOptions {
                exposure_ev: options.exposure_ev + 1.0,
                ..options
            },
        )
        .unwrap();
    let lum_base: f64 = gpu_out
        .hdr_rgba32f
        .as_ref()
        .unwrap()
        .iter()
        .map(|p| f64::from(p[0] + p[1] + p[2]))
        .sum();
    let lum_plus: f64 = ev_plus
        .hdr_rgba32f
        .as_ref()
        .unwrap()
        .iter()
        .map(|p| f64::from(p[0] + p[1] + p[2]))
        .sum();
    let ratio = lum_plus / lum_base.max(1e-6);
    assert!((ratio - 2.0).abs() < 1e-3, "expected +1 EV to double HDR energy, got {ratio}");

    // White-balance warm (3500K) vs cool (9500K) must invert R/B tint ratio
    let warm = pt
        .render_with_options(
            &cam,
            &env,
            &RtRenderOptions {
                white_balance_temp_k: 3500.0,
                white_balance_tint: 0.0,
                ..options
            },
        )
        .unwrap();
    let cool = pt
        .render_with_options(
            &cam,
            &env,
            &RtRenderOptions {
                white_balance_temp_k: 9500.0,
                white_balance_tint: 0.0,
                ..options
            },
        )
        .unwrap();
    let mean_rb = |buf: &[[f32; 4]]| -> f64 {
        let (r, b) = buf.iter().fold((0.0_f64, 0.0_f64), |(sr, sb), p| {
            (sr + f64::from(p[0]), sb + f64::from(p[2]))
        });
        r / b.max(1e-6)
    };
    assert!(
        mean_rb(warm.hdr_rgba32f.as_ref().unwrap()) < mean_rb(cool.hdr_rgba32f.as_ref().unwrap()),
        "expected 3500K chromatic adaptation (cooling blue boost / or warmer inverse) to differ from 9500K"
    );
}

#[test]
fn compute_rt_hw_ray_query_vs_compute_bvh_parity_and_benchmark() {
    let rss_before = process_rss_bytes();
    let (mut scene, cam, env, hdri) = build_textured_materials_showcase_scene();
    let mut pt = GpuPathTracer::new().expect("init GpuPathTracer");
    pt.upload_scene(&mut scene).expect("upload showcase scene");
    pt.set_hdri_env(Some(&hdri)).expect("upload HDRI");
    let rss_after_upload = process_rss_bytes();
    let rss_delta_mb = (rss_after_upload.saturating_sub(rss_before) as f64) / (1024.0 * 1024.0);

    let accel = pt.last_accel_build_stats().expect("accel build stats");
    println!(
        "ACCEL BUILD ({} / {}): active={:?} tris={} blas_ms={:.3} tlas_ms={:.3} bvh_ms={:.3} rss_delta_mb={:.2}",
        pt.backend(),
        pt.adapter_name(),
        pt.active_rt_backend(),
        accel.tri_count,
        accel.blas_build_ms,
        accel.tlas_build_ms,
        accel.bvh_build_ms,
        rss_delta_mb,
    );

    if pt.backend() == BackendKind::Dx12 && pt.adapter_name().to_ascii_lowercase().contains("microsoft") {
        assert_eq!(pt.active_rt_backend(), RayTracingBackend::ComputeBvh);
    }

    if !pt.supports_hardware_ray_query() {
        println!(
            "HW RAY QUERY SKIPPED ON ADAPTER '{}' ({}) -> portable ComputeBvh active",
            pt.adapter_name(),
            pt.backend()
        );
        return;
    }

    assert_eq!(pt.active_rt_backend(), RayTracingBackend::HardwareRayQuery);
    assert_eq!(accel.bvh_build_ms, 0.0, "HW RT upload_scene must skip CPU BVH2 build");

    for (w, h, spp) in [(128_u32, 128_u32, 8_u32), (512_u32, 512_u32, 4_u32)] {
        let opt = RtRenderOptions {
            params: RtRenderParams {
                width: w,
                height: h,
                samples_per_dispatch: spp,
                sample_offset: 0,
                max_bounces: 4,
                base_seed: 2027,
                reset_accum: true,
                readback_hdr: true,
                ..RtRenderParams::default()
            },
            output_aovs: true,
            ..RtRenderOptions::default()
        };

        // Warmup + timed HardwareRayQuery
        pt.set_rt_backend(RayTracingBackend::HardwareRayQuery).unwrap();
        if pt.last_accel_build_stats().unwrap().backend != RayTracingBackend::HardwareRayQuery {
            pt.upload_scene(&mut scene).expect("rebuild hardware acceleration structures");
        }
        let _ = pt
            .render(
                &cam,
                &env,
                &RtRenderParams {
                    readback_hdr: false,
                    samples_per_dispatch: 1,
                    ..opt.params
                },
            )
            .unwrap();
        let hw_out = pt.render_with_options(&cam, &env, &opt).unwrap();

        // Warmup + timed ComputeBvh
        pt.set_rt_backend(RayTracingBackend::ComputeBvh).unwrap();
        pt.upload_scene(&mut scene).expect("upload scene with CPU BVH2");
        pt.set_hdri_env(Some(&hdri)).expect("rebind HDRI");
        let stats = pt.last_accel_build_stats().unwrap();
        assert_eq!(stats.backend, RayTracingBackend::ComputeBvh);
        assert_eq!((stats.blas_count, stats.instance_count), (0, 0));
        assert_eq!((stats.blas_build_ms, stats.tlas_build_ms), (0.0, 0.0));
        let _ = pt
            .render(
                &cam,
                &env,
                &RtRenderParams {
                    readback_hdr: false,
                    samples_per_dispatch: 1,
                    ..opt.params
                },
            )
            .unwrap();
        let bvh_out = pt.render_with_options(&cam, &env, &opt).unwrap();

        let (hdr_rmse, _) = compute_rmse_hdr(
            hw_out.hdr_rgba32f.as_ref().unwrap(),
            bvh_out.hdr_rgba32f.as_ref().unwrap(),
        );
        let (rgba8_rmse, _) = compute_rmse_rgba8(&hw_out.display_rgba8, &bvh_out.display_rgba8);

        println!(
            "HW_RT vs COMPUTE_BVH ({w}x{h}@{spp}spp): \
             HW={:.2}ms ({:.2} Mrays/s) | BVH={:.2}ms ({:.2} Mrays/s) | \
             hdr_rmse={hdr_rmse:.5e} rgba8_rmse={rgba8_rmse:.5e}",
            hw_out.wall_ms, hw_out.mrays_per_sec, bvh_out.wall_ms, bvh_out.mrays_per_sec
        );

        assert!(hdr_rmse < 0.02, "HW RT vs ComputeBvh HDR RMSE too high at {w}x{h}: {hdr_rmse}");
        assert!(rgba8_rmse < 0.015, "HW RT vs ComputeBvh RGBA8 RMSE too high at {w}x{h}: {rgba8_rmse}");
    }
}

#[test]
fn ray_query_service_100k_batch_and_dynamic_tlas_parity() {
    let (mut scene, _, _) = cornell_pbr_test_scene();
    scene.ensure_bvh_built().unwrap();
    let base_tris = scene.triangles.clone();

    let instances = [
        RayQueryInstance::identity(0, 10),
        RayQueryInstance {
            mesh_id: 0,
            transform: [
                1.0, 0.0, 0.0, 3.0,
                0.0, 1.0, 0.0, 0.0,
                0.0, 0.0, 1.0, 0.0,
            ],
            custom_index: 20,
            mask: 0xFF,
        },
    ];

    let mut rays = Vec::with_capacity(100_000);
    for i in 0..100_000_u32 {
        let fx = ((i % 316) as f32 / 315.0) * 5.0 - 1.2;
        let fy = ((i / 316) as f32 / 316.0) * 1.9 + 0.05;
        rays.push(RayQueryInput {
            origin: [fx, fy, 2.8],
            t_min: 1e-4,
            dir: [0.0, 0.0, -1.0],
            t_max: 50.0,
        });
    }

    let mut svc_bvh = RayQueryService::new(RayTracingBackend::ComputeBvh).unwrap();
    let bvh_stats = svc_bvh
        .upload_meshes_and_instances(std::slice::from_ref(&base_tris), &instances)
        .unwrap();
    let bvh_closest = svc_bvh.batch_closest_hit(&rays).unwrap();
    let bvh_any = svc_bvh.batch_any_hit(&rays).unwrap();
    let bvh_refit_ms = svc_bvh
        .update_tlas_instances(&[
            RayQueryInstance::identity(0, 10),
            RayQueryInstance {
                mesh_id: 0,
                transform: [
                    1.0, 0.0, 0.0, 3.25,
                    0.0, 1.0, 0.0, 0.0,
                    0.0, 0.0, 1.0, 0.0,
                ],
                custom_index: 20,
                mask: 0xFF,
            },
        ])
        .unwrap();

    println!(
        "RAY_QUERY_SERVICE ComputeBvh ({} / {}): 100k rays | closest={:.2}ms ({:.2} Mrays/s) | any={:.2}ms ({:.2} Mrays/s) | bvh_build={:.3}ms tlas_refit={:.3}ms",
        svc_bvh.backend(),
        svc_bvh.adapter_name(),
        bvh_closest.wall_ms,
        bvh_closest.mrays_per_sec,
        bvh_any.wall_ms,
        bvh_any.mrays_per_sec,
        bvh_stats.bvh_build_ms,
        bvh_refit_ms
    );

    if svc_bvh.supports_hardware_ray_query() {
        let mut svc_hw = RayQueryService::new(RayTracingBackend::HardwareRayQuery).unwrap();
        let hw_stats = svc_hw
            .upload_meshes_and_instances(&[base_tris], &instances)
            .unwrap();
        // Warmup
        let _ = svc_hw.batch_closest_hit(&rays[..1024]).unwrap();
        let hw_closest = svc_hw.batch_closest_hit(&rays).unwrap();
        let hw_any = svc_hw.batch_any_hit(&rays).unwrap();
        let hw_refit_ms = svc_hw
            .update_tlas_instances(&[
                RayQueryInstance::identity(0, 10),
                RayQueryInstance {
                    mesh_id: 0,
                    transform: [
                        1.0, 0.0, 0.0, 3.25,
                        0.0, 1.0, 0.0, 0.0,
                        0.0, 0.0, 1.0, 0.0,
                    ],
                    custom_index: 20,
                    mask: 0xFF,
                },
            ])
            .unwrap();

        println!(
            "RAY_QUERY_SERVICE HardwareRayQuery ({} / {}): 100k rays | closest={:.2}ms ({:.2} Mrays/s) | any={:.2}ms ({:.2} Mrays/s) | blas={:.3}ms tlas={:.3}ms tlas_refit={:.3}ms",
            svc_hw.backend(),
            svc_hw.adapter_name(),
            hw_closest.wall_ms,
            hw_closest.mrays_per_sec,
            hw_any.wall_ms,
            hw_any.mrays_per_sec,
            hw_stats.blas_build_ms,
            hw_stats.tlas_build_ms,
            hw_refit_ms
        );

        let mut mismatches = 0_usize;
        for (idx, (a, b)) in hw_closest.results.iter().zip(bvh_closest.results.iter()).enumerate() {
            if a.hit != b.hit
                || (a.hit == 1
                    && ((a.t - b.t).abs() > 1e-3 || a.instance_index != b.instance_index))
            {
                if mismatches < 5 {
                    println!("MISMATCH[{idx}] ray={:?}: hw={a:?} vs bvh={b:?}", rays[idx]);
                }
                mismatches += 1;
            }
        }
        assert!(
            mismatches <= 10,
            "excessive HW vs BVH batch_closest_hit mismatches: {mismatches}/100000"
        );
        assert_eq!(hw_any.results, bvh_any.results);

        // Verify dynamic TLAS refit actually moves instance 20 to x + 3.25
        let probe = [RayQueryInput {
            origin: [4.15, 0.5, 2.8],
            t_min: 1e-4,
            dir: [0.0, 0.0, -1.0],
            t_max: 50.0,
        }];
        let hw_moved = svc_hw.batch_closest_hit(&probe).unwrap();
        let bvh_moved = svc_bvh.batch_closest_hit(&probe).unwrap();
        assert_eq!(hw_moved.results[0].hit, 1);
        assert_eq!(hw_moved.results[0].instance_index, 20);
        assert_eq!(bvh_moved.results[0].hit, 1);
        assert_eq!(bvh_moved.results[0].instance_index, 20);
        assert!((hw_moved.results[0].t - bvh_moved.results[0].t).abs() < 1e-3);
    }

    let hit_count = bvh_any.results.iter().filter(|&&h| h != 0).count();
    assert!(hit_count > 10_000, "expected substantial hits across two Cornell instances, got {hit_count}");
}

#[test]
fn compute_rt_benchmark_mrays_per_sec() {
    let (mut scene, cam, env) = cornell_pbr_test_scene();
    let mut pt = GpuPathTracer::new().expect("init GpuPathTracer");
    pt.upload_scene(&mut scene).expect("upload scene");

    let lut = make_test_aces_log2_lut3d(33);
    pt.set_lut3d(Some(&lut)).expect("upload LUT");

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
    let t0 = Instant::now();
    let out = pt.render(&cam, &env, &bench).expect("benchmark render");
    let _host_ms = t0.elapsed().as_secs_f64() * 1e3;
    assert!(
        out.total_rays >= 128 * 128 * 16,
        "total_rays={} < {}",
        out.total_rays,
        128 * 128 * 16
    );
    assert!(out.mrays_per_sec > 0.0 && out.wall_ms > 0.0);

    println!(
        "BENCH COMPUTE_RT ({} / {} / {:?}): 128x128@16spp | total_rays={} | wall_ms={:.2} | mrays_per_sec={:.2}",
        pt.backend(),
        pt.adapter_name(),
        out.active_backend,
        out.total_rays,
        out.wall_ms,
        out.mrays_per_sec
    );
}

#[test]
fn compute_rt_prototype_blas_and_tlas_instancing_parity() {
    use gpu::compute_rt::RtInstance;

    let mut box_scene = RtScene::new();
    let mat_red = box_scene.add_material(GpuRtMaterial::metallic_roughness([0.85, 0.22, 0.18], 0.0, 0.35));
    let mat_blue = box_scene.add_material(GpuRtMaterial::metallic_roughness([0.20, 0.45, 0.85], 0.0, 0.35));
    let mat_floor = box_scene.add_material(GpuRtMaterial::diffuse([0.75, 0.75, 0.73]));
    let mat_light = box_scene.add_material(GpuRtMaterial::emissive([18.0, 17.0, 15.0]));

    box_scene.add_box([-0.5, 0.0, -0.5], [0.5, 1.0, 0.5], mat_red);
    let box_tris = box_scene.triangles.clone();

    let mut floor_builder = RtScene::new();
    floor_builder.add_quad([-4.0, 0.0, 4.0], [4.0, 0.0, 4.0], [4.0, 0.0, -4.0], [-4.0, 0.0, -4.0], mat_floor);
    let floor_tris = floor_builder.triangles.clone();

    let mut light_builder = RtScene::new();
    light_builder.add_quad([-1.2, 3.2, -1.2], [1.2, 3.2, -1.2], [1.2, 3.2, 1.2], [-1.2, 3.2, 1.2], mat_light);
    let light_tris = light_builder.triangles.clone();

    let mut inst_scene = RtScene::new();
    inst_scene.materials = box_scene.materials.clone();
    let p_box = inst_scene.add_prototype(&box_tris);
    let p_floor = inst_scene.add_prototype(&floor_tris);
    let p_light = inst_scene.add_prototype(&light_tris);

    let mut instances = vec![
        RtInstance::identity(p_floor),
        RtInstance::identity(p_light),
        RtInstance::new(p_box, [1.0, 0.0, 0.0, -1.1, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0], mat_red),
        RtInstance::new(p_box, [1.0, 0.0, 0.0, 1.1, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0], mat_blue),
        // Negative-determinant (mirrored X) instance to test normal/winding invariance
        RtInstance::new(p_box, [-0.8, 0.0, 0.0, 0.0, 0.0, 1.2, 0.0, 0.0, 0.0, 0.0, 0.8, -1.4], mat_blue),
    ];
    for &inst in &instances {
        inst_scene.add_instance(inst);
    }

    let cam = RtCamera::look_at([0.0, 2.0, 5.0], [0.0, 0.7, -0.3], [0.0, 1.0, 0.0], 45.0_f32.to_radians(), 0.0, 5.0);
    let env = RtEnvironment::default();
    let opt = RtRenderOptions {
        params: RtRenderParams {
            width: 128,
            height: 96,
            samples_per_dispatch: 16,
            sample_offset: 0,
            max_bounces: 4,
            base_seed: 99,
            reset_accum: true,
            exposure_scale: 1.0,
            tone_map: RtToneMapMode::AcesFilmic,
            readback_hdr: true,
        },
        output_aovs: false,
        ..RtRenderOptions::default()
    };

    let mut pt_hw = GpuPathTracer::new().expect("init GpuPathTracer");
    if !pt_hw.supports_hardware_ray_query() {
        return;
    }
    pt_hw.upload_scene(&mut inst_scene).expect("upload instanced HW scene");
    let stats = pt_hw.last_accel_build_stats().unwrap();
    assert_eq!(stats.bvh_build_ms, 0.0, "HW RT must skip CPU BVH2");
    assert_eq!(stats.blas_count, 3, "expected 3 shared prototype BLASes");
    assert_eq!(stats.instance_count, 5, "expected 5 TLAS instances");
    assert!(stats.blas_count < stats.instance_count);

    let hw_out = pt_hw.render_with_options(&cam, &env, &opt).unwrap();

    let mut bvh_scene = inst_scene.clone();
    let mut pt_bvh = GpuPathTracer::with_rt_backend(RayTracingBackend::ComputeBvh).unwrap();
    pt_bvh.upload_scene(&mut bvh_scene).unwrap();
    let bvh_out = pt_bvh.render_with_options(&cam, &env, &opt).unwrap();

    let (hdr_rmse, _) = compute_rmse_hdr(
        hw_out.hdr_rgba32f.as_ref().unwrap(),
        bvh_out.hdr_rgba32f.as_ref().unwrap(),
    );
    assert!(
        hdr_rmse < 0.025,
        "instanced HW RT vs flattened ComputeBvh HDR RMSE too high: {hdr_rmse}"
    );

    // Move instance 3 and verify TLAS-only update changes rendered pixels without BLAS rebuild
    instances[3].transform[3] = 0.2;
    instances[3].transform[11] = 0.8;
    let tlas_ms = pt_hw.update_tlas_instances(&instances).unwrap();
    let after_stats = pt_hw.last_accel_build_stats().unwrap();
    assert_eq!(after_stats.blas_build_ms, 0.0);
    assert!(tlas_ms >= 0.0);
    let moved_out = pt_hw.render_with_options(&cam, &env, &opt).unwrap();
    let (moved_diff, _) = compute_rmse_rgba8(&hw_out.display_rgba8, &moved_out.display_rgba8);
    assert!(moved_diff > 0.01, "expected TLAS instance move to change image");
}

#[test]
fn compute_rt_dielectric_rough_absorption_nested_ior_and_shadow_parity() {
    let mut scene = RtScene::new();
    let white = scene.add_material(GpuRtMaterial::diffuse([0.78, 0.78, 0.78]));
    let light = scene.add_material(GpuRtMaterial::emissive([18.0, 18.0, 18.0]));
    let rough_amber = scene.add_material(
        GpuRtMaterial::dielectric([1.0, 1.0, 1.0], 1.52)
            .with_roughness(0.24)
            .with_absorption([0.25, 1.35, 3.2])
            .with_dielectric_priority(10),
    );
    let inner_fluid = scene.add_material(
        GpuRtMaterial::dielectric([1.0, 1.0, 1.0], 1.333)
            .with_absorption([1.4, 0.25, 0.08])
            .with_dielectric_priority(20),
    );

    scene.add_quad([-2.0, 0.0, 2.0], [2.0, 0.0, 2.0], [2.0, 0.0, -2.0], [-2.0, 0.0, -2.0], white);
    scene.add_quad([-2.0, 0.0, -2.0], [2.0, 0.0, -2.0], [2.0, 2.5, -2.0], [-2.0, 2.5, -2.0], white);
    scene.add_quad([-0.6, 2.45, -0.6], [0.6, 2.45, -0.6], [0.6, 2.45, 0.6], [-0.6, 2.45, 0.6], light);
    scene.add_box([-0.75, 0.05, -0.45], [-0.05, 0.95, 0.35], rough_amber);
    scene.add_uv_sphere([-0.40, 0.50, -0.05], 0.22, 12, 18, inner_fluid);
    scene.add_uv_sphere([0.45, 0.45, 0.0], 0.35, 12, 18, rough_amber);

    let cam = RtCamera::look_at(
        [0.0, 1.0, 2.4],
        [0.0, 0.55, 0.0],
        [0.0, 1.0, 0.0],
        42.0_f32.to_radians(),
        0.0,
        2.4,
    );
    let env = RtEnvironment::default();
    let opt = RtRenderOptions {
        params: RtRenderParams {
            width: 48,
            height: 48,
            samples_per_dispatch: 8,
            sample_offset: 0,
            max_bounces: 6,
            base_seed: 2028,
            reset_accum: true,
            exposure_scale: 1.0,
            tone_map: RtToneMapMode::AcesFilmic,
            readback_hdr: true,
        },
        readback_display: true,
        ..RtRenderOptions::default()
    };

    let cpu_out = cpu_trace_scene_with_options(&mut scene, &cam, &env, None, None, &opt).unwrap();
    let mut pt = GpuPathTracer::new().expect("init GpuPathTracer");
    pt.upload_scene(&mut scene).unwrap();
    let gpu_out = pt.render_with_options(&cam, &env, &opt).unwrap();

    let (hdr_rmse, _) = compute_rmse_hdr(
        gpu_out.hdr_rgba32f.as_ref().unwrap(),
        cpu_out.hdr_rgba32f.as_ref().unwrap(),
    );
    assert!(
        hdr_rmse < 0.02,
        "rough/absorbed/nested dielectric GPU vs CPU HDR RMSE too high: {hdr_rmse}"
    );

    if pt.supports_hardware_ray_query() {
        pt.set_rt_backend(RayTracingBackend::ComputeBvh).unwrap();
        pt.upload_scene(&mut scene).unwrap();
        let bvh_out = pt.render_with_options(&cam, &env, &opt).unwrap();
        let (hw_bvh_rmse, _) = compute_rmse_hdr(
            gpu_out.hdr_rgba32f.as_ref().unwrap(),
            bvh_out.hdr_rgba32f.as_ref().unwrap(),
        );
        assert!(
            hw_bvh_rmse < 0.02,
            "rough/absorbed/nested dielectric HW vs ComputeBvh HDR RMSE too high: {hw_bvh_rmse}"
        );
    }

    // Verify shadow transmission through amber glass reaches the floor beneath it
    let floor_under_amber = &cpu_out.hdr_rgba32f.as_ref().unwrap()[40 * 48 + 30];
    assert!(
        floor_under_amber[0] > floor_under_amber[2] && floor_under_amber[0] > 0.05,
        "expected Beer-Lambert amber shadow transmittance on floor, got {:?}",
        floor_under_amber
    );
}
