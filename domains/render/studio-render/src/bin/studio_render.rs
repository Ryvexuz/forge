use std::path::PathBuf;
use std::process::ExitCode;

use gpu::compute_rt::RayTracingBackend;
use path_tracer::color_pipeline::ColorPipeline;
use path_tracer::studio::ToneMapOp;
use path_tracer::usd_rt::{
    CharacterLookdevFraming, DenoiserMode, PreparedRtScene, RenderBackend, RenderSession,
};
use scene::character::CharacterBundle;
use scene::openusd_bridge::UsdLoadOptions;
use scene::usd_backend::UsdBackendKind;
use studio_render::{
    CropRect, DccRenderConfig, StudioRenderConfig, evaluate_png_pair,
    extract_reference_silhouette_profile, export_usd_for_mitsuba, make_upscaled_crop_png,
    render_bundle_rt_to_outputs, render_bundle_turnaround_rt, render_glb_to_outputs,
    render_turnaround_to_png, render_usd_to_outputs,
};

fn print_usage() {
    eprintln!(
        "Usage:\n\
         \x20 studio-render --bundle <path.bschar> --out <out.png> --width <W> --height <H> --spp <S> [options]\n\
         \x20 studio-render --usd <path.usd|usda|usdc|usdz> [--out <out.png>] [--exr <out.exr>] [--json-report <rep.json>] [options]\n\
         Unified DCC / USD / GPU Options:\n\
         \x20 --usd <path>                     OpenUSD stage (.usd, .usda, .usdc, .usdz)\n\
         \x20 --backend gpu|cpu                Path-tracing execution backend (default: gpu for --usd)\n\
         \x20 --rt-backend auto|hw|bvh         GPU RT backend: Auto (HW ray query w/ BVH fallback), hw, or bvh\n\
         \x20 --cpu-rt auto|embree|bvh         CPU RT acceleration backend (default: auto)\n\
         \x20 --turnaround-rt                  Render 4-panel BSCHAR01 turnaround via unified GPU/CPU RT\n\
         \x20 --compare-ref <ref.png>          Score output against reference PNG via mediaio::visual_eval\n\
         \x20 --sheet-out <sheet.png>          Write side-by-side comparison sheet PNG\n\
         \x20 --color-pipeline ocio-aces2|khronos  Display transform (default: ocio-aces2 for --usd)\n\
         \x20 --exr <path.exr>                 HDR linear RGBA32F OpenEXR output\n\
         \x20 --json-report <path.json>        Deterministic JSON telemetry report\n\
         \x20 --focal-mm <F>                   Thin-lens focal length in mm\n\
         \x20 --sensor-mm <W>                  Sensor width in mm (default: 36)\n\
         \x20 --fstop <N>                      Lens f-stop for aperture bokeh (0 = pinhole)\n\
         \x20 --focus-dist <M>                 Focus distance in meters\n\
         \x20 --cam-eye x,y,z                  Camera eye position override\n\
         \x20 --cam-target x,y,z               Camera look-at target override\n\
         \x20 --exposure <E>                   Linear exposure multiplier (default: 1.0)\n\
         \x20 --max-bounces <B>                Maximum path bounces for RT engine (default: 10)\n\
         \x20 --no-hair                        Omit hair strands in BSCHAR01 RT mode\n\
         Classic Turnaround Options:\n\
         \x20 --panels 0,1,2,3                 Comma-separated panel indices (default: all)\n\
         \x20 --tile-dir <dir>                 Resumable panel tile cache directory\n\
         \x20 --resume                         Skip tiles already marked done in --tile-dir\n\
         \x20 --denoise                        Enable denoiser (auto-selects OIDN CUDA/CPU or JointATrous)\n\
         \x20 --no-denoise                     Disable denoiser\n\
         \x20 --denoiser auto|oidn-cuda|oidn-cpu|atrous|none  Explicit denoiser mode\n\
         \x20 --tonemap <mode>                 khronos (default) | aces | agx | linear\n\
         \x20 --crop x,y,w,h                   1:1 sub-rectangle crop in full-canvas pixels\n\
         \x20 --tile-size <N>                  Interior tile size in pixels (default: 256)\n\
         \x20 --threads <N>                    Worker threads per tile (default: 0 = auto)\n\
         \x20 --seed <S>                       Deterministic base RNG seed (default: 1)\n\
         \x20 --max-depth <D>                  Maximum path depth (default: 6)\n\
         \x20 --sss-steps <N>                  Maximum random-walk SSS steps (default: 64)\n\
         \x20 --variance-threshold <V>         Adaptive sampling variance threshold (default: 0.0)"
    );
}

fn parse_u32_list(raw: &str) -> Result<Vec<u32>, String> {
    if raw.trim().is_empty() {
        return Err("empty --panels list".into());
    }
    raw.split(',')
        .map(|part| {
            part.trim()
                .parse::<u32>()
                .map_err(|e| format!("invalid panel index `{part}`: {e}"))
        })
        .collect()
}

fn parse_crop(raw: &str) -> Result<CropRect, String> {
    let parts: Vec<&str> = raw.split(',').collect();
    if parts.len() != 4 {
        return Err(format!("--crop expects x,y,w,h, got `{raw}`"));
    }
    let parse_one = |s: &str, name: &str| -> Result<u32, String> {
        s.trim()
            .parse::<u32>()
            .map_err(|e| format!("invalid crop {name} `{s}`: {e}"))
    };
    Ok(CropRect {
        x: parse_one(parts[0], "x")?,
        y: parse_one(parts[1], "y")?,
        width: parse_one(parts[2], "w")?,
        height: parse_one(parts[3], "h")?,
    })
}

fn parse_vec3(raw: &str, flag: &str) -> Result<[f64; 3], String> {
    let parts: Vec<&str> = raw.split(',').collect();
    if parts.len() != 3 {
        return Err(format!("{flag} expects x,y,z, got `{raw}`"));
    }
    let p = |idx: usize| -> Result<f64, String> {
        let v = parts[idx]
            .trim()
            .parse::<f64>()
            .map_err(|e| format!("invalid {flag} component `{}`: {e}", parts[idx]))?;
        if !v.is_finite() {
            return Err(format!("non-finite {flag} component"));
        }
        Ok(v)
    };
    Ok([p(0)?, p(1)?, p(2)?])
}

fn parse_tonemap(raw: &str) -> Result<ToneMapOp, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "khronos" | "khronos-pbr-neutral" | "pbr-neutral" => Ok(ToneMapOp::KhronosPbrNeutral),
        "aces" | "aces-fitted" => Ok(ToneMapOp::AcesFitted),
        "agx" | "agx-punchy" => Ok(ToneMapOp::AgxPunchy),
        "linear" => Ok(ToneMapOp::Linear),
        other => Err(format!(
            "unknown --tonemap `{other}` (expected khronos, aces, agx, or linear)"
        )),
    }
}

fn next_arg<'a>(args: &'a [String], i: &mut usize, flag: &str) -> Result<&'a str, String> {
    *i += 1;
    args.get(*i)
        .map(String::as_str)
        .ok_or_else(|| format!("missing value for {flag}"))
}

fn run(args: &[String]) -> Result<(), String> {
    let mut bundle_path: Option<PathBuf> = None;
    let mut usd_path: Option<PathBuf> = None;
    let mut glb_path: Option<PathBuf> = None;
    let mut tex_dir_path: Option<PathBuf> = None;
    let mut glb_framing = CharacterLookdevFraming::HeadShoulders;
    let mut out_path: Option<PathBuf> = None;
    let mut exr_path: Option<PathBuf> = None;
    let mut json_report_path: Option<PathBuf> = None;

    let mut width: Option<u32> = None;
    let mut height: Option<u32> = None;
    let mut spp: Option<u32> = None;

    let mut backend_flag: Option<RenderBackend> = None;
    let mut rt_backend_flag: Option<RayTracingBackend> = None;
    let mut cpu_rt_backend_flag: Option<path_tracer::embree_rt::CpuRtBackend> = None;
    let mut turnaround_rt = false;
    let mut compare_ref_path: Option<PathBuf> = None;
    let mut sheet_out_path: Option<PathBuf> = None;
    let mut export_scene_dir: Option<PathBuf> = None;
    let mut color_pipeline_flag: Option<ColorPipeline> = None;
    let mut focal_mm: Option<f64> = None;
    let mut sensor_mm: Option<f64> = None;
    let mut fstop: Option<f64> = None;
    let mut focus_dist: Option<f64> = None;
    let mut cam_eye: Option<[f64; 3]> = None;
    let mut cam_target: Option<[f64; 3]> = None;
    let mut exposure_scale: f32 = 1.0;
    let mut max_bounces: u32 = 10;
    let mut include_hair = true;
    let mut denoiser_mode: Option<DenoiserMode> = None;
    let mut usd_backend: Option<UsdBackendKind> = None;
    let mut warm_json_path: Option<PathBuf> = None;
    let mut eval_pair: Option<(PathBuf, PathBuf)> = None;
    let mut crop_zoom: Option<(PathBuf, mediaio::visual_eval::CropRegion, u32, u32, PathBuf)> = None;
    let mut extract_profile: Option<(PathBuf, PathBuf)> = None;

    let mut config = StudioRenderConfig {
        denoise: false,
        ..StudioRenderConfig::default()
    };

    let mut i = 1_usize;
    while i < args.len() {
        let flag = args[i].as_str();
        match flag {
            "-h" | "--help" => {
                print_usage();
                return Ok(());
            }
            "--bundle" => {
                bundle_path = Some(PathBuf::from(next_arg(args, &mut i, flag)?));
            }
            "--usd" => {
                usd_path = Some(PathBuf::from(next_arg(args, &mut i, flag)?));
            }
            "--glb" | "--vrm" => {
                glb_path = Some(PathBuf::from(next_arg(args, &mut i, flag)?));
            }
            "--tex-dir" => {
                tex_dir_path = Some(PathBuf::from(next_arg(args, &mut i, flag)?));
            }
            "--framing" => {
                glb_framing = CharacterLookdevFraming::parse(next_arg(args, &mut i, flag)?)?;
            }
            "--out" => {
                out_path = Some(PathBuf::from(next_arg(args, &mut i, flag)?));
            }
            "--exr" => {
                exr_path = Some(PathBuf::from(next_arg(args, &mut i, flag)?));
            }
            "--json-report" => {
                json_report_path = Some(PathBuf::from(next_arg(args, &mut i, flag)?));
            }
            "--backend" => {
                backend_flag = Some(RenderBackend::parse(next_arg(args, &mut i, flag)?)?);
            }
            "--rt-backend" => {
                let raw = next_arg(args, &mut i, flag)?;
                rt_backend_flag = Some(match raw.trim().to_ascii_lowercase().as_str() {
                    "auto" => RayTracingBackend::Auto,
                    "hw" | "hw-ray-query" | "hardware" => RayTracingBackend::HardwareRayQuery,
                    "bvh" | "compute" | "compute-bvh" => RayTracingBackend::ComputeBvh,
                    other => return Err(format!("unknown --rt-backend `{other}` (expected auto|hw|bvh)")),
                });
            }
            "--cpu-rt" => {
                let raw = next_arg(args, &mut i, flag)?;
                cpu_rt_backend_flag = Some(path_tracer::embree_rt::CpuRtBackend::parse(raw)?);
            }
            "--turnaround-rt" => {
                turnaround_rt = true;
            }
            "--compare-ref" => {
                compare_ref_path = Some(PathBuf::from(next_arg(args, &mut i, flag)?));
            }
            "--sheet-out" => {
                sheet_out_path = Some(PathBuf::from(next_arg(args, &mut i, flag)?));
            }
            "--export-scene" => {
                export_scene_dir = Some(PathBuf::from(next_arg(args, &mut i, flag)?));
            }
            "--color-pipeline" => {
                color_pipeline_flag = Some(ColorPipeline::parse(next_arg(args, &mut i, flag)?)?);
            }
            "--focal-mm" => {
                let v = next_arg(args, &mut i, flag)?;
                focal_mm = Some(v.parse::<f64>().map_err(|e| format!("invalid --focal-mm: {e}"))?);
            }
            "--sensor-mm" => {
                let v = next_arg(args, &mut i, flag)?;
                sensor_mm = Some(v.parse::<f64>().map_err(|e| format!("invalid --sensor-mm: {e}"))?);
            }
            "--fstop" => {
                let v = next_arg(args, &mut i, flag)?;
                fstop = Some(v.parse::<f64>().map_err(|e| format!("invalid --fstop: {e}"))?);
            }
            "--focus-dist" => {
                let v = next_arg(args, &mut i, flag)?;
                focus_dist = Some(v.parse::<f64>().map_err(|e| format!("invalid --focus-dist: {e}"))?);
            }
            "--cam-eye" => {
                cam_eye = Some(parse_vec3(next_arg(args, &mut i, flag)?, flag)?);
            }
            "--cam-target" => {
                cam_target = Some(parse_vec3(next_arg(args, &mut i, flag)?, flag)?);
            }
            "--exposure" => {
                let v = next_arg(args, &mut i, flag)?;
                exposure_scale = v.parse::<f32>().map_err(|e| format!("invalid --exposure: {e}"))?;
            }
            "--max-bounces" => {
                let v = next_arg(args, &mut i, flag)?;
                max_bounces = v.parse::<u32>().map_err(|e| format!("invalid --max-bounces: {e}"))?;
            }
            "--no-hair" => {
                include_hair = false;
            }
            "--width" => {
                let v = next_arg(args, &mut i, flag)?;
                width = Some(v.parse::<u32>().map_err(|e| format!("invalid --width: {e}"))?);
            }
            "--height" => {
                let v = next_arg(args, &mut i, flag)?;
                height = Some(v.parse::<u32>().map_err(|e| format!("invalid --height: {e}"))?);
            }
            "--spp" => {
                let v = next_arg(args, &mut i, flag)?;
                spp = Some(v.parse::<u32>().map_err(|e| format!("invalid --spp: {e}"))?);
            }
            "--panels" => {
                let v = next_arg(args, &mut i, flag)?;
                config.panels = parse_u32_list(v)?;
            }
            "--tile-dir" => {
                config.tile_dir = Some(PathBuf::from(next_arg(args, &mut i, flag)?));
            }
            "--resume" => {
                config.resume = true;
            }
            "--denoise" => {
                config.denoise = true;
                if matches!(denoiser_mode, Some(DenoiserMode::None)) {
                    denoiser_mode = Some(DenoiserMode::Auto);
                }
            }
            "--no-denoise" => {
                config.denoise = false;
                denoiser_mode = Some(DenoiserMode::None);
            }
            "--denoiser" => {
                let mode = DenoiserMode::parse(next_arg(args, &mut i, flag)?)?;
                denoiser_mode = Some(mode);
                config.denoise = mode != DenoiserMode::None;
            }
            "--usd-backend" => {
                let raw = next_arg(args, &mut i, flag)?;
                usd_backend = match raw.trim().to_ascii_lowercase().as_str() {
                    "auto" => None,
                    "pure-rust" | "rust" => Some(UsdBackendKind::PureRust),
                    "pixar-native" | "pixar" | "native" => Some(UsdBackendKind::PixarNative),
                    other => {
                        return Err(format!(
                            "unknown --usd-backend `{other}` (expected auto|pure-rust|pixar-native)"
                        ));
                    }
                };
            }
            "--warm-json" => {
                warm_json_path = Some(PathBuf::from(next_arg(args, &mut i, flag)?));
            }
            "--eval-pair" => {
                let r = PathBuf::from(next_arg(args, &mut i, flag)?);
                let c = PathBuf::from(next_arg(args, &mut i, flag)?);
                eval_pair = Some((r, c));
            }
            "--crop-zoom" => {
                let src = PathBuf::from(next_arg(args, &mut i, flag)?);
                let rect = parse_crop(next_arg(args, &mut i, flag)?)?;
                let sz = next_arg(args, &mut i, flag)?;
                let parts: Vec<&str> = sz.split('x').collect();
                let (tw, th) = if parts.len() == 2 {
                    (
                        parts[0].parse::<u32>().map_err(|e| format!("invalid --crop-zoom W: {e}"))?,
                        parts[1].parse::<u32>().map_err(|e| format!("invalid --crop-zoom H: {e}"))?,
                    )
                } else {
                    let s = sz.parse::<u32>().map_err(|e| format!("invalid --crop-zoom size: {e}"))?;
                    (s, s)
                };
                let dst = PathBuf::from(next_arg(args, &mut i, flag)?);
                crop_zoom = Some((
                    src,
                    mediaio::visual_eval::CropRegion {
                        x: rect.x,
                        y: rect.y,
                        width: rect.width,
                        height: rect.height,
                    },
                    tw,
                    th,
                    dst,
                ));
            }
            "--extract-profile" => {
                let r = PathBuf::from(next_arg(args, &mut i, flag)?);
                let o = PathBuf::from(next_arg(args, &mut i, flag)?);
                extract_profile = Some((r, o));
            }
            "--tonemap" => {
                let v = next_arg(args, &mut i, flag)?;
                config.tonemap = parse_tonemap(v)?;
            }
            "--crop" => {
                let v = next_arg(args, &mut i, flag)?;
                config.crop = Some(parse_crop(v)?);
            }
            "--tile-size" => {
                let v = next_arg(args, &mut i, flag)?;
                config.tile_size = v
                    .parse::<u32>()
                    .map_err(|e| format!("invalid --tile-size: {e}"))?;
            }
            "--threads" => {
                let v = next_arg(args, &mut i, flag)?;
                config.num_threads = v
                    .parse::<usize>()
                    .map_err(|e| format!("invalid --threads: {e}"))?;
            }
            "--seed" => {
                let v = next_arg(args, &mut i, flag)?;
                config.seed = v.parse::<u64>().map_err(|e| format!("invalid --seed: {e}"))?;
            }
            "--max-depth" => {
                let v = next_arg(args, &mut i, flag)?;
                config.max_depth = v
                    .parse::<u32>()
                    .map_err(|e| format!("invalid --max-depth: {e}"))?;
            }
            "--sss-steps" => {
                let v = next_arg(args, &mut i, flag)?;
                config.sss_max_steps = v
                    .parse::<u32>()
                    .map_err(|e| format!("invalid --sss-steps: {e}"))?;
            }
            "--variance-threshold" => {
                let v = next_arg(args, &mut i, flag)?;
                config.variance_threshold = v
                    .parse::<f64>()
                    .map_err(|e| format!("invalid --variance-threshold: {e}"))?;
            }
            other => return Err(format!("unknown argument `{other}`")),
        }
        i += 1;
    }

    if let Some((ref r, ref o)) = extract_profile {
        let profile = extract_reference_silhouette_profile(r, o)
            .map_err(|e| format!("extract-profile failed: {e}"))?;
        println!("extracted silhouette profile -> {}\n{}", o.display(), profile.trim_end());
        return Ok(());
    }

    if let Some((ref src, crop, tw, th, ref dst)) = crop_zoom {
        make_upscaled_crop_png(src, crop, tw, th, dst)
            .map_err(|e| format!("crop-zoom failed: {e}"))?;
        println!("wrote {}x{} crop -> {}", tw, th, dst.display());
        return Ok(());
    }

    if let Some((ref r, ref c)) = eval_pair {
        let m = evaluate_png_pair(r, c, sheet_out_path.as_deref(), &[])
            .map_err(|e| format!("eval-pair failed: {e}"))?;
        println!(
            "visual_eval: psnr={:.2}dB ssim={:.4} ms_ssim={:.4} grad={:.4} de2000_mean={:.2} de2000_p95={:.2} sil_iou={:.4} luma_delta={:.4} wb_delta={:.2}",
            m.psnr_db,
            m.ssim,
            m.ms_ssim,
            m.gradient_similarity,
            m.ciede2000_mean,
            m.ciede2000_p95,
            m.silhouette_iou,
            m.luminance_delta,
            m.white_balance_delta,
        );
        return Ok(());
    }

    if usd_path.is_some() && bundle_path.is_some() {
        return Err("cannot specify both --usd and --bundle".into());
    }

    let rt_mode = usd_path.is_some()
        || glb_path.is_some()
        || turnaround_rt
        || backend_flag.is_some()
        || rt_backend_flag.is_some()
        || cpu_rt_backend_flag.is_some()
        || color_pipeline_flag.is_some()
        || exr_path.is_some()
        || json_report_path.is_some()
        || focal_mm.is_some()
        || fstop.is_some()
        || focus_dist.is_some();

    if rt_mode {
        if export_scene_dir.is_none()
            && out_path.is_none()
            && exr_path.is_none()
            && json_report_path.is_none()
        {
            return Err("missing output target (--out, --exr, or --json-report)".into());
        }
        let dcc_cfg = DccRenderConfig {
            width: width.unwrap_or(1280),
            height: height.unwrap_or(720),
            spp: spp.unwrap_or(16),
            max_bounces,
            seed: config.seed as u32,
            exposure_scale,
            backend: backend_flag.unwrap_or(RenderBackend::Gpu),
            rt_backend: rt_backend_flag.unwrap_or(RayTracingBackend::Auto),
            cpu_rt_backend: cpu_rt_backend_flag.unwrap_or(path_tracer::embree_rt::CpuRtBackend::Auto),
            color_pipeline: color_pipeline_flag.unwrap_or(ColorPipeline::OcioAces2),
            denoise: config.denoise,
            denoiser_mode: denoiser_mode.unwrap_or(if config.denoise {
                DenoiserMode::Auto
            } else {
                DenoiserMode::None
            }),
            focal_mm,
            sensor_width_mm: sensor_mm,
            f_stop: fstop,
            focus_distance_m: focus_dist,
            cam_eye,
            cam_target,
            panel_index: config.panels.first().copied().unwrap_or(0),
            include_hair,
            usd_backend,
            ..DccRenderConfig::default()
        };

        if let Some(ref exp_dir) = export_scene_dir {
            let usd = usd_path.as_ref().ok_or("--export-scene requires --usd <path>")?;
            export_usd_for_mitsuba(usd, exp_dir, &dcc_cfg)
                .map_err(|e| format!("scene export failed: {e}"))?;
            println!("exported scene for Mitsuba to {}", exp_dir.display());
            if out_path.is_none() && exr_path.is_none() && json_report_path.is_none() {
                return Ok(());
            }
        }

        if turnaround_rt {
            let bp = bundle_path.as_ref().ok_or("missing required --bundle <path.bschar>")?;
            let out_png = out_path.as_ref().ok_or("missing required --out <out.png>")?;
            let bundle = CharacterBundle::load(bp)
                .map_err(|e| format!("failed to load {}: {e}", bp.display()))?;
            let sum = render_bundle_turnaround_rt(&bundle, out_png, &dcc_cfg)
                .map_err(|e| format!("turnaround RT render failed: {e}"))?;
            let first = &sum.panel_outputs[0];
            println!(
                "studio-render: turnaround-rt {}x{}@{}spp panels={} backend={} ({}) rt={:?} denoised={} denoiser={} denoise_ms={:.2} rays={} wall_ms={:.2}",
                sum.width,
                sum.height,
                dcc_cfg.spp,
                sum.panels,
                first.backend.as_str(),
                first.adapter_name,
                first.active_rt_backend,
                first.denoised,
                first.denoiser_used,
                sum.denoise_ms,
                sum.total_rays,
                sum.wall_ms,
            );
            if let Some(ref ref_png) = compare_ref_path {
                let metrics = evaluate_png_pair(ref_png, out_png, sheet_out_path.as_deref(), &[])
                    .map_err(|e| format!("visual_eval failed: {e}"))?;
                println!(
                    "visual_eval: psnr={:.2}dB ssim={:.4} ms_ssim={:.4} grad={:.4} de2000_mean={:.2} sil_iou={:.4} luma_delta={:.4} wb_delta={:.2}",
                    metrics.psnr_db,
                    metrics.ssim,
                    metrics.ms_ssim,
                    metrics.gradient_similarity,
                    metrics.ciede2000_mean,
                    metrics.silhouette_iou,
                    metrics.luminance_delta,
                    metrics.white_balance_delta,
                );
            }
            return Ok(());
        }

        let out = if let Some(ref usd) = usd_path {
            if let Some(ref warm_json) = warm_json_path {
                let (mut prepared, _dec) = PreparedRtScene::load_usd_with_backend(
                    usd,
                    &UsdLoadOptions::default(),
                    dcc_cfg.usd_backend,
                )
                .map_err(|e| format!("USD load failed: {e}"))?;
                if let Some(eye) = dcc_cfg.cam_eye {
                    prepared.camera.eye = path_tracer::math::Vec3::new(eye[0], eye[1], eye[2]);
                }
                if let Some(target) = dcc_cfg.cam_target {
                    prepared.camera.look_at =
                        path_tracer::math::Vec3::new(target[0], target[1], target[2]);
                }
                if let Some(fl) = dcc_cfg.focal_mm {
                    prepared.camera.focal_length_mm = fl.max(1.0);
                    prepared.camera.sensor_height_mm = None;
                }
                let job = path_tracer::usd_rt::RtJobParams {
                    width: dcc_cfg.width,
                    height: dcc_cfg.height,
                    spp: dcc_cfg.spp,
                    max_bounces: dcc_cfg.max_bounces,
                    seed: dcc_cfg.seed,
                    exposure_scale: dcc_cfg.exposure_scale,
                    exposure_ev: dcc_cfg.exposure_ev,
                    white_balance_temp_k: dcc_cfg.white_balance_temp_k,
                    white_balance_tint: dcc_cfg.white_balance_tint,
                    backend: dcc_cfg.backend,
                    rt_backend: dcc_cfg.rt_backend,
                    cpu_rt_backend: dcc_cfg.cpu_rt_backend,
                    color_pipeline: dcc_cfg.color_pipeline,
                    denoise: dcc_cfg.denoise,
                    denoiser_mode: dcc_cfg.denoiser_mode,
                    output_aovs: dcc_cfg.output_aovs || dcc_cfg.denoise,
                };
                let mut session = RenderSession::new();
                let cold = session
                    .render(&mut prepared, &job)
                    .map_err(|e| format!("cold render failed: {e}"))?;
                let mut png_encode_ms = 0.0_f64;
                if let Some(ref png) = out_path {
                    let t_png = std::time::Instant::now();
                    path_tracer::color_pipeline::write_srgb_png(
                        png,
                        cold.width,
                        cold.height,
                        4,
                        &cold.display_rgba8,
                    )
                    .map_err(|e| format!("cold PNG write failed: {e}"))?;
                    png_encode_ms = t_png.elapsed().as_secs_f64() * 1000.0;
                }
                if let Some(ref jpath) = json_report_path {
                    let extra = [
                        ("png_encode_ms", format!("{png_encode_ms:.3}")),
                        ("usd_backend", format!("\"{}\"", prepared.usd_backend)),
                        ("prototype_count", format!("{}", prepared.prototype_count)),
                        ("scene_instances", format!("{}", prepared.instance_count)),
                    ];
                    std::fs::write(jpath, cold.to_json_report(&extra))
                        .map_err(|e| format!("cold JSON write failed: {e}"))?;
                }
                prepared.usd_load_ms = 0.0;
                prepared.scene_prep_ms = 0.0;
                let warm = session
                    .render(&mut prepared, &job)
                    .map_err(|e| format!("warm render failed: {e}"))?;
                let mut warm_png_encode_ms = 0.0_f64;
                if out_path.is_some() {
                    let t_png = std::time::Instant::now();
                    let img = mediaio::image::Image::new(
                        warm.width,
                        warm.height,
                        4,
                        mediaio::image::SampleFormat::U8,
                        mediaio::image::ColorTag::Srgb,
                        warm.display_rgba8.clone(),
                    )
                    .map_err(|e| format!("warm PNG image validation failed: {e}"))?;
                    let _ = mediaio::png::encode_png(&img)
                        .map_err(|e| format!("warm PNG encode failed: {e}"))?;
                    warm_png_encode_ms = t_png.elapsed().as_secs_f64() * 1000.0;
                }
                let extra = [
                    ("png_encode_ms", format!("{warm_png_encode_ms:.3}")),
                    ("usd_backend", format!("\"{}\"", prepared.usd_backend)),
                    ("prototype_count", format!("{}", prepared.prototype_count)),
                    ("scene_instances", format!("{}", prepared.instance_count)),
                ];
                std::fs::write(warm_json, warm.to_json_report(&extra))
                    .map_err(|e| format!("warm JSON write failed: {e}"))?;
                cold
            } else {
                render_usd_to_outputs(
                    usd,
                    out_path.as_deref(),
                    exr_path.as_deref(),
                    json_report_path.as_deref(),
                    &dcc_cfg,
                )
                .map_err(|e| format!("USD render failed: {e}"))?
            }
        } else if let Some(ref glb) = glb_path {
            render_glb_to_outputs(
                glb,
                tex_dir_path.as_deref(),
                glb_framing,
                out_path.as_deref(),
                exr_path.as_deref(),
                json_report_path.as_deref(),
                &dcc_cfg,
            )
            .map_err(|e| format!("GLB/VRM render failed: {e}"))?
        } else if let Some(ref bp) = bundle_path {
            let bundle = CharacterBundle::load(bp)
                .map_err(|e| format!("failed to load {}: {e}", bp.display()))?;
            render_bundle_rt_to_outputs(
                &bundle,
                &bp.display().to_string(),
                out_path.as_deref(),
                exr_path.as_deref(),
                json_report_path.as_deref(),
                &dcc_cfg,
            )
            .map_err(|e| format!("bundle RT render failed: {e}"))?
        } else {
            return Err("missing required --usd <path> or --bundle <path.bschar>".into());
        };

        println!(
            "studio-render: {}x{}@{}spp backend={} ({}) rt={:?} color={} denoised={} denoiser={} denoise_ms={:.2} bvh_ms={:.2} blas_ms={:.2} tlas_ms={:.2} tris={} rays={} wall_ms={:.2} mrays/s={:.2} rss_mib={:.2} sha256={}",
            out.width,
            out.height,
            out.spp,
            out.backend.as_str(),
            out.adapter_name,
            out.active_rt_backend,
            out.color_pipeline.as_str(),
            out.denoised,
            out.denoiser_used,
            out.denoise_ms,
            out.accel_stats.bvh_build_ms,
            out.accel_stats.blas_build_ms,
            out.accel_stats.tlas_build_ms,
            out.triangle_count,
            out.total_rays,
            out.wall_ms,
            out.mrays_per_sec,
            out.peak_rss_mib,
            out.output_sha256,
        );
        if let (Some(ref_png), Some(cand_png)) = (compare_ref_path.as_ref(), out_path.as_ref()) {
            let metrics = evaluate_png_pair(ref_png, cand_png, sheet_out_path.as_deref(), &[])
                .map_err(|e| format!("visual_eval failed: {e}"))?;
            println!(
                "visual_eval: psnr={:.2}dB ssim={:.4} ms_ssim={:.4} grad={:.4} de2000_mean={:.2} sil_iou={:.4} luma_delta={:.4} wb_delta={:.2}",
                metrics.psnr_db,
                metrics.ssim,
                metrics.ms_ssim,
                metrics.gradient_similarity,
                metrics.ciede2000_mean,
                metrics.silhouette_iou,
                metrics.luminance_delta,
                metrics.white_balance_delta,
            );
        }
        return Ok(());
    }

    let bundle_path = bundle_path.ok_or("missing required --bundle <path.bschar> or --usd <path>")?;
    let out_path = out_path.ok_or("missing required --out <out.png>")?;
    config.width = width.ok_or("missing required --width <W>")?;
    config.height = height.ok_or("missing required --height <H>")?;
    config.spp = spp.ok_or("missing required --spp <S>")?;
    config.min_spp = config.spp.clamp(1, 8);

    let bundle = CharacterBundle::load(&bundle_path)
        .map_err(|e| format!("failed to load {}: {e}", bundle_path.display()))?;
    let stats = render_turnaround_to_png(&bundle, &out_path, &config)
        .map_err(|e| format!("render failed: {e}"))?;

    println!(
        "studio-render: wrote {}x{} RGB8 PNG to {} (panels={}, tiles_rendered={}, tiles_resumed={}, peak_bvh_mb={:.2})",
        stats.out_width,
        stats.out_height,
        out_path.display(),
        stats.panels_rendered,
        stats.tiles_rendered,
        stats.tiles_skipped_resume,
        (stats.peak_panel_bvh_bytes as f64) / (1024.0 * 1024.0)
    );
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    if let Err(err) = run(&args) {
        eprintln!("error: {err}");
        print_usage();
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
