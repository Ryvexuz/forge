//! Standalone playable desktop game binary `broadsword-game` (`game-runtime`).

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use game_runtime::manifest::{run_manifest_interactive, run_manifest_smoke_session};
use game_runtime::play::gpu::RendererChoice;
use game_runtime::play::{
    run_game_smoke_campaign, run_game_smoke_session_with_level, run_interactive_campaign,
    run_interactive_with_level_path,
};
use game_runtime::world::{self, Source};
use live_link::level::PlayableLevel;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut smoke_frames: Option<usize> = None;
    let mut level_path: Option<PathBuf> = None;
    let mut manifest_path: Option<PathBuf> = None;
    let mut campaign = false;
    let mut play = false;
    let mut corrupt_sim = false;
    let mut renderer = RendererChoice::Auto;
    let mut export: Option<PathBuf> = None;
    let mut slot: Option<String> = None;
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
            "--manifest" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprintln!("broadsword_game: error: --manifest requires an export_manifest.json path");
                    return ExitCode::from(1);
                };
                manifest_path = Some(PathBuf::from(val));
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
            "--renderer" => {
                i += 1;
                let parsed = args.get(i).ok_or("--renderer requires auto, gpu or cpu".to_string());
                match parsed.and_then(|val| val.parse()) {
                    Ok(choice) => renderer = choice,
                    Err(err) => {
                        eprintln!("broadsword_game: error: {err}");
                        return ExitCode::from(1);
                    }
                }
            }
            "--export" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprintln!("broadsword_game: error: --export requires a new folder");
                    return ExitCode::from(1);
                };
                export = Some(PathBuf::from(val));
            }
            "--slot" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprintln!("broadsword_game: error: --slot requires a name");
                    return ExitCode::from(1);
                };
                slot = Some(val.clone());
            }
            "--campaign" => {
                campaign = true;
            }
            "--play" => {
                play = true;
            }
            "--corrupt-sim" => {
                corrupt_sim = true;
            }
            "--help" | "-h" => {
                println!(
                    "Usage: broadsword-game [--campaign] [--level <path.bslevel>] [--manifest <export_manifest.json> [--play]] [--smoke-frames <n>] [--corrupt-sim] [--renderer auto|gpu|cpu]\n       broadsword-game --level <version 2 .bslevel> [--smoke-frames <n> | --slot <name> | --export <new folder>]\n  Default (no args): opens interactive 3-stage 1280x720 desktop campaign.\n  --manifest checks an exported game and steps it for a few frames. Add --play to open it in a window. --smoke-frames always runs the check.\n  --renderer picks who draws the window: auto uses the GPU and falls back to the CPU, gpu fails without one.\n  --slot names the saved game that a version 2 level continues, `main` by default.\n  --export writes the game around a version 2 level to a folder that runs anywhere."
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

    if play && manifest_path.is_none() {
        eprintln!("broadsword_game: error: --play requires --manifest");
        return ExitCode::from(1);
    }
    let source = match (&manifest_path, &level_path) {
        (Some(path), _) if world::is_package(path) => Some(Source::Package(path)),
        (None, Some(path)) if world::is_level(path) => Some(Source::Level(path)),
        _ => None,
    };
    if let Some(source) = source {
        let old = campaign || corrupt_sim || renderer == RendererChoice::Cpu;
        let result = if old {
            Err("--campaign, --corrupt-sim and --renderer cpu do not go with version 2 levels".to_owned())
        } else {
            // Like for older packages, a manifest without --play is only checked.
            let checked = smoke_frames.or((manifest_path.is_some() && !play).then_some(8));
            run_world(source, checked, slot.as_deref(), export.as_deref())
        };
        return match result {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("broadsword_game: error: {err}");
                ExitCode::from(1)
            }
        };
    }
    if export.is_some() || slot.is_some() {
        eprintln!("broadsword_game: error: --export and --slot need a version 2 level");
        return ExitCode::from(1);
    }
    let checks_only = smoke_frames.is_some() || corrupt_sim || (manifest_path.is_some() && !play);
    if renderer == RendererChoice::Gpu && checks_only {
        eprintln!(
            "broadsword_game: error: --renderer gpu draws a window. Smoke and manifest checks run on the CPU renderer"
        );
        return ExitCode::from(1);
    }
    if let Some(ref m_path) = manifest_path {
        if play && smoke_frames.is_none() {
            return match run_manifest_interactive(m_path, renderer) {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => {
                    eprintln!("broadsword_game: cannot play {}: {err}", m_path.display());
                    ExitCode::from(1)
                }
            };
        }
        let frames = smoke_frames.unwrap_or(8);
        match run_manifest_smoke_session(m_path, frames) {
            Ok(rep) => {
                println!(
                    "broadsword_game: ok manifest_verified=true level={} entities={} entity_names=[{}] glb_name={} glb_verts={} glb_tris={} glb_sha256={} png={}x{} png_sha256={} wav={}Hz/{}ch/{}frames wav_sha256={} frames={} score={}/{} dist_moved={:.2} drones_moved={} distinct_hashes={} adaptive_tris={} window={}",
                    rep.level_name,
                    rep.entity_count,
                    rep.entity_names.join(","),
                    rep.glb_name,
                    rep.glb_verts,
                    rep.glb_tris,
                    rep.glb_sha256,
                    rep.png_width,
                    rep.png_height,
                    rep.png_sha256,
                    rep.wav_sample_rate,
                    rep.wav_channels,
                    rep.wav_frames,
                    rep.wav_sha256,
                    rep.frames,
                    rep.score,
                    rep.total_crystals,
                    rep.dist_moved,
                    rep.drones_moved,
                    rep.distinct_hashes,
                    rep.adaptive_tris,
                    rep.window_backend
                );
                return ExitCode::SUCCESS;
            }
            Err(err) => {
                eprintln!("broadsword_game: manifest verification/smoke failed: {err}");
                return ExitCode::from(1);
            }
        }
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
        Some(p) => run_interactive_with_level_path(p, renderer),
        None => run_interactive_campaign(renderer),
    };
    if let Err(err) = launch_res {
        eprintln!("broadsword_game: error: {err}");
        return ExitCode::from(1);
    }

    ExitCode::SUCCESS
}

/// Checks, exports or plays a version 2 level.
fn run_world(
    source: Source<'_>,
    smoke_frames: Option<usize>,
    slot: Option<&str>,
    export: Option<&Path>,
) -> Result<(), String> {
    match (smoke_frames, export, source) {
        (None, Some(target), Source::Level(level)) => {
            let project = world::Project::open(level)?;
            let player = world::Player::current()?;
            let package = world::export(&project, target, &project.name(), &player)?;
            println!(
                "broadsword_game: ok exported={} files={}",
                target.display(),
                package.paths().count()
            );
            Ok(())
        }
        (None, None, _) => world::play(source, slot.unwrap_or("main")),
        (Some(frames), None, _) => {
            println!("broadsword_game: ok {}", world::smoke(source, frames)?);
            Ok(())
        }
        (_, Some(_), _) => Err("--export needs a version 2 --level and nothing else".to_owned()),
    }
}
