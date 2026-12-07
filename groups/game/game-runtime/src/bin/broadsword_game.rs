//! Standalone playable desktop game binary `broadsword-game` (`game-runtime`).

use std::process::ExitCode;

use game_runtime::play::{run_game_smoke_session, run_interactive};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        if let Err(err) = run_interactive() {
            eprintln!("broadsword_game: error: {err}");
            return ExitCode::from(1);
        }
        return ExitCode::SUCCESS;
    }

    let mut smoke_frames: Option<usize> = None;
    let mut corrupt_sim = false;
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--smoke-frames" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprintln!("broadsword_game: error: --smoke-frames requires a frame count");
                    return ExitCode::from(1);
                };
                match val.parse::<usize>() {
                    Ok(n) if n > 0 => smoke_frames = Some(n),
                    _ => {
                        eprintln!("broadsword_game: error: invalid --smoke-frames value '{val}'");
                        return ExitCode::from(1);
                    }
                }
            }
            "--corrupt-sim" => {
                corrupt_sim = true;
            }
            "--help" | "-h" => {
                println!(
                    "Usage: broadsword-game [--smoke-frames <n>] [--corrupt-sim]\n  Default (no args): opens interactive 1280x720 desktop game window."
                );
                return ExitCode::SUCCESS;
            }
            other => {
                eprintln!("broadsword_game: error: unknown argument '{other}'");
                return ExitCode::from(1);
            }
        }
        i += 1;
    }

    if corrupt_sim {
        let frames = smoke_frames.unwrap_or(30);
        match run_game_smoke_session(frames, true) {
            Ok(_) => {
                eprintln!("broadsword_game: error: corrupt simulation did not fail closed");
                return ExitCode::from(1);
            }
            Err(err) => {
                eprintln!("broadsword_game: fail-closed: {err}");
                return ExitCode::from(1);
            }
        }
    }

    if let Some(frames) = smoke_frames {
        match run_game_smoke_session(frames, false) {
            Ok(rep) => {
                println!(
                    "broadsword_game: ok frames={} score={}/{} dist_moved={:.2} adaptive_tris={} drones_moved={} window={}",
                    rep.frames,
                    rep.score,
                    rep.total_crystals,
                    rep.dist_moved,
                    rep.adaptive_tris,
                    rep.drones_moved,
                    rep.window_backend
                );
                return ExitCode::SUCCESS;
            }
            Err(err) => {
                eprintln!("broadsword_game: error: {err}");
                return ExitCode::from(1);
            }
        }
    }

    ExitCode::SUCCESS
}
