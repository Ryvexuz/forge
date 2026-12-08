use std::path::PathBuf;
use std::process::ExitCode;

use path_tracer::studio::ToneMapOp;
use scene::character::CharacterBundle;
use studio_render::{CropRect, StudioRenderConfig, render_turnaround_to_png};

fn print_usage() {
    eprintln!(
        "Usage: studio-render --bundle <path.bschar> --out <out.png> --width <W> --height <H> --spp <S>\n\
         Options:\n\
         \x20 --panels 0,1,2,3                 Comma-separated panel indices (default: all)\n\
         \x20 --tile-dir <dir>                 Resumable panel tile cache directory\n\
         \x20 --resume                         Skip tiles already marked done in --tile-dir\n\
         \x20 --denoise                        Enable 16 px halo + 3-pass a-trous denoiser\n\
         \x20 --no-denoise                     Disable denoiser\n\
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
    let mut out_path: Option<PathBuf> = None;
    let mut width: Option<u32> = None;
    let mut height: Option<u32> = None;
    let mut spp: Option<u32> = None;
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
            "--out" => {
                out_path = Some(PathBuf::from(next_arg(args, &mut i, flag)?));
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
            }
            "--no-denoise" => {
                config.denoise = false;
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

    let bundle_path = bundle_path.ok_or("missing required --bundle <path.bschar>")?;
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
