//! Offline Studio render. The frame index is the clock for both the timeline and the muxer.
use super::{
    DesktopStudioApp, JsonValue, VIEWPORT_HEIGHT, VIEWPORT_WIDTH, capability_pipeline, parse_json,
    resolve_studio_ffmpeg,
};
use std::{
    fs,
    io::Write,
    path::Path,
    process::Command,
    sync::atomic::{AtomicU64, Ordering},
};

const FPS: usize = 15;
const RATE: usize = 22_050;

impl DesktopStudioApp {
    /// Render from the current media playhead with a fresh pattern starting at frame zero.
    /// Short patterns end in silence. Longer patterns stop at the video boundary.
    pub fn export_media_mp4(&mut self, out_path: &Path, frames: usize) -> Result<usize, String> {
        if frames == 0 {
            return Err("MP4 export requires frames >= 1".into());
        }
        let samples = frames
            .checked_mul(RATE / FPS)
            .ok_or("MP4 duration overflow")?;
        let ffmpeg = resolve_studio_ffmpeg()?;
        let parent = out_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        fs::create_dir_all(parent).map_err(|e| format!("create MP4 output directory: {e}"))?;
        // Only publish a complete, verified file. A private staging directory also
        // prevents simultaneous exports from sharing raw frames or audio.
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = parent.join(format!(
            ".studio-export-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir).map_err(|e| format!("stage MP4 export: {e}"))?;
        let raw = dir.join("frames.bgra");
        let wav = dir.join("pattern.wav");
        let movie = dir.join("reel.mp4");
        let result = (|| {
            let audio = capability_pipeline::execute_real_audio_dsp_wav(
                &mut self.workspace.interactive.audio.clone(),
                &mut asset_db::AssetDb::new(),
            )?;
            fs::write(&wav, &audio.wav_bytes).map_err(|e| format!("write export audio: {e}"))?;
            let file = fs::File::create(&raw).map_err(|e| format!("create raw video: {e}"))?;
            self.write_media_frames(std::io::BufWriter::new(file), frames)?;

            run(Command::new(&ffmpeg)
                .args([
                    "-v",
                    "error",
                    "-xerror",
                    "-f",
                    "rawvideo",
                    "-pix_fmt",
                    "bgra",
                    "-s",
                    &format!("{VIEWPORT_WIDTH}x{VIEWPORT_HEIGHT}"),
                    "-framerate",
                    &FPS.to_string(),
                    "-i",
                ])
                .arg(&raw)
                .arg("-i")
                .arg(&wav)
                .args([
                    "-c:v",
                    "libopenh264",
                    "-rc_mode",
                    "bitrate",
                    "-pix_fmt",
                    "yuv420p",
                    "-af",
                    &format!("apad,atrim=end_sample={samples}"),
                    "-c:a",
                    "aac",
                    "-movie_timescale",
                    &RATE.to_string(),
                ])
                .arg(&movie))?;
            verify_movie(&ffmpeg, &movie, frames, &audio.wav_bytes)?;

            let bytes = fs::read(&movie).map_err(|e| format!("read verified MP4: {e}"))?;
            fs::rename(&movie, out_path)
                .map_err(|e| format!("publish MP4 {}: {e}", out_path.display()))?;
            let len = bytes.len();
            self.workspace.interactive.media.last_mp4_bytes = len;
            self.workspace.context.doc.db.upsert(
                "media://deliverables/reel_master.mp4",
                asset_db::AssetKind::Generic,
                bytes,
                [
                    ("format".into(), "mp4_h264_aac".into()),
                    ("frames".into(), frames.to_string()),
                    ("fps".into(), FPS.to_string()),
                    ("bytes".into(), len.to_string()),
                ]
                .into(),
            );
            Ok(len)
        })();
        for file in [raw, wav, movie] {
            let _ = fs::remove_file(file);
        }
        let _ = fs::remove_dir(dir);
        result
    }

    fn write_media_frames(&mut self, mut writer: impl Write, frames: usize) -> Result<(), String> {
        self.verify_invariants()?;
        let media = &self.workspace.interactive.media;
        let start = media.playhead_sec;
        let length = media.timeline_len_sec.max(1.0) as f64;
        let saved = (
            self.timeline_view.playhead,
            self.timeline_sample,
            self.hero_anim_phase,
        );
        // Render without stepping the live 60 Hz transport, camera, audio or playtest.
        let result = (|| {
            let mut row = Vec::with_capacity(VIEWPORT_WIDTH * 4);
            for i in 0..frames {
                let t = start as f64 + i as f64 / FPS as f64;
                self.workspace.interactive.media.playhead_sec = (t % length) as f32;
                self.sync_timeline_playhead_from_media();
                self.render_current_frame()?;
                for pixels in self.framebuffer().pixels().chunks(VIEWPORT_WIDTH) {
                    row.clear();
                    for px in pixels {
                        row.extend_from_slice(&px.to_le_bytes());
                    }
                    writer
                        .write_all(&row)
                        .map_err(|e| format!("rawvideo write failed: {e}"))?;
                }
            }
            writer
                .flush()
                .map_err(|e| format!("rawvideo flush failed: {e}"))
        })();
        self.workspace.interactive.media.playhead_sec = start;
        (
            self.timeline_view.playhead,
            self.timeline_sample,
            self.hero_anim_phase,
        ) = saved;
        result
    }
}

fn run(cmd: &mut Command) -> Result<Vec<u8>, String> {
    let name = cmd.get_program().to_string_lossy().into_owned();
    let output = cmd.output().map_err(|e| format!("run {name}: {e}"))?;
    if !output.status.success() || !output.stderr.is_empty() {
        return Err(format!(
            "{name} ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(output.stdout)
}

fn verify_movie(ffmpeg: &Path, movie: &Path, frames: usize, wav: &[u8]) -> Result<(), String> {
    let probe = ffmpeg.with_file_name(if cfg!(windows) {
        "ffprobe.exe"
    } else {
        "ffprobe"
    });
    let fields =
        "stream=codec_name,nb_read_frames,avg_frame_rate,start_time,duration,sample_rate,channels";
    let info = run(Command::new(probe)
        .args([
            "-v",
            "error",
            "-count_frames",
            "-show_entries",
            fields,
            "-of",
            "json",
            "-i",
        ])
        .arg(movie))?;
    let json = parse_json(&String::from_utf8_lossy(&info))
        .map_err(|e| format!("invalid ffprobe output: {e}"))?;
    let streams = json
        .get("streams")
        .and_then(JsonValue::as_array)
        .ok_or("missing MP4 streams")?;
    fn field<'a>(stream: &'a JsonValue, key: &str) -> Option<&'a str> {
        stream.get(key).and_then(JsonValue::as_str)
    }
    let stream = |codec: &str| {
        streams
            .iter()
            .find(|s| field(s, "codec_name") == Some(codec))
            .ok_or_else(|| format!("missing {codec} stream"))
    };
    let video = stream("h264")?;
    let audio = stream("aac")?;
    let count = field(video, "nb_read_frames").and_then(|n| n.parse::<usize>().ok());
    if count != Some(frames) || field(video, "avg_frame_rate") != Some(format!("{FPS}/1").as_str())
    {
        return Err(format!(
            "expected {frames} frames at {FPS} fps, decoded {count:?}"
        ));
    }
    for track in [video, audio] {
        for (name, expected) in [
            ("start_time", 0.0),
            ("duration", frames as f64 / FPS as f64),
        ] {
            let actual = field(track, name).and_then(|s| s.parse::<f64>().ok());
            if !actual.is_some_and(|t| (t - expected).abs() <= 1.0 / RATE as f64) {
                return Err(format!(
                    "MP4 {:?} {name} {actual:?}, expected {expected}",
                    field(track, "codec_name")
                ));
            }
        }
    }
    if field(audio, "sample_rate") != Some(RATE.to_string().as_str())
        || audio.get("channels").and_then(JsonValue::as_u64) != Some(2)
    {
        return Err("expected stereo AAC at 22050 Hz".into());
    }
    // Compare the cue at its original sample position. Decode at most one pattern,
    // excluding any silence appended by the muxer or AAC end padding.
    let source = mediaio::wav::decode_wav(wav, &mediaio::limits::DecodeLimits::standard_4k())
        .map_err(|e| format!("read export pattern: {e}"))?;
    let n = (frames * (RATE / FPS)).min(source.data.len() / 4);
    let pcm = run(Command::new(ffmpeg)
        .args(["-v", "error", "-xerror", "-i"])
        .arg(movie)
        .args([
            "-map",
            "0:a:0",
            "-af",
            &format!("atrim=end_sample={n}"),
            "-f",
            "s16le",
            "pipe:1",
        ]))?;
    if pcm.len() != n * 4 {
        return Err("truncated MP4 audio".into());
    }
    let mut energy = 0.0;
    let mut error = 0.0;
    let original = source.data.as_chunks::<2>().0;
    for (&a, &b) in original.iter().zip(pcm.as_chunks::<2>().0) {
        let expected = f64::from(i16::from_le_bytes(a));
        let decoded = f64::from(i16::from_le_bytes(b));
        energy += expected.powi(2);
        error += (expected - decoded).powi(2);
    }
    // Allow lossy coding noise and a small absolute floor for quiet or muted tracks.
    if error > 0.5 * energy + 32.0_f64.powi(2) * (2 * n) as f64 {
        return Err("decoded AAC does not match the timed source pattern".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_frame_write_failure_restores_the_live_timeline() {
        let mut app = DesktopStudioApp::new();
        app.select_studio(crate::studio_shell::StudioId::Media);
        app.workspace.interactive.media.playing = true;
        app.workspace.interactive.media.scrub_to(15.99);
        app.sync_timeline_playhead_from_media();
        let start = app.timeline_view.playhead;
        let sample = app.timeline_sample;
        let phase = app.hero_anim_phase;
        // Exactly one frame fits. The second frame wraps around the timeline
        // before the real slice writer runs out of capacity.
        let mut buf = vec![0; VIEWPORT_WIDTH * VIEWPORT_HEIGHT * 4];
        let mut sink = buf.as_mut_slice();
        let error = app.write_media_frames(&mut sink, 2).unwrap_err();
        assert!(error.contains("rawvideo write"), "{error}");
        assert!(sink.is_empty());
        assert_eq!(app.timeline_view.playhead, start);
        assert_eq!(app.timeline_sample, sample);
        assert_eq!(app.hero_anim_phase, phase);
        assert_eq!(app.workspace.interactive.media.playhead_sec, 15.99);
        assert!(app.workspace.interactive.media.playing);
    }

    #[test]
    fn verified_single_frame_rejects_wrong_length_and_missing_cue() {
        let mut app = DesktopStudioApp::new();
        let path = std::env::temp_dir().join(format!("studio-muted-{}.mp4", std::process::id()));
        let ffmpeg = resolve_studio_ffmpeg().unwrap();
        let audible = capability_pipeline::execute_real_audio_dsp_wav(
            &mut app.workspace.interactive.audio.clone(),
            &mut asset_db::AssetDb::new(),
        )
        .unwrap();
        app.workspace.interactive.audio.track_muted = [true; 4];
        app.export_media_mp4(&path, 1).unwrap();
        let wrong_length = verify_movie(&ffmpeg, &path, 2, &audible.wav_bytes).unwrap_err();
        assert!(wrong_length.contains("expected 2 frames"), "{wrong_length}");
        let wrong_audio = verify_movie(&ffmpeg, &path, 1, &audible.wav_bytes).unwrap_err();
        assert!(
            wrong_audio.contains("timed source pattern"),
            "{wrong_audio}"
        );
        fs::remove_file(path).unwrap();
    }
}
