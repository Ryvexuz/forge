//! Standalone playable desktop game binary `broadsword-game` (`game-runtime`).

use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use game_runtime::manifest::{run_manifest_interactive, run_manifest_smoke_session};
use game_runtime::play::gpu::RendererChoice;
use game_runtime::play::{
    run_game_smoke_campaign, run_game_smoke_session_with_level, run_interactive_campaign,
    run_interactive_with_level_path,
};
use game_runtime::world::{self, Company, Conditions, GpuTime, Looks, Online, Source, smoothing};
use gpu::scene::Quality;
use live_link::level::PlayableLevel;

profiler::follow_memory!();

fn main() -> ExitCode {
    foundation::heap::give_back_large_blocks();
    threads::for_frames();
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
    let mut rehearsal: Option<PathBuf> = None;
    let mut translate = Translate::default();
    let mut looks = Looks::default();
    let mut refresh = false;
    let mut online = OnlineArgs::default();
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
                    eprintln!(
                        "broadsword_game: error: --manifest requires an export_manifest.json path"
                    );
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
                let parsed = args
                    .get(i)
                    .ok_or("--renderer requires auto, gpu or cpu".to_string());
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
            "--rehearse" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprintln!("broadsword_game: error: --rehearse requires a file of instructions");
                    return ExitCode::from(1);
                };
                rehearsal = Some(PathBuf::from(val));
            }
            "--stats" => looks.stats = true,
            "--check-words" => translate.check = true,
            name @ ("--language" | "--export-words" | "--import-words") => {
                i += 1;
                if let Err(err) = translate.take(name, args.get(i)) {
                    eprintln!("broadsword_game: error: {err}");
                    return ExitCode::from(1);
                }
            }
            name @ ("--quality" | "--smoothing" | "--motion-blur" | "--focus-blur"
            | "--gpu-time") => {
                i += 1;
                if let Err(err) = look(&mut looks, name, args.get(i)) {
                    eprintln!("broadsword_game: error: {err}");
                    return ExitCode::from(1);
                }
            }
            "--refresh" => refresh = true,
            "--host" => online.host = true,
            "--server" => online.server = true,
            name @ ("--join" | "--listen" | "--name" | "--net-sim") => {
                i += 1;
                if let Err(err) = online.take(name, args.get(i)) {
                    eprintln!("broadsword_game: error: {err}");
                    return ExitCode::from(1);
                }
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
                    "Usage: broadsword-game [--campaign] [--level <path.bslevel>] [--manifest <export_manifest.json> [--play]] [--smoke-frames <n>] [--corrupt-sim] [--renderer auto|gpu|cpu]\n       broadsword-game --level <version 2 .bslevel> [--stats] [--quality low|medium|high|best] [--smoothing temporal|samples] [--motion-blur on|off] [--focus-blur on|off] [--gpu-time <ms>|unlimited] [--smoke-frames <n> | --slot <name> | --refresh | --export <new folder> | --rehearse <file>] [--language <code>]\n       broadsword-game --level <version 2 .bslevel> --check-words | --export-words <de.po or all.csv> | --import-words <de.po or all.csv>\n       broadsword-game --level <version 2 .bslevel> [--host | --server | --join <address>] [--listen <address:port>] [--name <name>] [--net-sim delay=100,jitter=20,loss=5]\n  Default (no args): opens interactive 3-stage 1280x720 desktop campaign.\n  --manifest checks an exported game and steps it for a few frames. Add --play to open it in a window. --smoke-frames always runs the check.\n  --renderer picks who draws the window: auto uses the GPU and falls back to the CPU, gpu fails without one.\n  --slot names the saved game that a version 2 level continues, `main` by default.\n  --stats shows in a corner of the window what the game costs: pictures a second, the GPU, the parts of a step and the most expensive scripts.\n  --quality is how much work a picture is, high by default. --gpu-time is how many milliseconds the GPU may take for one, 8 by default, before it is drawn with fewer pixels. Menus of the game can change both. --motion-blur off and --focus-blur off keep sharp what a level would blur.\n  --refresh writes the size and hash of every file into the levels, after files were changed outside of the editor. An asset line without them gets them.\n  --export writes the game around a version 2 level to a folder that runs anywhere, with its pictures compressed for graphics cards, which can take minutes the first time.\n  --rehearse plays a version 2 level by the instructions of a file, without a window, checks what they expect and writes the pictures they ask for.\n  --language plays in a language of the game, such as de, without changing what the player has chosen. --check-words lists missing, outdated, unused and wrong texts, and fails if some would be shown wrong. --export-words writes a file for translators, .po for the language that gives it its name or .csv for all, and --import-words takes it in again.\n  --host plays and lets others join, --server only lets others join and opens no window. Both print the address for --join, which includes the key of the server, and listen at 0.0.0.0:7777 unless --listen says otherwise. With --smoke-frames, --host and --join play that many frames in real time without a window.\n  --name is what others see. --net-sim makes the line worse, in milliseconds and percent, to try a game under bad conditions."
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
        let refreshed = match source {
            Source::Level(level) if refresh => world::refresh(level, true).map(Some),
            _ if refresh => Err("--refresh needs a version 2 --level".to_owned()),
            _ => Ok(None),
        };
        let result = if let Err(error) = refreshed {
            Err(error)
        } else if let Ok(Some(levels)) = refreshed {
            for (level, files) in &levels {
                println!("{level}: {}", files.join(", "));
            }
            println!("broadsword_game: ok refreshed={}", levels.len());
            Ok(())
        } else if old {
            Err(
                "--campaign, --corrupt-sim and --renderer cpu do not go with version 2 levels"
                    .to_owned(),
            )
        } else if translate.works() {
            let alone = rehearsal.is_none() && smoke_frames.is_none() && export.is_none();
            match source {
                Source::Level(level) if alone && online == OnlineArgs::default() => {
                    translate.run(level)
                }
                _ => Err("--check-words, --export-words and --import-words need a version 2 --level and nothing else".to_owned()),
            }
        } else if let Some(instructions) = &rehearsal {
            if smoke_frames.is_some()
                || export.is_some()
                || online != OnlineArgs::default()
                || translate != Translate::default()
            {
                Err("--rehearse goes with --level or --manifest and nothing else".to_owned())
            } else {
                world::rehearse(source, instructions)
                    .map(|done| println!("broadsword_game: ok {done}"))
            }
        } else {
            // Like for older packages, a manifest without --play is only checked.
            let packed = manifest_path.is_some() && !play && online == OnlineArgs::default();
            let checked = smoke_frames.or(packed.then_some(8));
            let what = Task {
                smoke_frames: checked,
                slot: slot.as_deref(),
                export: export.as_deref(),
                looks,
                language: translate.language.as_deref(),
            };
            run_world(source, &what, &online)
        };
        return match result {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("broadsword_game: error: {err}");
                if let Source::Level(level) = source
                    && !refresh
                    && world::refresh(level, false).is_ok_and(|levels| !levels.is_empty())
                {
                    eprintln!(
                        "Files have changed since the levels were written. Run the same --level with --refresh, or open the level in the editor."
                    );
                }
                ExitCode::from(1)
            }
        };
    }
    if refresh {
        eprintln!("broadsword_game: error: --refresh needs a version 2 --level");
        return ExitCode::from(1);
    }
    if export.is_some()
        || slot.is_some()
        || looks != Looks::default()
        || rehearsal.is_some()
        || online != OnlineArgs::default()
        || translate != Translate::default()
    {
        eprintln!(
            "broadsword_game: error: --export, --slot, --stats, --quality, --smoothing, --motion-blur, --focus-blur, --gpu-time, --rehearse, --language, what is for texts and playing together need a version 2 level"
        );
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
                eprintln!(
                    "broadsword_game: failed to load level {}: {err}",
                    p.display()
                );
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

/// Who takes part, as the command line says it.
#[derive(Debug, Default, PartialEq)]
struct OnlineArgs {
    host: bool,
    server: bool,
    join: Option<String>,
    listen: Option<SocketAddr>,
    name: Option<String>,
    conditions: Option<Conditions>,
}

impl OnlineArgs {
    fn take(&mut self, option: &str, value: Option<&String>) -> Result<(), String> {
        let value = value.ok_or_else(|| format!("{option} requires a value"))?;
        let wrong = |e: &dyn std::fmt::Display| format!("{option} {value}: {e}");
        match option {
            "--join" => self.join = Some(value.clone()),
            "--listen" => self.listen = Some(value.parse().map_err(|e| wrong(&e))?),
            "--name" => self.name = Some(value.clone()),
            _ => self.conditions = Some(value.parse().map_err(|e| wrong(&e))?),
        }
        Ok(())
    }

    fn address(&self) -> SocketAddr {
        let usual = (Ipv4Addr::UNSPECIFIED, world::USUAL_PORT).into();
        self.listen.unwrap_or(usual)
    }

    fn online(&self) -> Result<Online, String> {
        let company = match (self.host, self.server, &self.join) {
            (false, false, None) => Company::Alone,
            (true, false, None) | (false, true, None) => Company::Host(self.address()),
            (false, false, Some(address)) => Company::Join(address.clone()),
            _ => return Err("only one of --host, --server and --join is possible".to_owned()),
        };
        if self.listen.is_some() && !matches!(company, Company::Host(_)) {
            return Err("--listen goes with --host or --server".to_owned());
        }
        if company == Company::Alone && *self != Self::default() {
            return Err("--name and --net-sim go with --host, --server or --join".to_owned());
        }
        Ok(Online {
            company,
            name: self.name.clone(),
            conditions: self.conditions,
        })
    }
}

/// What to do with a version 2 level.
struct Task<'a> {
    smoke_frames: Option<usize>,
    slot: Option<&'a str>,
    export: Option<&'a Path>,
    looks: Looks,
    language: Option<&'a str>,
}

/// What to do about the languages of a game.
#[derive(Default, PartialEq)]
struct Translate {
    language: Option<String>,
    check: bool,
    export: Option<PathBuf>,
    import: Option<PathBuf>,
}

impl Translate {
    fn take(&mut self, name: &str, value: Option<&String>) -> Result<(), String> {
        let value = value.ok_or_else(|| format!("{name} requires a value"))?;
        match name {
            "--language" => self.language = Some(value.clone()),
            "--export-words" => self.export = Some(PathBuf::from(value)),
            _ => self.import = Some(PathBuf::from(value)),
        }
        Ok(())
    }

    /// Whether it is about the texts themselves and not about playing.
    fn works(&self) -> bool {
        self.check || self.export.is_some() || self.import.is_some()
    }

    fn run(&self, level: &Path) -> Result<(), String> {
        let open = || world::Project::open(level);
        if let Some(file) = &self.import {
            let mut refused = 0;
            for (language, received) in world::import_and_save(&open()?, file)? {
                println!(
                    "{language}: {} changed, {} as before, {} without a translation",
                    received.changed, received.same, received.empty
                );
                for problem in &received.problems {
                    eprintln!("{language}: {problem}");
                }
                refused += received.problems.len();
            }
            if refused > 0 {
                return Err(format!("{refused} texts were not taken"));
            }
        }
        if let Some(file) = &self.export {
            let project = open()?;
            world::export_words(&project.languages.book, &project.name(), file)?;
            println!("broadsword_game: ok written={}", file.display());
        }
        if self.check {
            let (report, bad) = world::words_report(&open()?)?;
            print!("{report}");
            if bad > 0 {
                return Err(format!("{bad} texts would be shown wrong"));
            }
        }
        Ok(())
    }
}

fn look(looks: &mut Looks, name: &str, value: Option<&String>) -> Result<(), String> {
    let value = value.ok_or_else(|| format!("{name} requires a value"))?;
    if name == "--quality" {
        let quality = Quality::named(value);
        looks.quality = Some(quality.ok_or_else(|| {
            let known = Quality::LEVELS.map(|(name, _)| name).join(", ");
            format!("--quality requires one of {known}")
        })?);
    } else if name == "--smoothing" {
        looks.smoothing = Some(smoothing(value).map_err(|e| format!("--smoothing: {e}"))?);
    } else if let "--motion-blur" | "--focus-blur" = name {
        let on = match value.as_str() {
            "on" => true,
            "off" => false,
            _ => return Err(format!("{name} requires on or off")),
        };
        match name {
            "--motion-blur" => looks.blurs.motion = Some(on),
            _ => looks.blurs.focus = Some(on),
        }
    } else {
        let time: GpuTime = value.parse().map_err(|e| format!("--gpu-time: {e}"))?;
        looks.gpu_ms = Some(time.0);
    }
    Ok(())
}

/// Checks, exports or plays a version 2 level.
fn run_world(source: Source<'_>, task: &Task<'_>, together: &OnlineArgs) -> Result<(), String> {
    let &Task {
        smoke_frames,
        slot,
        export,
        looks,
        language,
    } = task;
    if language.is_some() && (smoke_frames.is_some() || export.is_some() || together.server) {
        return Err("--language is for playing in a window".into());
    }
    let online = together.online()?;
    if online.company != Company::Alone && export.is_some() {
        return Err("--export does not go with --host, --server or --join".into());
    }
    if together.server && smoke_frames.is_some() {
        return Err("--server has no window anyway and runs until it is stopped".into());
    }
    match (smoke_frames, export, source) {
        (None, Some(target), Source::Level(level)) => {
            let project = world::Project::open(level)?;
            let player = world::Player::current()?;
            let package = world::export(&project, target, &project.name(), &player)?;
            if let Some(why) = &package.lacks_pictures {
                eprintln!("broadsword_game: warning: no compressed pictures come along: {why}");
            }
            println!(
                "broadsword_game: ok exported={} files={}",
                target.display(),
                package.paths().count()
            );
            Ok(())
        }
        (None, None, _) if together.server => world::serve(source, slot.unwrap_or("main"), &online),
        (None, None, _) => world::play(source, slot.unwrap_or("main"), &online, &looks, language),
        (Some(frames), None, _) => {
            let report = match online.company {
                Company::Alone => world::smoke(source, frames)?,
                _ => world::attend(source, frames, &online)?,
            };
            println!("broadsword_game: ok {report}");
            Ok(())
        }
        (_, Some(_), _) => Err("--export needs a version 2 --level and nothing else".to_owned()),
    }
}
