//! Live evaluation benchmark comparing pure-Rust `JointATrousDenoiser` vs dynamically
//! loaded `OidnDenoiser` (CPU & CUDA) against a 256-spp reference, plus upscaler metrics.

use std::path::Path;
use std::time::Instant;

use foundation::rng::Rng;
use mediaio::denoise::{
    AovBuffer, DenoiseInput, ImageDenoiser, JointATrousConfig, JointATrousDenoiser, OidnConfig,
    OidnDenoiser, OidnDevicePreference, OidnQuality,
};
use mediaio::tiled::process_peak_rss_bytes;
use mediaio::upscale::{UpscaleAlgorithm, upscale_rgba32f};
use mediaio::visual_eval::{EvalImage, evaluate};

struct BenchScene {
    width: u32,
    height: u32,
    ref_beauty: Vec<f32>,
    noisy_8spp: Vec<f32>,
    noisy_16spp: Vec<f32>,
    albedo: Vec<f32>,
    normal: Vec<f32>,
    variance_8spp: Vec<f32>,
}

fn build_scene(width: u32, height: u32, seed: u64) -> BenchScene {
    let w = width as usize;
    let h = height as usize;
    let px = w * h;
    let mut ref_beauty = vec![0.0_f32; px * 4];
    let mut noisy_8spp = vec![0.0_f32; px * 4];
    let mut noisy_16spp = vec![0.0_f32; px * 4];
    let mut albedo = vec![0.0_f32; px * 3];
    let mut normal = vec![0.0_f32; px * 3];
    let mut variance_8spp = vec![0.0_f32; px];
    let mut rng = Rng::from_seed(seed);

    for y in 0..h {
        let v = (y as f32 + 0.5) / (h as f32);
        for x in 0..w {
            let u = (x as f32 + 0.5) / (w as f32);
            let idx = y * w + x;
            let sx = (u - 0.5) * (width as f32 / height as f32);
            let sy = v - 0.5;
            let r2 = sx * sx + sy * sy;
            let r = 0.28_f32;

            let (alb, nrm, clean, sigma) = if r2 <= r * r {
                let sz = (r * r - r2).sqrt();
                let nx = sx / r;
                let ny = -sy / r;
                let nz = sz / r;
                let strand = (u * 54.0 + (v * 6.0).sin() * 1.4).sin().abs() > 0.94 && v < 0.45;
                let alb = if strand {
                    [0.08, 0.06, 0.05]
                } else {
                    [0.85, 0.52, 0.36]
                };
                let ndl = (nx * 0.577 + ny * 0.577 + nz * 0.577).max(0.0);
                let irr = 0.18 + 0.85 * ndl;
                let spec = if strand {
                    0.02
                } else {
                    0.35 * (nx * 0.28 + ny * 0.28 + nz * 0.916).max(0.0).powf(32.0)
                };
                (
                    alb,
                    [nx, ny, nz],
                    [alb[0] * irr + spec, alb[1] * irr + spec, alb[2] * irr + spec],
                    0.22 + 0.15 * (1.0 - ndl),
                )
            } else if v > 0.58 {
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
                    0.24,
                )
            } else {
                let alb = if u < 0.5 {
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
                (alb, nrm, [alb[0] * irr, alb[1] * irr, alb[2] * irr], 0.18)
            };

            albedo[idx * 3..idx * 3 + 3].copy_from_slice(&alb);
            normal[idx * 3..idx * 3 + 3].copy_from_slice(&nrm);

            let mut s256 = [0.0_f32; 3];
            let mut s16 = [0.0_f32; 3];
            let mut s8 = [0.0_f32; 3];
            let mut l8 = [0.0_f32; 8];
            for s in 0..256 {
                let u1 = rng.next_f32_unit() + rng.next_f32_unit() - 1.0;
                let u2 = rng.next_f32_unit() + rng.next_f32_unit() - 1.0;
                let u3 = rng.next_f32_unit() + rng.next_f32_unit() - 1.0;
                let ff = if rng.next_f32_unit() > 0.992 { 1.4 } else { 1.0 };
                let c0 = (clean[0] * (1.0 + u1 * sigma * ff)).max(0.0);
                let c1 = (clean[1] * (1.0 + u2 * sigma * ff)).max(0.0);
                let c2 = (clean[2] * (1.0 + u3 * sigma * ff)).max(0.0);
                s256[0] += c0;
                s256[1] += c1;
                s256[2] += c2;
                if s < 16 {
                    s16[0] += c0;
                    s16[1] += c1;
                    s16[2] += c2;
                }
                if let Some(slot) = l8.get_mut(s) {
                    s8[0] += c0;
                    s8[1] += c1;
                    s8[2] += c2;
                    *slot = 0.2126 * c0 + 0.7152 * c1 + 0.0722 * c2;
                }
            }
            let m8 = l8.iter().sum::<f32>() / 8.0;
            let v8 = l8.iter().map(|&l| (l - m8) * (l - m8)).sum::<f32>() / 8.0;
            variance_8spp[idx] = v8 / 8.0;
            ref_beauty[idx * 4..idx * 4 + 4]
                .copy_from_slice(&[s256[0] / 256.0, s256[1] / 256.0, s256[2] / 256.0, 1.0]);
            noisy_16spp[idx * 4..idx * 4 + 4]
                .copy_from_slice(&[s16[0] / 16.0, s16[1] / 16.0, s16[2] / 16.0, 1.0]);
            noisy_8spp[idx * 4..idx * 4 + 4]
                .copy_from_slice(&[s8[0] / 8.0, s8[1] / 8.0, s8[2] / 8.0, 1.0]);
        }
    }
    BenchScene {
        width,
        height,
        ref_beauty,
        noisy_8spp,
        noisy_16spp,
        albedo,
        normal,
        variance_8spp,
    }
}

fn bench_denoiser(name: &str, d: &dyn ImageDenoiser, scene: &BenchScene, ref_eval: &EvalImage, spp: u32) {
    let input = DenoiseInput {
        width: scene.width,
        height: scene.height,
        beauty_rgba32f: if spp == 8 {
            &scene.noisy_8spp
        } else {
            &scene.noisy_16spp
        },
        albedo: Some(AovBuffer::rgb32f(&scene.albedo)),
        normal: Some(AovBuffer::rgb32f(&scene.normal)),
        temporal_variance: if spp == 8 {
            Some(&scene.variance_8spp)
        } else {
            None
        },
        prev_denoised_rgba32f: None,
    };
    let t0 = Instant::now();
    let out = d.denoise(&input).unwrap();
    let ms = t0.elapsed().as_secs_f64() * 1000.0;
    let ev = EvalImage::from_linear_rgba32f(scene.width, scene.height, &out.rgba32f).unwrap();
    let m = evaluate(ref_eval, &ev).unwrap();
    let rss_mb = process_peak_rss_bytes().unwrap_or(0) as f64 / (1024.0 * 1024.0);
    println!(
        "{name:<22} {spp:>2}-spp | {ms:>7.2} ms | PSNR={:>6.2} dB | SSIM={:.4} | MS-SSIM={:.4} | DE00={:.3} | peak_RSS={:.1} MiB",
        m.psnr_db, m.ssim, m.ms_ssim, m.ciede2000_mean, rss_mb
    );
}

fn main() {
    let scene = build_scene(512, 288, 0xBEEF_CAFE_2026);
    let ref_eval =
        EvalImage::from_linear_rgba32f(scene.width, scene.height, &scene.ref_beauty).unwrap();
    let n8_eval =
        EvalImage::from_linear_rgba32f(scene.width, scene.height, &scene.noisy_8spp).unwrap();
    let n16_eval =
        EvalImage::from_linear_rgba32f(scene.width, scene.height, &scene.noisy_16spp).unwrap();

    let m8 = evaluate(&ref_eval, &n8_eval).unwrap();
    let m16 = evaluate(&ref_eval, &n16_eval).unwrap();
    println!("=== Denoiser Benchmark (512x288 vs 256-spp reference) ===");
    println!(
        "Noisy baseline          8-spp |    0.00 ms | PSNR={:>6.2} dB | SSIM={:.4} | MS-SSIM={:.4} | DE00={:.3}",
        m8.psnr_db, m8.ssim, m8.ms_ssim, m8.ciede2000_mean
    );
    println!(
        "Noisy baseline         16-spp |    0.00 ms | PSNR={:>6.2} dB | SSIM={:.4} | MS-SSIM={:.4} | DE00={:.3}",
        m16.psnr_db, m16.ssim, m16.ms_ssim, m16.ciede2000_mean
    );

    let atrous = JointATrousDenoiser::new(JointATrousConfig {
        demodulate_albedo: true,
        ..JointATrousConfig::default()
    });
    bench_denoiser("JointATrous", &atrous, &scene, &ref_eval, 8);
    bench_denoiser("JointATrous", &atrous, &scene, &ref_eval, 16);

    if let Some(oidn_dir) = std::env::var("FORGE_OIDN_DIR")
        .ok()
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var("BROADSWORD_OIDN_DIR").ok().filter(|v| !v.is_empty()))
    {
        let p = Path::new(&oidn_dir);
        for (label, pref) in [
            ("OIDN-2.5.1-CPU", OidnDevicePreference::Cpu),
            ("OIDN-2.5.1-CUDA", OidnDevicePreference::Cuda),
        ] {
            match OidnDenoiser::load_from_dir(
                p,
                OidnConfig {
                    device: pref,
                    quality: OidnQuality::High,
                    clean_aux: true,
                },
            ) {
                Ok(oidn) => {
                    println!("Loaded {label}: {}", oidn.device_description());
                    // Warmup + timed run
                    let _ = oidn.denoise(&DenoiseInput {
                        width: scene.width,
                        height: scene.height,
                        beauty_rgba32f: &scene.noisy_8spp,
                        albedo: Some(AovBuffer::rgb32f(&scene.albedo)),
                        normal: Some(AovBuffer::rgb32f(&scene.normal)),
                        temporal_variance: None,
                        prev_denoised_rgba32f: None,
                    });
                    bench_denoiser(label, &oidn, &scene, &ref_eval, 8);
                    bench_denoiser(label, &oidn, &scene, &ref_eval, 16);
                }
                Err(e) => println!("{label} unavailable: {e}"),
            }
        }
    }

    println!("\n=== Upscaler Benchmark (256x256 -> 1024x1024) ===");
    let small = build_scene(256, 256, 42);
    let gt_1024 = build_scene(1024, 1024, 42);
    let gt_eval = EvalImage::from_linear_rgba32f(1024, 1024, &gt_1024.ref_beauty).unwrap();
    for algo in [
        UpscaleAlgorithm::Lanczos3,
        UpscaleAlgorithm::MitchellNetravali,
        UpscaleAlgorithm::EdgeDirected,
    ] {
        let t0 = Instant::now();
        let up = upscale_rgba32f(&small.ref_beauty, 256, 256, 1024, 1024, algo, 8).unwrap();
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        let ev = EvalImage::from_linear_rgba32f(1024, 1024, &up).unwrap();
        let m = evaluate(&gt_eval, &ev).unwrap();
        println!(
            "{algo:?} | {ms:>7.2} ms | PSNR={:>6.2} dB | SSIM={:.4} | GradSim={:.4}",
            m.psnr_db, m.ssim, m.gradient_similarity
        );
    }
}
