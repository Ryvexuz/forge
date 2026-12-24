//! Portable Habit builds use the installed player beside Studio. Never launch
//! an executable selected by the level, project directory or search path.
use super::*;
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

impl DesktopStudioApp {
    /// Write just the checked, portable inputs for offline packing by habit-player.
    pub fn stage_trail_game(&self, dest: &Path) -> Result<(), String> {
        if !self.showing_habit() {
            return Err("Open Level Editor first".into());
        }
        crate::audio_mix::local(dest)?;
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
        let (layout, ext, kit, recording, n) = Kit::open(root)?;
        if e.slot != n
            || e.current() != &layout
            || e.extensions() != &ext
            || e.kit.as_ref().map(|k| k.art.to_text()) != Some(kit.art.to_text())
            || recording.as_deref() != Some(run)
        {
            return Err("Saved trail changed. Open Last before exporting".into());
        }
        let music = soundtrack(root)?;
        layout
            .build_with_ext(kit.hero, &ext)?
            .write_portable_source(&kit.doc, &music, run, dest)
    }

    pub(super) fn export_trail_game(&self) -> Result<String, String> {
        let e = self.habit.as_ref().ok_or("Open Level Editor first")?;
        let root = e
            .folder
            .as_deref()
            .ok_or("Start Studio with --trails for a persistent export")?;
        let name = format!("game-{:03}", e.slot);
        let dest = root.join(&name);
        if dest.try_exists().map_err(err)? {
            return Err(format!("{name} already exists. Save Copy to make another."));
        }
        let temp = resolve_scratch_file("");
        fs::create_dir_all(&temp).map_err(err)?;
        let temp = temp.canonicalize().map_err(err)?;
        let seq = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(err)?
            .as_nanos();
        let tag = format!("habit-{}-{seq}", std::process::id());
        let source = temp.join(&tag);
        self.stage_trail_game(&source)?;
        let staged = root.join(format!(".{tag}"));
        let player = std::env::current_exe()
            .map_err(err)?
            .with_file_name(format!("habit-player{}", std::env::consts::EXE_SUFFIX));
        if !player.symlink_metadata().is_ok_and(|m| m.is_file()) {
            return Err("Install the matching habit-player beside Studio".into());
        }
        for (op, args) in [
            ("pack", vec![&source, &staged]),
            ("--verify", vec![&staged]),
        ] {
            let mut cmd = Command::new(&player);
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
        }
        fs::rename(&staged, &dest).map_err(err)?;
        Ok(format!(
            "Verified {name} in project folder. Open habit-player to play."
        ))
    }
}
