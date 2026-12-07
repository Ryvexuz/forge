//! CLI entrypoint for `broadsword-studio` interactive desktop application.

use desktop_studio::{run_interactive, run_smoke_session};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        if let Err(err) = run_interactive() {
            eprintln!("broadsword_studio: error: {err}");
            std::process::exit(1);
        }
        return;
    }

    let mut smoke_frames: Option<usize> = None;
    let mut corrupt = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--smoke-frames" => {
                i += 1;
                let Some(raw) = args.get(i) else {
                    eprintln!("broadsword_studio: --smoke-frames requires a positive integer");
                    std::process::exit(1);
                };
                match raw.parse::<usize>() {
                    Ok(n) if n > 0 => smoke_frames = Some(n),
                    _ => {
                        eprintln!("broadsword_studio: invalid frame count '{raw}'");
                        std::process::exit(1);
                    }
                }
            }
            "--corrupt-studio" => {
                corrupt = true;
            }
            "--help" | "-h" => {
                println!(
                    "Usage: broadsword-studio [--smoke-frames <n>] [--corrupt-studio]"
                );
                return;
            }
            other => {
                eprintln!("broadsword_studio: unknown argument '{other}'");
                std::process::exit(1);
            }
        }
        i += 1;
    }

    let frames = smoke_frames.unwrap_or(9);
    match run_smoke_session(frames, corrupt) {
        Ok(report) => {
            println!(
                "broadsword_studio: ok frames={} studios={} distinct_hashes={} core_copies={} adaptive_tris={} far_voxels={} sculpt_refits={} gpu={} window=win32",
                report.frames,
                report.studios_visited,
                report.distinct_hashes,
                report.core_copies,
                report.adaptive_source_tris,
                report.max_far_voxels,
                report.sculpt_refits,
                report.gpu_active
            );
        }
        Err(err) => {
            eprintln!("broadsword_studio: failed: {err}");
            std::process::exit(1);
        }
    }
}
