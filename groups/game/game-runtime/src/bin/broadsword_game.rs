//! Standalone playable desktop game binary `broadsword-game` (`game-runtime`).

use std::path::PathBuf;
use std::process::ExitCode;

use game_runtime::play::{
    run_game_smoke_campaign, run_game_smoke_session_with_level, run_interactive_campaign,
    run_interactive_with_level_path,
};
use live_link::level::PlayableLevel;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        if let Err(err) = run_interactive_campaign() {
            eprintln!("broadsword_game: error: {err}");
            return ExitCode::from(1);
        }
        return ExitCode::SUCCESS;
    }

    let mut smoke_frames: Option<usize> = None;
    let mut level_path: Option<PathBuf> = None;
    let mut campaign = false;
    let mut corrupt_sim = false;
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--level" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprintln!("broadsword_game: error: --level requires a .bslevel path");
                    return ExitCode::from(1);
                };
                level_path = Some(PathBuf::from(val));
            }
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
            "--campaign" => {
                campaign = true;
            }
            "--corrupt-sim" => {
                corrupt_sim = true;
            }
            "--help" | "-h" => {
                println!(
                    "Usage: broadsword-game [--campaign] [--level <path.bslevel>] [--smoke-frames <n>] [--corrupt-sim]\n  Default (no args): opens interactive 3-stage 1280x720 desktop campaign."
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

    let loaded_level = match level_path {
        Some(ref p) => match PlayableLevel::load_from_path(p) {
            Ok(lvl) => Some(lvl),
            Err(err) => {
                eprintln!("broadsword_game: failed to load level {}: {err}", p.display());
                return ExitCode::from(1);
            }
        },
        None => None,
    };

    if corrupt_sim {
        let frames = smoke_frames.unwrap_or(30);
        let res = if campaign {
            run_game_smoke_campaign(frames, true)
        } else {
            run_game_smoke_session_with_level(frames, true, loaded_level.as_ref())
        };
        match res {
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
        let res = if campaign && loaded_level.is_none() {
            run_game_smoke_campaign(frames, false)
        } else {
            run_game_smoke_session_with_level(frames, false, loaded_level.as_ref())
        };
        match res {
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

    let launch_res = match level_path.as_deref() {
        Some(p) => run_interactive_with_level_path(p),
        None => run_interactive_campaign(),
    };
    if let Err(err) = launch_res {
        eprintln!("broadsword_game: error: {err}");
        return ExitCode::from(1);
    }

    ExitCode::SUCCESS
}
