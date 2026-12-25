use std::path::PathBuf;
use std::time::Instant;

use mediaio::denoise::{DenoiseInput, JointATrousConfig, JointATrousDenoiser};
use mediaio::enhance::{
    ContentHint, EnhanceError, EnhancementEngine, EnhancementRequest, FidelityMode,
    NeuralUpscalerBackend, ONNX_REAL_ESRGAN_DESIGN, ResourceBudget,
};
use mediaio::limits::DecodeLimits;
use mediaio::png::{PngColorType, decode_png_raw, encode_png_raw};
use mediaio::tiled::{
    BinaryRawSlab, BinaryRawSlabSource, MemoryRgba32fSource, StreamPixelFormat, StreamingPngSource,
    TiledSource, TiledUpscaleConfig, compute_adaptive_tile_plan, run_tiled_upscale_to_png,
};
use mediaio::upscale::{UpscaleAlgorithm, upscale_rgba32f};
use mediaio::visual_eval::{EvalImage, evaluate};

struct MockGenerativeNeuralUpscaler;

impl NeuralUpscalerBackend for MockGenerativeNeuralUpscaler {
    fn name(&self) -> &str {
        "MockRealESRGAN"
    }

    fn is_generative(&self) -> bool {
        true
    }

    fn scale_factor(&self) -> u32 {
        2
    }

    fn upscale_tile(
        &self,
        tile_rgba32f: &[f32],
        width: u32,
        height: u32,
        _hint: ContentHint,
    ) -> Result<(u32, u32, Vec<f32>), EnhanceError> {
        let out_w = width * 2;
        let out_h = height * 2;
        let up = upscale_rgba32f(
            tile_rgba32f,
            width,
            height,
            out_w,
            out_h,
            UpscaleAlgorithm::Lanczos3,
            1,
        )?;
        Ok((out_w, out_h, up))
    }
}

fn make_rich_pattern_rgba32f(w: u32, h: u32) -> Vec<f32> {
    let mut out = vec![0.0_f32; (w as usize) * (h as usize) * 4];
    for y in 0..h {
        let v = (y as f32) / (h as f32);
        for x in 0..w {
            let u = (x as f32) / (w as f32);
            let idx = ((y * w + x) as usize) * 4;
            // Diagonal high-contrast ramp + smooth radial glow + grid
            let diag = ((u - v).abs() * 32.0).cos() * 0.5 + 0.5;
            let checker = if ((x / 8) + (y / 8)) % 2 == 0 {
                0.85
            } else {
                0.15
            };
            let blend = if u < 0.5 { diag } else { checker };
            out[idx] = (0.1 + 0.8 * blend * (0.5 + 0.5 * u)).clamp(0.0, 1.0);
            out[idx + 1] = (0.15 + 0.75 * v * blend).clamp(0.0, 1.0);
            out[idx + 2] = (0.2 + 0.7 * (1.0 - u) * (1.0 - 0.5 * blend)).clamp(0.0, 1.0);
            out[idx + 3] = 1.0;
        }
    }
    out
}

fn scratch_subdir(name: &str) -> PathBuf {
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("..")
        .join("..")
        .join("scratch")
        .join("mediaio-tests")
        .join(name);
    std::fs::create_dir_all(&base).unwrap();
    base
}

#[test]
fn enhance_prohibits_silent_hallucination_in_faithful_mode() {
    assert_eq!(ONNX_REAL_ESRGAN_DESIGN.runtime_license, "MIT");
    assert_eq!(ONNX_REAL_ESRGAN_DESIGN.model_license, "BSD-3-Clause");

    let src = make_rich_pattern_rgba32f(32, 32);
    let neural = MockGenerativeNeuralUpscaler;
    let denoiser = JointATrousDenoiser::new(JointATrousConfig::default());

    let faithful_engine = EnhancementEngine::new(
        FidelityMode::FaithfulReconstruction,
        ResourceBudget::default(),
    )
    .with_denoiser(&denoiser)
    .with_neural_backend(&neural);

    let req = EnhancementRequest {
        target_width: 64,
        target_height: 64,
        content_hint: ContentHint::TextureMap,
        faithful_algorithm: None,
        enable_denoise: false,
    };
    let refused = faithful_engine.process_rgba32f(&DenoiseInput::beauty_only(32, 32, &src), req);
    assert!(matches!(
        refused,
        Err(EnhanceError::HallucinationProhibited { .. })
    ));

    // Faithful mode WITHOUT generative backend succeeds cleanly
    let clean_faithful = EnhancementEngine::new(
        FidelityMode::FaithfulReconstruction,
        ResourceBudget::default(),
    );
    for algo in [
        UpscaleAlgorithm::Lanczos3,
        UpscaleAlgorithm::MitchellNetravali,
        UpscaleAlgorithm::EdgeDirected,
    ] {
        let out = clean_faithful
            .process_rgba32f(
                &DenoiseInput::beauty_only(32, 32, &src),
                EnhancementRequest {
                    faithful_algorithm: Some(algo),
                    ..req
                },
            )
            .unwrap();
        assert_eq!((out.width, out.height), (64, 64));
    }

    // Generative mode permits neural backend
    let gen_engine = EnhancementEngine::new(
        FidelityMode::GenerativeEnhancement,
        ResourceBudget::default(),
    )
    .with_neural_backend(&neural);
    let gen_out = gen_engine
        .process_rgba32f(&DenoiseInput::beauty_only(32, 32, &src), req)
        .unwrap();
    assert_eq!((gen_out.width, gen_out.height), (64, 64));
    assert!(gen_out.used_algorithm_label.starts_with("Neural("));
}

#[test]
fn tiled_feather_blending_and_checkpoint_resume_are_bit_exact() {
    let dir = scratch_subdir("checkpoint-resume");
    let src_w = 96_u32;
    let src_h = 64_u32;
    let dst_w = 384_u32;
    let dst_h = 256_u32;
    let src_buf = make_rich_pattern_rgba32f(src_w, src_h);

    // Force multiple bands and tiles using a tight RAM budget so tile_h = 16 or 32
    let tight_budget = 128 * 1024;
    let plan = compute_adaptive_tile_plan(dst_w, dst_h, tight_budget, 8);
    assert!(plan.tiles_y >= 4, "expected multiple bands, got {}", plan.tiles_y);

    // 1. Uninterrupted reference PNG
    let full_png_path = dir.join("full.png");
    let mut mem_src_1 = MemoryRgba32fSource {
        width: src_w,
        height: src_h,
        rgba32f: &src_buf,
    };
    let full_cfg = TiledUpscaleConfig {
        dst_width: dst_w,
        dst_height: dst_h,
        algorithm: UpscaleAlgorithm::EdgeDirected,
        format: StreamPixelFormat::Rgb8,
        max_ram_bytes: tight_budget,
        threads: 2,
        halo: 8,
        checkpoint_dir: None,
        fast_png: true,
        stop_after_bands: None,
    };
    let rep_full = run_tiled_upscale_to_png(&mut mem_src_1, &full_png_path, None, &full_cfg).unwrap();
    assert!(rep_full.finished);

    // 2. Interrupted run after 2 bands + checkpoint resume
    let chk_dir = dir.join("chk");
    let _ = std::fs::remove_dir_all(&chk_dir);
    let resumed_png_path = dir.join("resumed.png");
    let mut mem_src_2 = MemoryRgba32fSource {
        width: src_w,
        height: src_h,
        rgba32f: &src_buf,
    };
    let stop_cfg = TiledUpscaleConfig {
        checkpoint_dir: Some(chk_dir.clone()),
        stop_after_bands: Some(2),
        ..full_cfg.clone()
    };
    let rep_stop =
        run_tiled_upscale_to_png(&mut mem_src_2, &resumed_png_path, None, &stop_cfg).unwrap();
    assert!(!rep_stop.finished);
    assert_eq!(rep_stop.completed_bands, 2);

    let mut mem_src_3 = MemoryRgba32fSource {
        width: src_w,
        height: src_h,
        rgba32f: &src_buf,
    };
    let resume_cfg = TiledUpscaleConfig {
        checkpoint_dir: Some(chk_dir.clone()),
        stop_after_bands: None,
        ..full_cfg.clone()
    };
    let rep_resumed =
        run_tiled_upscale_to_png(&mut mem_src_3, &resumed_png_path, None, &resume_cfg).unwrap();
    assert!(rep_resumed.finished);
    assert_eq!(rep_resumed.resumed_from_band, 2);

    let limits = DecodeLimits::standard_4k();
    let dec_full = decode_png_raw(&std::fs::read(&full_png_path).unwrap(), &limits).unwrap();
    let dec_resumed = decode_png_raw(&std::fs::read(&resumed_png_path).unwrap(), &limits).unwrap();
    assert_eq!(dec_full.data, dec_resumed.data, "resumed PNG must be bit-identical to uninterrupted run");

    // 3. Compare tiled output against untiled single-pass reference (zero seams!)
    let untiled_f32 = upscale_rgba32f(
        &src_buf,
        src_w,
        src_h,
        dst_w,
        dst_h,
        UpscaleAlgorithm::EdgeDirected,
        2,
    )
    .unwrap();
    let mut untiled_rgb8 = Vec::with_capacity((dst_w * dst_h * 3) as usize);
    for px in untiled_f32.as_chunks::<4>().0 {
        untiled_rgb8.push((px[0].clamp(0.0, 1.0) * 255.0).round() as u8);
        untiled_rgb8.push((px[1].clamp(0.0, 1.0) * 255.0).round() as u8);
        untiled_rgb8.push((px[2].clamp(0.0, 1.0) * 255.0).round() as u8);
    }
    let ev_ref = EvalImage::from_srgb_u8(dst_w, dst_h, 3, &untiled_rgb8).unwrap();
    let ev_tiled = EvalImage::from_srgb_u8(dst_w, dst_h, 3, &dec_full.data).unwrap();
    let m = evaluate(&ev_ref, &ev_tiled).unwrap();
    assert!(
        m.psnr_db > 55.0,
        "tiled feather-blended output must match untiled reference cleanly, got PSNR={:.2}",
        m.psnr_db
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn tiled_streaming_png_source_upscales_lanczos3_end_to_end() {
    let dir = scratch_subdir("png-stream-src");
    let src_w = 64_u32;
    let src_h = 48_u32;
    let mut rgb8 = vec![0_u8; (src_w * src_h * 3) as usize];
    for y in 0..src_h {
        for x in 0..src_w {
            let off = ((y * src_w + x) as usize) * 3;
            rgb8[off] = ((x * 4) & 255) as u8;
            rgb8[off + 1] = ((y * 5) & 255) as u8;
            rgb8[off + 2] = 180;
        }
    }
    let in_png = dir.join("in.png");
    let out_png = dir.join("out.png");
    let encoded = encode_png_raw(src_w, src_h, 8, &PngColorType::Rgb, &rgb8).unwrap();
    std::fs::write(&in_png, &encoded).unwrap();

    let mut src = StreamingPngSource::open(&in_png, &DecodeLimits::standard_4k(), 24).unwrap();
    let cfg = TiledUpscaleConfig {
        dst_width: 192,
        dst_height: 144,
        algorithm: UpscaleAlgorithm::Lanczos3,
        format: StreamPixelFormat::Rgba8,
        max_ram_bytes: 256 * 1024,
        threads: 2,
        halo: 8,
        checkpoint_dir: None,
        fast_png: true,
        stop_after_bands: None,
    };
    let rep = run_tiled_upscale_to_png(&mut src, &out_png, None, &cfg).unwrap();
    assert!(rep.finished);
    let dec = decode_png_raw(&std::fs::read(&out_png).unwrap(), &DecodeLimits::standard_4k()).unwrap();
    assert_eq!((dec.width, dec.height), (192, 144));
    assert_eq!(dec.color_type, PngColorType::Rgba);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn tiled_4k_to_32k_streaming_under_ram_budget_and_seam_free() {
    let dir = scratch_subdir("4k-to-32k");
    let src_w = 3840_u32;
    let src_h = 2160_u32;
    let dst_w = 32768_u32;
    let dst_h = 18432_u32; // 603,979,776 pixels (~604 MPix, 1.81 GB RGB8 / 7.25 GB RGBA32F)

    // Write 4K source to a disk-backed slab chunk-by-chunk so test setup uses < 4 MB RAM.
    let src_slab_path = dir.join("src_4k.slab");
    {
        let mut src_slab =
            BinaryRawSlab::create(&src_slab_path, src_w, src_h, StreamPixelFormat::Rgb8).unwrap();
        let chunk_rows = 64_u32;
        let mut chunk = vec![0_u8; (src_w as usize) * (chunk_rows as usize) * 3];
        let mut y = 0_u32;
        while y < src_h {
            let take = chunk_rows.min(src_h - y);
            for dy in 0..take {
                let gy = y + dy;
                let v = (gy as f32) / (src_h as f32);
                for x in 0..src_w {
                    let u = (x as f32) / (src_w as f32);
                    let off = ((dy * src_w + x) as usize) * 3;
                    let wave = ((u * 12.0 + v * 7.0) * std::f32::consts::TAU).sin() * 0.15 + 0.5;
                    chunk[off] = ((0.15 + 0.7 * u * wave).clamp(0.0, 1.0) * 255.0).round() as u8;
                    chunk[off + 1] = ((0.2 + 0.65 * v).clamp(0.0, 1.0) * 255.0).round() as u8;
                    chunk[off + 2] =
                        ((0.25 + 0.55 * (1.0 - u)).clamp(0.0, 1.0) * 255.0).round() as u8;
                }
            }
            src_slab
                .write_rows(y, take, &chunk[..(take as usize) * (src_w as usize) * 3])
                .unwrap();
            y += take;
        }
    }

    let out_png = dir.join("upscaled_32k.png");
    let out_slab = dir.join("upscaled_32k.slab");
    let budget_bytes = 192 * 1024 * 1024; // < 256 MB

    let mut source = BinaryRawSlabSource::open(&src_slab_path).unwrap();

    let t0 = Instant::now();
    let cfg = TiledUpscaleConfig {
        dst_width: dst_w,
        dst_height: dst_h,
        algorithm: UpscaleAlgorithm::MitchellNetravali,
        format: StreamPixelFormat::Rgb8,
        max_ram_bytes: budget_bytes,
        threads: std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4),
        halo: 16,
        checkpoint_dir: None,
        fast_png: true,
        stop_after_bands: None,
    };
    let report = run_tiled_upscale_to_png(&mut source, &out_png, Some(&out_slab), &cfg).unwrap();
    let elapsed_s = t0.elapsed().as_secs_f64();

    assert!(report.finished);
    assert_eq!(report.completed_bands, report.total_bands);

    let peak_mb = (report.peak_rss_bytes as f64) / (1024.0 * 1024.0);
    println!(
        "4K->32K (604 MPix): elapsed={elapsed_s:.2}s tile={}x{} halo={} bands={} peak_rss={peak_mb:.1} MiB (est_work={:.1} MiB)",
        report.plan.tile_w,
        report.plan.tile_h,
        report.plan.halo,
        report.total_bands,
        (report.plan.estimated_peak_ram_bytes as f64) / (1024.0 * 1024.0),
    );

    // Peak RSS must stay strictly < 256 MiB (far below 1.81 GB RGB8 / 7.25 GB RGBA32F).
    assert!(
        report.peak_rss_bytes < 256 * 1024 * 1024,
        "peak RSS {} bytes exceeded 256 MiB RAM budget",
        report.peak_rss_bytes
    );

    // Verify valid PNG header + IHDR dimensions without loading 1.81 GB into memory.
    {
        let f = std::fs::File::open(&out_png).unwrap();
        let dec = png::Decoder::new(std::io::BufReader::new(f));
        let reader = dec.read_info().unwrap();
        let info = reader.info();
        assert_eq!((info.width, info.height), (dst_w, dst_h));
        assert_eq!(info.color_type, png::ColorType::Rgb);
        assert_eq!(info.bit_depth, png::BitDepth::Eight);
    }

    // Verify zero seams across horizontal & vertical tile boundaries via random-access slab crop!
    {
        let mut slab = BinaryRawSlab::open(&out_slab).unwrap();
        let bx = report.plan.tile_w;
        let by = report.plan.tile_h;
        let patch = slab.read_rect(bx - 16, by - 16, 32, 32).unwrap();
        // Smooth gradient across tile boundary must have small adjacent pixel differences (zero step discontinuity)
        let mut max_step_x = 0_i32;
        let mut max_step_y = 0_i32;
        for py in 0..32_usize {
            for px in 0..32_usize {
                let off = (py * 32 + px) * 3;
                if px > 0 {
                    let prev = (py * 32 + (px - 1)) * 3;
                    for c in 0..3 {
                        max_step_x = max_step_x.max((i32::from(patch[off + c]) - i32::from(patch[prev + c])).abs());
                    }
                }
                if py > 0 {
                    let prev = ((py - 1) * 32 + px) * 3;
                    for c in 0..3 {
                        max_step_y = max_step_y.max((i32::from(patch[off + c]) - i32::from(patch[prev + c])).abs());
                    }
                }
            }
        }
        assert!(
            max_step_x <= 3 && max_step_y <= 3,
            "detected discontinuity across 32K tile boundary: max_step_x={max_step_x}, max_step_y={max_step_y}"
        );
    }

    // Clean up large temporary 32K PNG & slabs!
    let _ = std::fs::remove_file(&src_slab_path);
    let _ = std::fs::remove_file(&out_png);
    let _ = std::fs::remove_file(&out_slab);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn streaming_png_source_reads_grey_with_several_pixels_in_a_byte() {
    let dir = scratch_subdir("png-stream-grey");
    let path = dir.join("grey.png");
    // Two rows of eleven pixels, which count up from black and start again after white.
    let (width, height) = (11_usize, 2_usize);
    for bits in [1_usize, 2, 4, 8] {
        let most = (1_usize << bits) - 1;
        let pixel = |x: usize, y: usize| (x + y * width) % (most + 1);
        let row_len = (width * bits).div_ceil(8);
        let mut data = vec![0_u8; row_len * height];
        for y in 0..height {
            for x in 0..width {
                let shift = 8 - bits - (x * bits) % 8;
                data[y * row_len + x * bits / 8] |= (pixel(x, y) as u8) << shift;
            }
        }
        let depth = bits as u8;
        let encoded = encode_png_raw(11, 2, depth, &PngColorType::Grey, &data).unwrap();
        std::fs::write(&path, encoded).unwrap();
        let mut source = StreamingPngSource::open(&path, &DecodeLimits::standard_4k(), 4).unwrap();
        let mut rows = vec![0.0; width * height * 4];
        source.read_rows_rgba32f(0, 2, &mut rows).unwrap();
        for y in 0..height {
            for x in 0..width {
                let grey = pixel(x, y) as f32 / most as f32;
                let at = (y * width + x) * 4;
                let got = &rows[at..at + 4];
                let same = got[..3].iter().all(|v| (v - grey).abs() < 1e-6) && got[3] == 1.0;
                assert!(same, "{bits} bits, pixel {x} {y}: {got:?}, not {grey}");
            }
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}
