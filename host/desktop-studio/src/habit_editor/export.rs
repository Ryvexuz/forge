//! Portable Habit builds use the installed player beside Studio. Never launch
//! an executable selected by the level, project directory or search path.
use super::*;
use crate::background_actions::{FileRevision, StagingPlan, output_revision};
use mediaio::{audio::AudioSampleFormat, ffmpeg_native::FfmpegNative, limits::DecodeLimits};
use std::process::Command;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub(super) fn soundtrack(dir: &Path) -> Result<Vec<[i16; 2]>, String> {
    let path = dir.join("master.wav");
    const MAX: usize = 48_000 * 60 * 4 + 65_536;
    if !path
        .symlink_metadata()
        .is_ok_and(|m| m.is_file() && m.len() <= MAX as u64)
    {
        return Err("Add a stereo master.wav (up to 60 seconds) to the project folder".into());
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .map_err(err)?
        .take(MAX as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(err)?;
    let audio = mediaio::wav::decode_wav(
        &bytes,
        &DecodeLimits {
            max_bytes: MAX,
            max_frames: 48_000 * 60,
            max_channels: 2,
            max_sample_rate: 48_000,
            ..DecodeLimits::standard_4k()
        },
    )
    .map_err(|e| format!("Invalid master.wav: {e:?}"))?;
    if bytes.len() > MAX
        || audio.channels != 2
        || audio.format != AudioSampleFormat::I16
        || !matches!(audio.sample_rate, 44_100 | 48_000)
        || audio.frame_count() == 0
        || audio.frame_count() > audio.sample_rate as usize * 60
    {
        return Err("Use 44.1 or 48 kHz stereo PCM16, up to 60 seconds".into());
    }
    let frames: Vec<_> = audio
        .data
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| {
            [
                i16::from_le_bytes([p[0], p[1]]),
                i16::from_le_bytes([p[2], p[3]]),
            ]
        })
        .collect();
    if audio.sample_rate == 44_100 {
        return Ok(frames);
    }
    FfmpegNative::global()
        .and_then(|api| api.stereo_48k_to_44100(&frames))
        .map_err(err)
}

struct TrailInputs<'a> {
    level: HabitProject,
    kit: Kit,
    music: Vec<[i16; 2]>,
    run: &'a str,
}

impl TrailInputs<'_> {
    fn write(&self, dest: &Path) -> Result<(), String> {
        self.level
            .write_portable_source(&self.kit.doc, &self.music, self.run, dest)
    }
}

const REOPEN: &str = "Saved trail changed. Open Last before exporting";

impl DesktopStudioApp {
    /// Write just the checked, portable inputs for offline packing by habit-player.
    pub fn stage_trail_game(&self, dest: &Path) -> Result<(), String> {
        if !self.showing_habit() {
            return Err("Open Level Editor first".into());
        }
        crate::audio_mix::local(dest)?;
        self.trail_inputs()?.write(dest)
    }

    fn trail_inputs(&self) -> Result<TrailInputs<'_>, String> {
        let e = self.habit.as_ref().ok_or("Open Level Editor first")?;
        if e.playing.is_some() || e.dirty() {
            return Err("Stop Play and Save Copy before exporting".into());
        }
        let root = e
            .folder
            .as_deref()
            .ok_or("Start Studio with --trails for a persistent export")?;
        let run = e
            .saved_run
            .as_deref()
            .ok_or("Finish the trail, stop play and Save Copy first")?;
        let current = e.kit.as_ref().ok_or(REOPEN)?;
        let (layout, ext, kit, recording, n) = Kit::open(root, self.material_panel.folder())?;
        let level = layout.build_with_ext(kit.hero, &ext)?;
        // Terrain stamps and scene nodes serialize in separate sequences.
        // Their interleaving on the editor grid is not part of the saved level.
        if e.slot != n
            || recording.as_deref() != Some(run)
            || !current.same_saved_trail(&kit)?
            || e.current()
                .build_with_ext(current.hero, e.extensions())?
                .to_text()?
                != level.to_text()?
        {
            return Err(REOPEN.into());
        }
        Ok(TrailInputs {
            level,
            kit,
            music: soundtrack(root)?,
            run,
        })
    }

    pub(super) fn export_trail_game(&self) -> Result<String, String> {
        let player = std::env::current_exe()
            .map_err(err)?
            .with_file_name(format!("habit-player{}", std::env::consts::EXE_SUFFIX));
        self.export_with_player(&player)
    }

    fn export_with_player(&self, player: &Path) -> Result<String, String> {
        let e = self.habit.as_ref().ok_or("Open Level Editor first")?;
        let root = e
            .folder
            .as_deref()
            .ok_or("Start Studio with --trails for a persistent export")?;
        let name = format!("game-{:03}", e.slot);
        let dest = root.join(&name);
        let check_destination = || {
            if crate::path_requests::target_exists(&dest) {
                Err(format!("{name} already exists. Save Copy to make another."))
            } else {
                Ok(())
            }
        };
        check_destination()?;
        let plan = StagingPlan::beside(&dest, "habit", false)?;
        let inputs = self.trail_inputs()?;
        if !player.symlink_metadata().is_ok_and(|m| m.is_file()) {
            return Err("Install the matching habit-player beside Studio".into());
        }
        let staging = plan.create()?;
        let source = staging.file("source");
        let packed = staging.file("game");
        inputs.write(&source)?;
        let source_files = staged_files(&source)?;
        run_player(player, "pack", &[&source, &packed])?;
        staging.check_owner()?;
        let game_files = staged_files(&packed)?;
        run_player(player, "--verify", &[&packed])?;
        // Packing and verification run out of process. A different, valid
        // recording, runner, slot or soundtrack may have appeared meanwhile.
        let latest = self.trail_inputs()?;
        if latest.music != inputs.music || !latest.kit.same_saved_trail(&inputs.kit)? {
            return Err(REOPEN.into());
        }
        staging.check_owner()?;
        if source_files != staged_files(&source)? || game_files != staged_files(&packed)? {
            return Err("Game files changed during export".into());
        }
        check_destination()?;
        foundation::path::rename_folder(&packed, &dest).map_err(err)?;
        Ok(format!(
            "Verified {name} in project folder. Open habit-player to play."
        ))
    }
}

fn run_player(player: &Path, op: &str, args: &[&Path]) -> Result<(), String> {
    let mut cmd = Command::new(player);
    cmd.current_dir(player.parent().ok_or("Missing player folder")?)
        .arg(op)
        .args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    let result = cmd.output().map_err(err)?;
    if !result.status.success() {
        return Err(format!(
            "Player {op} failed: {}",
            String::from_utf8_lossy(&result.stderr).trim()
        ));
    }
    Ok(())
}

// Bind the flat, checked files across each child process. A manifest can
// describe another internally consistent build if the whole folder changed.
fn staged_files(dir: &Path) -> Result<std::collections::BTreeMap<PathBuf, FileRevision>, String> {
    if !dir.symlink_metadata().map_err(err)?.is_dir() {
        return Err("Expected a staged game folder".into());
    }
    fs::read_dir(dir)
        .map_err(err)?
        .map(|entry| {
            let path = entry.map_err(err)?.path();
            let revision = output_revision(&path)?.ok_or("Missing staged game file")?;
            Ok((path, revision))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use foundation::path::Canonical as _;
    use game_runtime::play::{GAME_HEIGHT, GAME_WIDTH};

    // The existing three stereo frames from game-editor/tests/portable.rs.
    const PCM: [i16; 6] = [250, -123, 32760, 42, -30456, 100];

    fn completed() -> (DesktopStudioApp, PathBuf) {
        let dir = crate::scratch::create_dir(
            foundation::native::resolve_scratch_dir(None),
            "habit-package",
        )
        .canonical()
        .unwrap();
        let mut app = DesktopStudioApp::new_cpu_preview();
        app.execute_mode_ui_action(ModeUiAction::ImageApplyProcGraph)
            .unwrap();
        app.open_trail_folder(&dir).unwrap();
        for action in [
            A::Place(0, 10),
            A::Select(Tool::Rise),
            A::Place(18, 4),
            A::Select(Tool::Crystal),
            A::Place(0, 0),
            A::Play,
            A::Move(1, 0),
            A::Move(1, 0),
            A::Move(1, 0),
            A::Move(1, 0),
            A::Move(1, 0),
            A::Play,
            A::Save,
        ] {
            app.execute_mode_ui_action(ModeUiAction::Habit(action))
                .unwrap();
        }
        fs::write(
            dir.join("master.wav"),
            mediaio::encode_pcm16_stereo_wav_bytes(44_100, &PCM),
        )
        .unwrap();
        (app, dir)
    }

    #[test]
    fn missing_player_leaves_the_saved_copy_and_no_source_or_build() {
        let (app, dir) = completed();
        let saved = dir.join("trail-001");
        let seal = fs::read(saved.join("hashes.txt")).unwrap();
        let error = app
            .export_with_player(&dir.join("missing-player"))
            .unwrap_err();
        assert!(
            error.contains("Install the matching habit-player"),
            "{error}"
        );
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
        assert_eq!(fs::read(saved.join("hashes.txt")).unwrap(), seal);
        app.stage_trail_game(&dir.join("source")).unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    fn player() -> PathBuf {
        let test = std::env::current_exe().unwrap();
        let profile = test
            .ancestors()
            .find(|p| p.ends_with("debug") || p.ends_with("release"))
            .expect("Cargo test profile");
        let player = profile.join(format!("habit-player{}", std::env::consts::EXE_SUFFIX));
        // Match the real-sibling fallback in tests/package_transaction.rs.
        if !player.is_file() {
            let mut build = Command::new(env!("CARGO"));
            build
                .current_dir(env!("CARGO_MANIFEST_DIR"))
                .args([
                    "build",
                    "--offline",
                    "--locked",
                    "-p",
                    "game-editor",
                    "--bin",
                    "habit-player",
                ])
                .env("CARGO_TARGET_DIR", profile.parent().unwrap());
            if profile.ends_with("release") {
                build.arg("--release");
            }
            assert!(build.status().unwrap().success());
        }
        player
    }

    #[test]
    fn moved_game_replays_the_saved_editor_frames_pickups_and_stereo() {
        let (mut app, dir) = completed();
        let player = player();
        let status = app.export_with_player(&player).unwrap();
        assert!(status.contains("Verified game-001"), "{status}");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 3);
        assert!(
            app.export_with_player(&player)
                .unwrap_err()
                .contains("already exists")
        );
        let saved = dir.join("trail-001");
        let level = fs::read_to_string(saved.join("level.habit")).unwrap();
        let run = fs::read_to_string(saved.join("run.txt")).unwrap();
        let project = HabitProject::from_text(&level).unwrap();
        let mut pie = project.start_pie(&mut app.workspace.context.doc).unwrap();
        let mut first = vec![0; GAME_WIDTH * GAME_HEIGHT * 4];
        pie.render(
            &mut app.workspace.context.doc,
            &mut first,
            GAME_WIDTH,
            GAME_HEIGHT,
        )
        .unwrap();
        let editor = app.habit.as_mut().unwrap();
        editor.load_music();
        let mut pickups = Vec::new();
        for (tick, input) in HabitProject::replay_inputs(&run)
            .unwrap()
            .iter()
            .enumerate()
        {
            pie.step(input);
            editor.live.mix(&pie);
            if pie.game().score() > pickups.len() {
                pickups.push(tick + 1);
            }
        }
        assert_eq!(pickups, [43]);
        assert_eq!(pie.game().score(), 1);
        let mut stereo = Vec::new();
        editor.live.submit(std::time::Instant::now(), |block| {
            stereo.extend(block.iter().flat_map(|v| v.to_le_bytes()));
            true
        });
        assert_eq!(stereo.len(), 43 * 735 * 4);
        let mut last = vec![0; first.len()];
        pie.render(
            &mut app.workspace.context.doc,
            &mut last,
            GAME_WIDTH,
            GAME_HEIGHT,
        )
        .unwrap();
        assert!(first != last);
        drop(app);

        let moved = dir.join("moved game");
        fs::rename(dir.join("game-001"), &moved).unwrap();
        fs::remove_dir_all(saved).unwrap();
        fs::remove_file(dir.join("master.wav")).unwrap();
        assert_eq!(
            fs::read_to_string(moved.join("level.habit")).unwrap(),
            level
        );
        assert!(
            fs::read_to_string(moved.join("controls.txt"))
                .unwrap()
                .ends_with(&run)
        );
        assert_eq!(
            fs::read(moved.join("music.s16le")).unwrap(),
            PCM.into_iter()
                .flat_map(i16::to_le_bytes)
                .collect::<Vec<_>>()
        );
        assert!(!moved.join("art.bssession").exists());
        let capture = dir.join("capture");
        let output = Command::new(moved.join(player.file_name().unwrap()))
            .current_dir(&dir)
            .env("SDL_AUDIODRIVER", "dummy")
            .arg("--replay")
            .arg(&capture)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let report = String::from_utf8(output.stdout).unwrap();
        assert!(
            report.contains("score=1/1 pickups=[43] ticks=43"),
            "{report}"
        );
        for (name, expected) in [
            ("first.bgra", first),
            ("final.bgra", last),
            ("mix.s16le", stereo),
        ] {
            assert!(
                fs::read(capture.join(name)).unwrap() == expected,
                "{name} differs from Studio"
            );
        }
        fs::remove_dir_all(dir).unwrap();
    }
}
