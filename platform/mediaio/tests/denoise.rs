use std::path::Path;
use std::time::Instant;

use foundation::rng::Rng;
use mediaio::denoise::{
    AovBuffer, DenoiseError, DenoiseInput, DenoiserBackendKind, DenoiserCapabilities,
    DenoiserSelector, DenoiserWorkload, DetailPreservingOidnConfig, ImageDenoiser,
    JointATrousConfig, JointATrousDenoiser, OIDN_VERIFIED_MANIFEST, OidnConfig, OidnDenoiser,
    OidnDevicePreference, restore_detail_over_oidn,
};
use mediaio::visual_eval::{EvalImage, evaluate};

struct SyntheticScene {
    width: u32,
    height: u32,
    ref_beauty: Vec<f32>,
    noisy_8spp: Vec<f32>,
    noisy_16spp: Vec<f32>,
    albedo_rgb: Vec<f32>,
    normal_rgb: Vec<f32>,
    variance_8spp: Vec<f32>,
}

fn generate_scene(width: u32, height: u32, seed: u64) -> SyntheticScene {
    let w = width as usize;
    let h = height as usize;
    let px = w * h;

    let mut ref_beauty = vec![0.0_f32; px * 4];
    let mut noisy_8spp = vec![0.0_f32; px * 4];
    let mut noisy_16spp = vec![0.0_f32; px * 4];
    let mut albedo_rgb = vec![0.0_f32; px * 3];
    let mut normal_rgb = vec![0.0_f32; px * 3];
    let mut variance_8spp = vec![0.0_f32; px];

    let mut rng = Rng::from_seed(seed);

    for y in 0..h {
        let v = (y as f32 + 0.5) / (h as f32);
        for x in 0..w {
            let u = (x as f32 + 0.5) / (w as f32);
            let idx = y * w + x;

            // Sphere at center
            let sx = (u - 0.5) * (width as f32 / height as f32);
            let sy = v - 0.5;
            let r2 = sx * sx + sy * sy;
            let sphere_r = 0.28_f32;

            let (alb, nrm, clean_rad, mc_sigma) = if r2 <= sphere_r * sphere_r {
                let sz = (sphere_r * sphere_r - r2).sqrt();
                let nx = sx / sphere_r;
                let ny = -sy / sphere_r;
                let nz = sz / sphere_r;
                // Fine 1-2px dark hair-like strands curving across the upper half of sphere
                let strand_wave = (u * 48.0 + (v * 6.0).sin() * 1.4).sin().abs();
                let is_strand = v < 0.45 && strand_wave > 0.94;
                let alb = if is_strand {
                    [0.08, 0.06, 0.05]
                } else {
                    [0.85, 0.52, 0.36]
                };
                let l_dir = [0.577_f32, 0.577, 0.577];
                let ndl = (nx * l_dir[0] + ny * l_dir[1] + nz * l_dir[2]).max(0.0);
                let irr = 0.18 + 0.85 * ndl;
                // Specular lobe
                let h_vec = [0.28_f32, 0.28, 0.916];
                let ndh = (nx * h_vec[0] + ny * h_vec[1] + nz * h_vec[2]).max(0.0);
                let spec = if is_strand { 0.02 } else { 0.35 * ndh.powf(32.0) };
                (
                    alb,
                    [nx, ny, nz],
                    [alb[0] * irr + spec, alb[1] * irr + spec, alb[2] * irr + spec],
                    0.75 + 0.35 * (1.0 - ndl),
                )
            } else if v > 0.58 {
                // Crisp checkerboard floor with tilted normal boundary
                let cx = ((u * 24.0).floor() as i32) + ((v * 18.0).floor() as i32);
                let alb = if cx & 1 == 0 {
                    [0.78, 0.76, 0.72]
                } else {
                    [0.16, 0.22, 0.34]
                };
                let shade = 0.35 + 0.45 * (1.0 - (u - 0.5).abs());
                (
                    alb,
                    [0.0, 1.0, 0.0],
                    [alb[0] * shade, alb[1] * shade, alb[2] * shade],
                    0.85,
                )
            } else {
                // Background wall with sharp normal corner & thin vertical struts
                let is_strut = ((x as isize - (w as isize / 5)).abs() <= 1)
                    || ((x as isize - (4 * w as isize / 5)).abs() <= 1);
                let alb = if is_strut {
                    [0.12, 0.14, 0.18]
                } else if u < 0.5 {
                    [0.30, 0.48, 0.68]
                } else {
                    [0.36, 0.52, 0.64]
                };
                let nrm = if u < 0.5 {
                    [0.2588, 0.0, 0.9659]
                } else {
                    [-0.2588, 0.0, 0.9659]
                };
                let irr = if u < 0.5 { 0.62 } else { 0.48 };
                (
                    alb,
                    nrm,
                    [alb[0] * irr, alb[1] * irr, alb[2] * irr],
                    0.70,
                )
            };

            albedo_rgb[idx * 3..idx * 3 + 3].copy_from_slice(&alb);
            normal_rgb[idx * 3..idx * 3 + 3].copy_from_slice(&nrm);

            // Simulate 256-spp reference vs 8-spp & 16-spp Monte Carlo sample variance
            let mut sum_256 = [0.0_f32; 3];
            let mut sum_16 = [0.0_f32; 3];
            let mut sum_8 = [0.0_f32; 3];
            let mut luma_vals_8 = [0.0_f32; 8];

            for s in 0..256 {
                // Zero-mean heavy-tailed-ish MC noise using Box-Muller / triangular sum
                let u1 = rng.next_f32_unit() + rng.next_f32_unit() - 1.0;
                let u2 = rng.next_f32_unit() + rng.next_f32_unit() - 1.0;
                let u3 = rng.next_f32_unit() + rng.next_f32_unit() - 1.0;
                let firefly = if rng.next_f32_unit() > 0.992 { 1.4 } else { 1.0 };
                let s0 = (clean_rad[0] * (1.0 + u1 * mc_sigma * firefly)).max(0.0);
                let s1 = (clean_rad[1] * (1.0 + u2 * mc_sigma * firefly)).max(0.0);
                let s2 = (clean_rad[2] * (1.0 + u3 * mc_sigma * firefly)).max(0.0);

                sum_256[0] += s0;
                sum_256[1] += s1;
                sum_256[2] += s2;
                if s < 16 {
                    sum_16[0] += s0;
                    sum_16[1] += s1;
                    sum_16[2] += s2;
                }
                if let Some(slot) = luma_vals_8.get_mut(s) {
                    sum_8[0] += s0;
                    sum_8[1] += s1;
                    sum_8[2] += s2;
                    *slot = 0.2126 * s0 + 0.7152 * s1 + 0.0722 * s2;
                }
            }

            let mean_8_l: f32 = luma_vals_8.iter().sum::<f32>() / 8.0;
            let var_8_l: f32 = luma_vals_8
                .iter()
                .map(|&l| (l - mean_8_l) * (l - mean_8_l))
                .sum::<f32>()
                / 8.0;
            variance_8spp[idx] = var_8_l / 8.0;

            ref_beauty[idx * 4..idx * 4 + 4]
                .copy_from_slice(&[sum_256[0] / 256.0, sum_256[1] / 256.0, sum_256[2] / 256.0, 1.0]);
            noisy_16spp[idx * 4..idx * 4 + 4]
                .copy_from_slice(&[sum_16[0] / 16.0, sum_16[1] / 16.0, sum_16[2] / 16.0, 1.0]);
            noisy_8spp[idx * 4..idx * 4 + 4]
                .copy_from_slice(&[sum_8[0] / 8.0, sum_8[1] / 8.0, sum_8[2] / 8.0, 1.0]);
        }
    }

    SyntheticScene {
        width,
        height,
        ref_beauty,
        noisy_8spp,
        noisy_16spp,
        albedo_rgb,
        normal_rgb,
        variance_8spp,
    }
}

#[test]
fn denoise_joint_atrous_improves_8spp_and_16spp_vs_256spp_reference() {
    let scene = generate_scene(256, 144, 0xBEEF_CAFE_2026);
    let ref_eval =
        EvalImage::from_linear_rgba32f(scene.width, scene.height, &scene.ref_beauty).unwrap();
    let noisy8_eval =
        EvalImage::from_linear_rgba32f(scene.width, scene.height, &scene.noisy_8spp).unwrap();
    let noisy16_eval =
        EvalImage::from_linear_rgba32f(scene.width, scene.height, &scene.noisy_16spp).unwrap();

    let m_noisy8 = evaluate(&ref_eval, &noisy8_eval).unwrap();
    let m_noisy16 = evaluate(&ref_eval, &noisy16_eval).unwrap();

    let denoiser = JointATrousDenoiser::new(JointATrousConfig {
        demodulate_albedo: true,
        ..JointATrousConfig::default()
    });

    let t0 = Instant::now();
    let out8 = denoiser
        .denoise(&DenoiseInput {
            width: scene.width,
            height: scene.height,
            beauty_rgba32f: &scene.noisy_8spp,
            albedo: Some(AovBuffer::rgb32f(&scene.albedo_rgb)),
            normal: Some(AovBuffer::rgb32f(&scene.normal_rgb)),
            temporal_variance: Some(&scene.variance_8spp),
            prev_denoised_rgba32f: None,
        })
        .unwrap();
    let ms8 = t0.elapsed().as_secs_f64() * 1000.0;

    let out16 = denoiser
        .denoise(&DenoiseInput {
            width: scene.width,
            height: scene.height,
            beauty_rgba32f: &scene.noisy_16spp,
            albedo: Some(AovBuffer::rgb32f(&scene.albedo_rgb)),
            normal: Some(AovBuffer::rgb32f(&scene.normal_rgb)),
            temporal_variance: None,
            prev_denoised_rgba32f: None,
        })
        .unwrap();

    let den8_eval = EvalImage::from_linear_rgba32f(scene.width, scene.height, &out8.rgba32f).unwrap();
    let den16_eval = EvalImage::from_linear_rgba32f(scene.width, scene.height, &out16.rgba32f).unwrap();

    let m_den8 = evaluate(&ref_eval, &den8_eval).unwrap();
    let m_den16 = evaluate(&ref_eval, &den16_eval).unwrap();

    println!(
        "8-spp noisy:  PSNR={:.2} dB SSIM={:.4} DE00={:.3}",
        m_noisy8.psnr_db, m_noisy8.ssim, m_noisy8.ciede2000_mean
    );
    println!(
        "8-spp JointATrous ({ms8:.1} ms): PSNR={:.2} dB SSIM={:.4} DE00={:.3}",
        m_den8.psnr_db, m_den8.ssim, m_den8.ciede2000_mean
    );
    println!(
        "16-spp noisy: PSNR={:.2} dB SSIM={:.4} DE00={:.3}",
        m_noisy16.psnr_db, m_noisy16.ssim, m_noisy16.ciede2000_mean
    );
    println!(
        "16-spp JointATrous: PSNR={:.2} dB SSIM={:.4} DE00={:.3}",
        m_den16.psnr_db, m_den16.ssim, m_den16.ciede2000_mean
    );

    assert!(
        m_den8.psnr_db > m_noisy8.psnr_db + 6.0,
        "expected > +6 dB PSNR gain on 8-spp: noisy={:.2}, denoised={:.2}",
        m_noisy8.psnr_db,
        m_den8.psnr_db
    );
    assert!(
        m_den8.ssim > m_noisy8.ssim + 0.08 && m_den8.ssim > 0.95,
        "expected strong SSIM gain: noisy={:.4}, denoised={:.4}",
        m_noisy8.ssim,
        m_den8.ssim
    );
    assert!(m_den8.ciede2000_mean < m_noisy8.ciede2000_mean * 0.5);

    assert!(m_den16.psnr_db > m_noisy16.psnr_db + 5.0);
    assert!(m_den16.ssim > m_noisy16.ssim + 0.04 && m_den16.ssim > 0.96);

    // Temporal accumulation test with frame 2
    let scene_f2 = generate_scene(scene.width, scene.height, 0x1234_5678_9ABC);
    let out_temporal = denoiser
        .denoise(&DenoiseInput {
            width: scene.width,
            height: scene.height,
            beauty_rgba32f: &scene_f2.noisy_8spp,
            albedo: Some(AovBuffer::rgb32f(&scene_f2.albedo_rgb)),
            normal: Some(AovBuffer::rgb32f(&scene_f2.normal_rgb)),
            temporal_variance: Some(&out8.variance),
            prev_denoised_rgba32f: Some(&out8.rgba32f),
        })
        .unwrap();
    let temp_eval =
        EvalImage::from_linear_rgba32f(scene.width, scene.height, &out_temporal.rgba32f).unwrap();
    let m_temp = evaluate(&ref_eval, &temp_eval).unwrap();
    println!(
        "8-spp temporal f2: PSNR={:.2} dB SSIM={:.4}",
        m_temp.psnr_db, m_temp.ssim
    );
    assert!(m_temp.psnr_db >= m_den8.psnr_db);
}

#[test]
fn denoise_oidn_missing_dir_and_manifest_invariants() {
    assert_eq!(OIDN_VERIFIED_MANIFEST.license, "Apache-2.0");
    const {
        assert!(OIDN_VERIFIED_MANIFEST.compressed_bytes < 150 * 1024 * 1024);
        assert!(OIDN_VERIFIED_MANIFEST.extracted_bytes < 150 * 1024 * 1024);
    }

    let err = OidnDenoiser::load_from_dir(
        Path::new("nonexistent_oidn_dir_12345"),
        OidnConfig {
            device: OidnDevicePreference::Auto,
            ..OidnConfig::default()
        },
    );
    assert!(matches!(err, Err(DenoiseError::MissingDirectory { .. })));

    // Validate input rejection on JointATrousDenoiser
    let d = JointATrousDenoiser::default();
    let bad = DenoiseInput::beauty_only(4, 4, &[0.0; 10]);
    assert!(matches!(d.denoise(&bad), Err(DenoiseError::InvalidInput(_))));
}

#[test]
fn denoiser_selector_is_workload_and_hardware_aware() {
    let unstaged = DenoiserSelector::new(DenoiserCapabilities::default());
    let large_aov = DenoiserWorkload {
        width: 1280,
        height: 720,
        frame_count: 1,
        has_albedo: true,
        has_normal: true,
        has_temporal_history: false,
        prefer_quality: true,
    };
    let d_unstaged = unstaged.select(large_aov);
    assert_eq!(d_unstaged.backend, DenoiserBackendKind::JointATrous);

    // Small preview & interactive temporal viewport prefer zero-cold-start JointATrous even when OIDN exists.
    let full_hw = DenoiserSelector::new(DenoiserCapabilities {
        oidn_staged: true,
        oidn_cpu_supported: true,
        oidn_cuda_supported: true,
    });
    let tiny = DenoiserWorkload {
        width: 128,
        height: 128,
        frame_count: 1,
        has_albedo: true,
        has_normal: true,
        has_temporal_history: false,
        prefer_quality: false,
    };
    assert_eq!(full_hw.select(tiny).backend, DenoiserBackendKind::JointATrous);

    let temporal_preview = DenoiserWorkload {
        width: 320,
        height: 180,
        frame_count: 1,
        has_albedo: true,
        has_normal: true,
        has_temporal_history: true,
        prefer_quality: false,
    };
    assert_eq!(full_hw.select(temporal_preview).backend, DenoiserBackendKind::JointATrous);

    // Large render or multi-frame batch selects OIDN CUDA when CUDA is available, else OIDN CPU.
    assert_eq!(full_hw.select(large_aov).backend, DenoiserBackendKind::OidnCuda);

    let cpu_only = DenoiserSelector::new(DenoiserCapabilities {
        oidn_staged: true,
        oidn_cpu_supported: true,
        oidn_cuda_supported: false,
    });
    assert_eq!(cpu_only.select(large_aov).backend, DenoiserBackendKind::OidnCpu);

    // Offline missing directory probes cleanly with zero panics and builds fallback JointATrousDenoiser.
    let missing_probe = DenoiserSelector::probe_dir(Path::new("nonexistent_oidn_dir_12345"));
    assert!(!missing_probe.capabilities().oidn_staged);
    let scene = generate_scene(64, 48, 0xCAFE_BEEF);
    let (dec, denoiser) = missing_probe.select_and_build(
        DenoiserWorkload {
            width: 64,
            height: 48,
            frame_count: 1,
            has_albedo: true,
            has_normal: true,
            has_temporal_history: false,
            prefer_quality: true,
        },
        OidnConfig::default(),
    );
    assert_eq!(dec.backend, DenoiserBackendKind::JointATrous);
    let out = denoiser
        .denoise(&DenoiseInput {
            width: scene.width,
            height: scene.height,
            beauty_rgba32f: &scene.noisy_8spp,
            albedo: Some(AovBuffer::rgb32f(&scene.albedo_rgb)),
            normal: Some(AovBuffer::rgb32f(&scene.normal_rgb)),
            temporal_variance: None,
            prev_denoised_rgba32f: None,
        })
        .unwrap();
    assert_eq!(out.rgba32f.len(), 64 * 48 * 4);
}

#[test]
fn denoise_live_oidn_251_cpu_and_cuda_when_staged() {
    let selector = DenoiserSelector::probe_runtime();
    let caps = selector.capabilities();
    eprintln!(
        "OIDN probe: staged={} cpu={} cuda={}",
        caps.oidn_staged, caps.oidn_cpu_supported, caps.oidn_cuda_supported
    );
    assert!(
        caps.oidn_staged && caps.oidn_cpu_supported,
        "expected staged OIDN 2.5.1 runtime with CPU support in this workspace"
    );

    let scene = generate_scene(256, 144, 0xBEEF_CAFE_2026);
    let ref_eval =
        EvalImage::from_linear_rgba32f(scene.width, scene.height, &scene.ref_beauty).unwrap();
    let noisy8_eval =
        EvalImage::from_linear_rgba32f(scene.width, scene.height, &scene.noisy_8spp).unwrap();
    let m_noisy = evaluate(&ref_eval, &noisy8_eval).unwrap();

    let input = DenoiseInput {
        width: scene.width,
        height: scene.height,
        beauty_rgba32f: &scene.noisy_8spp,
        albedo: Some(AovBuffer::rgb32f(&scene.albedo_rgb)),
        normal: Some(AovBuffer::rgb32f(&scene.normal_rgb)),
        temporal_variance: None,
        prev_denoised_rgba32f: None,
    };

    let t_cpu_init = Instant::now();
    let oidn_cpu = OidnDenoiser::discover(OidnConfig {
        device: OidnDevicePreference::Cpu,
        ..OidnConfig::default()
    })
    .expect("live OIDN CPU discovery must succeed");
    let cpu_init_ms = t_cpu_init.elapsed().as_secs_f64() * 1e3;
    let t_cpu = Instant::now();
    let out_cpu = oidn_cpu.denoise(&input).expect("live OIDN CPU denoise");
    let cpu_ms = t_cpu.elapsed().as_secs_f64() * 1e3;
    let m_cpu = evaluate(
        &ref_eval,
        &EvalImage::from_linear_rgba32f(scene.width, scene.height, &out_cpu.rgba32f).unwrap(),
    )
    .unwrap();
    eprintln!(
        "8-spp OIDN CPU ({}; init={:.1}ms exec={:.1}ms): PSNR={:.2} dB SSIM={:.4} DE00={:.3}",
        oidn_cpu.device_description(),
        cpu_init_ms,
        cpu_ms,
        m_cpu.psnr_db,
        m_cpu.ssim,
        m_cpu.ciede2000_mean,
    );
    assert!(m_cpu.psnr_db > m_noisy.psnr_db + 8.0);
    assert!(m_cpu.ssim > m_noisy.ssim + 0.08);
    assert!(m_cpu.ciede2000_mean < m_noisy.ciede2000_mean * 0.5);

    if caps.oidn_cuda_supported {
        let t_cuda_init = Instant::now();
        let oidn_cuda = OidnDenoiser::discover(OidnConfig {
            device: OidnDevicePreference::Cuda,
            ..OidnConfig::default()
        })
        .expect("live OIDN CUDA discovery must succeed");
        let cuda_init_ms = t_cuda_init.elapsed().as_secs_f64() * 1e3;
        let t_cuda = Instant::now();
        let out_cuda = oidn_cuda.denoise(&input).expect("live OIDN CUDA denoise");
        let cuda_ms = t_cuda.elapsed().as_secs_f64() * 1e3;
        let t_cuda_warm = Instant::now();
        let _ = oidn_cuda.denoise(&input).expect("live OIDN CUDA warm denoise");
        let cuda_warm_ms = t_cuda_warm.elapsed().as_secs_f64() * 1e3;
        let m_cuda = evaluate(
            &ref_eval,
            &EvalImage::from_linear_rgba32f(scene.width, scene.height, &out_cuda.rgba32f).unwrap(),
        )
        .unwrap();
        eprintln!(
            "8-spp OIDN CUDA ({}; init={:.1}ms first={:.1}ms warm={:.1}ms): PSNR={:.2} dB SSIM={:.4} DE00={:.3}",
            oidn_cuda.device_description(),
            cuda_init_ms,
            cuda_ms,
            cuda_warm_ms,
            m_cuda.psnr_db,
            m_cuda.ssim,
            m_cuda.ciede2000_mean,
        );
        assert!(m_cuda.psnr_db > m_noisy.psnr_db + 8.0);
        assert!(m_cuda.ssim > m_noisy.ssim + 0.08);

        let mut detail_buf = out_cuda.rgba32f.clone();
        restore_detail_over_oidn(
            scene.width,
            scene.height,
            &scene.noisy_8spp,
            &mut detail_buf,
            input.albedo,
            input.normal,
            DetailPreservingOidnConfig::default(),
        )
        .expect("detail-preserving OIDN restoration");
        let m_detail = evaluate(
            &ref_eval,
            &EvalImage::from_linear_rgba32f(scene.width, scene.height, &detail_buf).unwrap(),
        )
        .unwrap();
        eprintln!(
            "8-spp OIDN+Detail CUDA: PSNR={:.2} dB (raw={:.2}) SSIM={:.4} (raw={:.4}) GradSim={:.4} (raw={:.4})",
            m_detail.psnr_db,
            m_cuda.psnr_db,
            m_detail.ssim,
            m_cuda.ssim,
            m_detail.gradient_similarity,
            m_cuda.gradient_similarity,
        );
        assert!(
            m_detail.gradient_similarity >= m_cuda.gradient_similarity - 1e-4,
            "detail restoration must not degrade gradient similarity"
        );
        assert!(m_detail.psnr_db > m_noisy.psnr_db + 7.5);
    }
}
