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
use timeline::time::{Rate, TICKS_PER_SECOND, Time};

const DEFAULT_RATE: Rate = Rate { num: 15, den: 1 };
const RATE: usize = 22_050;

#[derive(Debug, Clone, Copy)]
struct ExportClock {
    rate: Rate,
    frames: usize,
    step: Time,
    samples: usize,
}

impl ExportClock {
    fn new(frames: usize, rate: Rate) -> Result<Self, String> {
        if frames == 0 {
            return Err("MP4 export requires frames >= 1".into());
        }
        let step = Time::from_frames(1, rate).map_err(|_| "invalid MP4 frame rate")?;
        let duration = step
            .checked_mul(i64::try_from(frames).map_err(|_| "MP4 duration overflow")?)
            .map_err(|_| "MP4 duration overflow")?;
        let ticks = i128::from(TICKS_PER_SECOND);
        // Round the end of the reel once, nearest sample with ties upward.
        let samples = usize::try_from((i128::from(duration.0) * RATE as i128 + ticks / 2) / ticks)
            .map_err(|_| "MP4 audio duration overflow")?;
        if samples == 0 {
            return Err("invalid MP4 audio duration".into());
        }
        // Slow rates can turn even one frame into hours of decoded PCM.
        mediaio::limits::DecodeLimits::standard_4k().check_audio(
            2,
            RATE as u32,
            samples as u64,
            4,
        )?;
        Ok(Self {
            rate,
            frames,
            step,
            samples,
        })
    }

    fn fps(self) -> String {
        if self.rate.den == 1 {
            self.rate.num.to_string()
        } else {
            format!("{}/{}", self.rate.num, self.rate.den)
        }
    }

    fn position(self, start: Time, length: Time, index: usize) -> Time {
        let t = i128::from(start.0) + index as i128 * i128::from(self.step.0);
        Time(t.rem_euclid(i128::from(length.0)) as i64)
    }
}

impl DesktopStudioApp {
    /// Render the current Studio viewport at 15 frames per second.
    pub fn export_media_mp4(&mut self, out_path: &Path, frames: usize) -> Result<usize, String> {
        self.export_media_mp4_at_rate(out_path, frames, DEFAULT_RATE)
    }

    /// Sample animation, displayed tone and source-frame index from the media
    /// playhead at exact frame offsets, wrapping at the timeline end. The audible
    /// DSP pattern starts at output zero and is trimmed or padded with silence.
    /// This records the Studio viewport with its existing scene preview.
    /// The full stereo decode must fit the standard mediaio verification budget.
    pub fn export_media_mp4_at_rate(
        &mut self,
        out_path: &Path,
        frames: usize,
        rate: Rate,
    ) -> Result<usize, String> {
        let clock = ExportClock::new(frames, rate)?;
        let samples = clock.samples;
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
            self.write_media_frames(std::io::BufWriter::new(file), clock)?;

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
                    &clock.fps(),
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
                    // Keep small source-frame label changes legible at 720p.
                    "-b:v",
                    "4M",
                    "-pix_fmt",
                    "yuv420p",
                    // Preserve the sRGB framebuffer transfer. Use limited-range
                    // BT.709 for RGB→YUV and declare the same values on decode.
                    "-vf",
                    "scale=out_color_matrix=bt709:out_range=tv",
                    "-colorspace",
                    "bt709",
                    "-color_primaries",
                    "bt709",
                    "-color_trc",
                    "iec61966-2-1",
                    "-color_range",
                    "tv",
                    // OpenH264 can drop the primaries and transfer from the SPS.
                    "-bsf:v",
                    "h264_metadata=colour_primaries=1:transfer_characteristics=13:matrix_coefficients=1:video_full_range_flag=0",
                    "-af",
                    &format!("apad,atrim=end_sample={samples}"),
                    "-c:a",
                    "aac",
                    "-movie_timescale",
                    &RATE.to_string(),
                ])
                .arg(&movie))?;
            verify_movie(&ffmpeg, &movie, clock, &audio.wav_bytes)?;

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
                    ("fps".into(), clock.fps()),
                    ("audio_samples".into(), samples.to_string()),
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

    fn write_media_frames(
        &mut self,
        mut writer: impl Write,
        clock: ExportClock,
    ) -> Result<(), String> {
        self.verify_invariants()?;
        let media = &self.workspace.interactive.media;
        let seconds = media.playhead_sec;
        let length_ticks = f64::from(media.timeline_len_sec) * TICKS_PER_SECOND as f64;
        if !seconds.is_finite()
            || !(0.0..=media.timeline_len_sec).contains(&seconds)
            || !(1.0..i64::MAX as f64).contains(&length_ticks)
        {
            return Err("invalid media transport for MP4 export".into());
        }
        let start = Time((f64::from(seconds) * TICKS_PER_SECOND as f64).round() as i64);
        let length = Time(length_ticks.round() as i64);
        let camera = self.compute_camera_view();
        let cut = self.dag().select_cut(&camera, &self.cut_config);
        let preview = super::StudioFramebuffer::new(VIEWPORT_WIDTH, VIEWPORT_HEIGHT);
        let saved = (
            self.timeline_view.playhead,
            self.timeline_sample,
            self.hero_anim_phase,
            std::mem::replace(&mut self.framebuffer, preview),
            std::mem::replace(&mut self.last_cut, cut),
        );
        // Render without stepping the live 60 Hz transport, camera, audio or playtest.
        let result = (|| {
            let mut row = Vec::with_capacity(VIEWPORT_WIDTH * 4);
            for i in 0..clock.frames {
                let t = clock.position(start, length, i);
                // Seconds are a display value only. Feeding them back into the
                // drivers loses a source frame at e.g. 1 + 2/15 seconds.
                self.workspace.interactive.media.playhead_sec =
                    (t.0 as f64 / TICKS_PER_SECOND as f64) as f32;
                self.timeline_view.scrub_to(t);
                self.evaluate_live_timeline();
                self.compose_current_frame(&camera);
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
        self.workspace.interactive.media.playhead_sec = seconds;
        (
            self.timeline_view.playhead,
            self.timeline_sample,
            self.hero_anim_phase,
            self.framebuffer,
            self.last_cut,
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

fn verify_timing(json: &JsonValue, clock: ExportClock) -> Result<(), String> {
    fn text<'a>(item: &'a JsonValue, key: &str) -> Option<&'a str> {
        item.get(key).and_then(JsonValue::as_str)
    }
    fn number(item: &JsonValue, key: &str) -> Result<u64, String> {
        item.get(key)
            .and_then(JsonValue::as_u64)
            .ok_or_else(|| format!("invalid MP4 {key}"))
    }
    fn ratio(item: &JsonValue, key: &str) -> Result<(u64, u64), String> {
        let (num, den) = text(item, key)
            .and_then(|s| s.split_once('/'))
            .ok_or_else(|| format!("missing MP4 {key}"))?;
        let positive = |n: &str| {
            n.parse::<u32>()
                .ok()
                .filter(|n| *n != 0)
                .map(u64::from)
                .ok_or_else(|| format!("invalid MP4 {key}"))
        };
        Ok((positive(num)?, positive(den)?))
    }
    let streams = json
        .get("streams")
        .and_then(JsonValue::as_array)
        .ok_or("missing MP4 streams")?;
    let stream = |codec: &str| {
        streams
            .iter()
            .find(|s| text(s, "codec_name") == Some(codec))
            .ok_or_else(|| format!("missing {codec} stream"))
    };
    let video = stream("h264")?;
    let audio = stream("aac")?;
    if text(video, "color_space") != Some("bt709")
        || text(video, "color_range") != Some("tv")
        || text(video, "color_primaries") != Some("bt709")
        || text(video, "color_transfer") != Some("iec61966-2-1")
    {
        return Err("expected limited BT.709 video with sRGB transfer".into());
    }
    if streams.len() != 2 || number(video, "start_pts")? != 0 || number(audio, "start_pts")? != 0 {
        return Err("expected two MP4 streams starting at zero".into());
    }
    let (num, den) = ratio(video, "avg_frame_rate")?;
    let (tb_num, tb_den) = ratio(video, "time_base")?;
    let ticks = tb_den * u64::from(clock.rate.den);
    let divisor = tb_num * u64::from(clock.rate.num);
    if num * u64::from(clock.rate.den) != den * u64::from(clock.rate.num) || ticks % divisor != 0 {
        return Err(format!(
            "unexpected MP4 cadence, expected {} fps",
            clock.fps()
        ));
    }
    let step = ticks / divisor;
    if step.checked_mul(clock.frames as u64) != Some(number(video, "duration_ts")?) {
        return Err(format!(
            "expected {} frames at {} fps",
            clock.frames,
            clock.fps()
        ));
    }
    if text(audio, "sample_rate") != Some("22050")
        || number(audio, "channels")? != 2
        || ratio(audio, "time_base")? != (1, RATE as u64)
        || number(audio, "duration_ts")? != clock.samples as u64
    {
        return Err(format!(
            "expected {} stereo AAC samples at {RATE} Hz",
            clock.samples
        ));
    }
    let frames = json
        .get("frames")
        .and_then(JsonValue::as_array)
        .ok_or("missing MP4 frames")?;
    let (mut index, mut sample) = (0, 0_u64);
    for frame in frames {
        let pts = number(frame, "pts")?;
        let duration = number(frame, "duration")?;
        match text(frame, "media_type") {
            Some("video")
                if index < clock.frames && pts == index as u64 * step && duration == step =>
            {
                index += 1
            }
            Some("audio")
                if pts == sample
                    && duration > 0
                    && duration == number(frame, "nb_samples")?
                    && duration <= clock.samples as u64 - sample =>
            {
                sample += duration
            }
            _ => {
                return Err(format!(
                    "invalid MP4 frame at PTS {pts} after {index} video frames and {sample} samples"
                ));
            }
        }
    }
    if index != clock.frames || sample != clock.samples as u64 {
        return Err(format!(
            "incomplete MP4, decoded {index} video frames and {sample} samples"
        ));
    }
    Ok(())
}

fn probe_movie(ffmpeg: &Path, movie: &Path) -> Result<JsonValue, String> {
    let probe = ffmpeg.with_file_name(if cfg!(windows) {
        "ffprobe.exe"
    } else {
        "ffprobe"
    });
    let fields = "stream=codec_name,avg_frame_rate,time_base,start_pts,duration_ts,sample_rate,channels,color_range,color_space,color_primaries,color_transfer:frame=media_type,pts,duration,nb_samples";
    let info = run(Command::new(probe)
        .args(["-v", "error", "-show_entries", fields, "-of", "json", "-i"])
        .arg(movie))?;
    parse_json(&String::from_utf8_lossy(&info)).map_err(|e| format!("invalid ffprobe output: {e}"))
}

fn verify_movie(ffmpeg: &Path, movie: &Path, clock: ExportClock, wav: &[u8]) -> Result<(), String> {
    verify_timing(&probe_movie(ffmpeg, movie)?, clock)?;

    // Decode the complete edit list. Trimming here would hide unwanted AAC padding.
    let source = mediaio::wav::decode_wav(wav, &mediaio::limits::DecodeLimits::standard_4k())
        .map_err(|e| format!("read export pattern: {e}"))?;
    let n = clock.samples;
    let pcm = run(Command::new(ffmpeg)
        .args(["-v", "error", "-xerror", "-i"])
        .arg(movie)
        .args(["-map", "0:a:0", "-f", "s16le", "pipe:1"]))?;
    if pcm.len() != n * 4 {
        return Err(format!(
            "expected {n} stereo samples, decoded {} bytes",
            pcm.len()
        ));
    }

    let mut energy = 0.0;
    let mut error = 0.0;
    let original = source
        .data
        .as_chunks::<2>()
        .0
        .iter()
        .copied()
        .chain(std::iter::repeat([0; 2]));
    for (a, &b) in original.zip(pcm.as_chunks::<2>().0) {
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
    fn time_offsets_select_source_frames_and_tone_samples_without_seconds_roundtrip() {
        let mut app = DesktopStudioApp::new();
        app.select_studio(crate::studio_shell::StudioId::Media);
        app.workspace.interactive.media.scrub_to(1.);
        app.sync_timeline_playhead_from_media();
        let clock = ExportClock::new(3, DEFAULT_RATE).unwrap();
        let mut output = Vec::new();
        app.write_media_frames(&mut output, clock).unwrap();
        let t = clock.position(Time(TICKS_PER_SECOND), Time(16 * TICKS_PER_SECOND), 2);
        assert_eq!(t.to_samples(22_050).unwrap(), 24_990);
        app.timeline_view.scrub_to(t);
        app.evaluate_live_timeline();
        assert_eq!(app.timeline_sample.video_frame, 34);
        let tone = 0.35 * (std::f64::consts::TAU * 220.0 * 24_990.0 / 22_050.0).sin();
        assert!((app.timeline_sample.audio_sample - tone).abs() < 1e-10);
        assert!(
            (app.timeline_sample.anim_value - std::f64::consts::TAU * 17. / 240.).abs() < 1e-12
        );
        // Compare the actual third frame's visible driver labels to the exact
        // tick render and confirm that a one-frame displacement is detectable.
        let matches_label = |app: &DesktopStudioApp| {
            (296..312).all(|y| {
                (32..244).all(|x| {
                    let idx = y * VIEWPORT_WIDTH + x;
                    let offset = (2 * VIEWPORT_WIDTH * VIEWPORT_HEIGHT + idx) * 4;
                    app.framebuffer().pixels()[idx].to_le_bytes() == output[offset..offset + 4]
                })
            })
        };
        app.compose_current_frame(&app.compute_camera_view());
        assert!(matches_label(&app));
        app.timeline_sample.video_frame -= 1;
        app.compose_current_frame(&app.compute_camera_view());
        assert!(!matches_label(&app));
        let film = ExportClock::new(30, Rate::new(24, 1).unwrap()).unwrap();
        assert_eq!(
            film.position(
                Time(31 * TICKS_PER_SECOND / 2),
                Time(16 * TICKS_PER_SECOND),
                12
            ),
            Time(0)
        );
    }

    #[test]
    fn bar_end_and_reel_end_round_once() {
        let mut app = DesktopStudioApp::new();
        for (tempo, samples) in [(60., 88_200), (120., 44_100), (240., 22_050)] {
            let audio = &mut app.workspace.interactive.audio;
            audio.bpm = tempo;
            let pattern = capability_pipeline::execute_real_audio_dsp_wav(
                audio,
                &mut asset_db::AssetDb::new(),
            )
            .unwrap();
            assert_eq!(pattern.total_frames, samples);
        }
        for (frames, num, den, samples) in [
            (30, 15, 1, 44_100),
            (30, 24, 1, 27_563),
            (30, 30_000, 1001, 22_072),
            (1, 60, 1, 368),
        ] {
            assert_eq!(
                ExportClock::new(frames, Rate::new(num, den).unwrap())
                    .unwrap()
                    .samples,
                samples
            );
        }
        assert!(ExportClock::new(0, DEFAULT_RATE).is_err());
        assert!(ExportClock::new(usize::MAX, DEFAULT_RATE).is_err());
        let large = ExportClock::new(1, Rate::new(1, 3600).unwrap()).unwrap_err();
        assert!(large.contains("max_bytes"), "{large}");
        for rate in [
            Rate { num: 0, den: 1 },
            Rate { num: 1, den: 0 },
            Rate { num: 11, den: 1 },
        ] {
            assert!(ExportClock::new(30, rate).is_err());
        }
    }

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
        let prior = app.framebuffer().pixels().to_owned();
        let mut sink = buf.as_mut_slice();
        let error = app
            .write_media_frames(&mut sink, ExportClock::new(2, DEFAULT_RATE).unwrap())
            .unwrap_err();
        assert!(error.contains("rawvideo write"), "{error}");
        assert!(sink.is_empty());
        assert!(app.framebuffer().pixels() == prior);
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
        // Perturb decoded frame positions without changing rate or duration.
        let info = probe_movie(&ffmpeg, &path).unwrap();
        let clock = ExportClock::new(1, DEFAULT_RATE).unwrap();
        verify_timing(&info, clock).unwrap();
        let mut untagged = info.clone();
        let JsonValue::Object(root) = &mut untagged else {
            panic!("ffprobe root")
        };
        let Some(JsonValue::Array(streams)) = root.get_mut("streams") else {
            panic!("missing streams")
        };
        let video = streams.iter_mut().find(|s| {
            s.get("codec_name").and_then(JsonValue::as_str) == Some("h264")
        });
        let Some(JsonValue::Object(fields)) = video else {
            panic!("missing video stream")
        };
        assert!(fields.remove("color_transfer").is_some());
        assert!(verify_timing(&untagged, clock).unwrap_err().contains("sRGB transfer"));
        for kind in ["video", "audio"] {
            let mut displaced = info.clone();
            let JsonValue::Object(root) = &mut displaced else {
                panic!("ffprobe root")
            };
            let Some(JsonValue::Array(frames)) = root.get_mut("frames") else {
                panic!("missing frames")
            };
            let frame = frames
                .iter_mut()
                .find(|f| f.get("media_type").and_then(JsonValue::as_str) == Some(kind))
                .unwrap();
            let JsonValue::Object(fields) = frame else {
                panic!("missing fields")
            };
            assert_eq!(
                fields.insert("pts".into(), JsonValue::Int(1)),
                Some(JsonValue::Int(0))
            );
            let failure = verify_timing(&displaced, clock).unwrap_err();
            assert!(failure.contains("invalid MP4 frame at PTS 1"), "{failure}");
        }
        let wrong_length = verify_movie(
            &ffmpeg,
            &path,
            ExportClock::new(2, DEFAULT_RATE).unwrap(),
            &audible.wav_bytes,
        )
        .unwrap_err();
        assert!(wrong_length.contains("expected 2 frames"), "{wrong_length}");
        let wrong_audio = verify_movie(
            &ffmpeg,
            &path,
            ExportClock::new(1, DEFAULT_RATE).unwrap(),
            &audible.wav_bytes,
        )
        .unwrap_err();
        assert!(
            wrong_audio.contains("timed source pattern"),
            "{wrong_audio}"
        );
        fs::remove_file(path).unwrap();
    }
}
