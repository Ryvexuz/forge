//! One encoder process per edit. Nothing appears at the destination until
//! packet clocks, decoded picture count and every PCM sample check out.
use super::{MovieQueue, VideoFrame};
use crate::preview::media::capture;
use foundation::json::{JsonValue, parse_json};
use mediaio::h264::resolve_ffmpeg;
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
};
const TAGS: [&str; 8] = [
    "-colorspace",
    "bt709",
    "-color_range",
    "tv",
    "-color_primaries",
    "bt709",
    "-color_trc",
    "iec61966-2-1",
];
fn fail(e: io::Error) -> String {
    e.to_string()
}

pub(super) struct Stage {
    dest: PathBuf,
    root: PathBuf,
    pcm: PathBuf,
    movie: PathBuf,
    ffmpeg: PathBuf,
}

impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.movie);
        let _ = fs::remove_file(&self.pcm);
        let _ = fs::remove_dir(&self.root);
    }
}
impl Stage {
    pub(super) fn new(dest: &Path, audio: &[&[[i16; 2]]]) -> Result<Self, String> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dest = std::path::absolute(dest).map_err(fail)?;
        if dest.try_exists().map_err(fail)?
            || !dest
                .extension()
                .is_some_and(|v| v.eq_ignore_ascii_case("mov"))
        {
            return Err("expected new .mov destination".into());
        }
        let ffmpeg = resolve_ffmpeg().map_err(|e| e.to_string())?;
        let root = dest.parent().ok_or("missing parent")?.join(format!(
            ".nle-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).map_err(fail)?;
        let stage = Self {
            dest,
            pcm: root.join("track.raw"),
            movie: root.join("edit.mov"),
            root,
            ffmpeg,
        };
        let mut file = fs::File::create_new(&stage.pcm).map_err(fail)?;
        let mut bytes = Vec::with_capacity(audio[0].len() * 4);
        for chunk in audio {
            bytes.clear();
            for [l, r] in *chunk {
                bytes.extend_from_slice(&l.to_le_bytes());
                bytes.extend_from_slice(&r.to_le_bytes());
            }
            file.write_all(&bytes).map_err(fail)?;
        }
        Ok(stage)
    }

    pub(super) fn encoder(&self, q: &MovieQueue) -> Result<Encoder, String> {
        let fps = q.fps.to_string();
        let signal = concat!(
            "h264_metadata=colour_primaries=1:transfer_characteristics=13:",
            "matrix_coefficients=1:video_full_range_flag=0"
        );
        let child = Command::new(&self.ffmpeg)
            .args(["-v", "error", "-xerror", "-n", "-filter_threads", "1"])
            .args(["-f", "rawvideo", "-pix_fmt", "yuv420p", "-s"])
            .arg(format!("{}x{}", q.width, q.height))
            .args(["-framerate", &fps])
            .args(TAGS)
            .args([
                "-i", "pipe:0", "-f", "s16le", "-ar", "48000", "-ac", "2", "-i",
            ])
            .arg(&self.pcm)
            .args(["-map", "0:v:0", "-map", "1:a:0", "-fps_mode", "passthrough"])
            .args([
                "-c:v",
                "libopenh264",
                "-threads",
                "1",
                "-rc_mode",
                "bitrate",
            ])
            .args([
                "-allow_skip_frames",
                "0",
                "-b:v",
                "20M",
                "-g",
                &fps,
                "-pix_fmt",
                "yuv420p",
            ])
            .args(TAGS)
            .args(["-bsf:v", signal, "-video_track_timescale", "30000"])
            .args([
                "-movie_timescale",
                "48000",
                "-c:a",
                "copy",
                "-fs",
                "3000000000",
            ])
            .arg(&self.movie)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .map_err(fail)?;
        Ok(Encoder(child))
    }

    fn clocks(&self, q: &MovieQueue, n: usize) -> Result<(), String> {
        let probe = self.ffmpeg.with_file_name(if cfg!(windows) {
            "ffprobe.exe"
        } else {
            "ffprobe"
        });
        let fields = concat!(
            "stream=codec_name,sample_rate,channels,pix_fmt,color_range,color_primaries,color_space,",
            "color_transfer,nb_frames,start_pts,duration_ts,time_base,avg_frame_rate,width,height:",
            "packet=pts,duration,stream_index"
        );
        let data = capture(
            Command::new(probe)
                .args([
                    "-v",
                    "error",
                    "-threads",
                    "1",
                    "-show_entries",
                    fields,
                    "-of",
                    "json",
                ])
                .arg(&self.movie),
            16 * 1024 * 1024,
        )?;
        let doc = parse_json(std::str::from_utf8(&data).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
        let [v, a] = doc
            .get("streams")
            .and_then(JsonValue::as_array)
            .ok_or("missing streams")?
        else {
            return Err("expected exactly two streams".into());
        };
        let number = |obj: &JsonValue, k: &str| {
            obj.get(k)
                .and_then(JsonValue::as_u64)
                .ok_or_else(|| format!("missing {k}"))
        };
        for (s, k, value) in [
            (v, "codec_name", "h264"),
            (v, "time_base", "1/30000"),
            (v, "color_range", "tv"),
            (v, "color_space", "bt709"),
            (v, "color_primaries", "bt709"),
            (v, "color_transfer", "iec61966-2-1"),
            (v, "pix_fmt", "yuv420p"),
            (v, "avg_frame_rate", &format!("{}/1", q.fps)),
            (a, "codec_name", "pcm_s16le"),
            (a, "sample_rate", "48000"),
            (a, "time_base", "1/48000"),
        ] {
            if s.get(k).and_then(JsonValue::as_str) != Some(value) {
                return Err(format!("unexpected movie {k}"));
            }
        }
        let step = u64::from(30_000 / q.fps);
        let expected = [n as u64 * step, (n * q.stride()) as u64];
        if number(v, "width")? != u64::from(q.width)
            || number(v, "height")? != u64::from(q.height)
            || number(a, "channels")? != 2
            || number(v, "start_pts")? != 0
            || number(a, "start_pts")? != 0
            || [number(v, "duration_ts")?, number(a, "duration_ts")?] != expected
        {
            return Err("movie dimensions or timing mismatch".into());
        }
        let mut end = [0, 0];
        for p in doc
            .get("packets")
            .and_then(JsonValue::as_array)
            .ok_or("no packets")?
        {
            let i = number(p, "stream_index")? as usize;
            let duration = number(p, "duration")?;
            if i >= 2
                || number(p, "pts")? != end[i]
                || duration == 0
                || duration > expected[i] - end[i]
                || (i == 0 && duration != step)
            {
                return Err("unexpected packet time".into());
            }
            end[i] += duration;
        }
        if end != expected {
            return Err("incomplete streams".into());
        }
        Ok(())
    }

    pub(super) fn verify_and_publish(&self, q: &MovieQueue, n: usize) -> Result<u64, String> {
        self.clocks(q, n)?;
        let decode = |args: &[&str], limit| {
            capture(
                Command::new(&self.ffmpeg)
                    .args([
                        "-v",
                        "error",
                        "-xerror",
                        "-threads",
                        "1",
                        "-filter_threads",
                        "1",
                        "-i",
                    ])
                    .arg(&self.movie)
                    .args(args)
                    .arg("pipe:1"),
                limit,
            )
        };
        let bytes = 16 * 16 * n;
        let luma = decode(
            &[
                "-map",
                "0:v:0",
                "-vf",
                "crop=16:16:0:0,extractplanes=y",
                "-fps_mode",
                "passthrough",
                "-threads",
                "1",
                "-pix_fmt",
                "gray",
                "-f",
                "rawvideo",
            ],
            bytes,
        )?;
        if luma.len() != bytes {
            return Err("decoded frame count mismatch".into());
        }
        let bytes = n * q.stride() * 4;
        let pcm = decode(&["-map", "0:a:0", "-f", "s16le"], bytes)?;
        if pcm.len() != bytes {
            return Err("decoded sample count mismatch".into());
        }
        let mut original = fs::File::open(&self.pcm).map_err(fail)?;
        let mut buf = [0u8; 16384];
        for chunk in pcm.chunks(buf.len()) {
            original.read_exact(&mut buf[..chunk.len()]).map_err(fail)?;
            if chunk != &buf[..chunk.len()] {
                return Err("PCM mismatch".into());
            }
        }
        let size = self.movie.metadata().map_err(fail)?.len();
        fs::hard_link(&self.movie, &self.dest).map_err(fail)?;
        Ok(size)
    }
}

pub(super) struct Encoder(Child);
impl Encoder {
    pub(super) fn push(&mut self, pic: &VideoFrame) -> Result<(), String> {
        let pipe = self.0.stdin.as_mut().ok_or("closed movie pipe")?;
        for data in [&pic.y, &pic.u, &pic.v] {
            pipe.write_all(data).map_err(fail)?;
        }
        Ok(())
    }
    pub(super) fn finish(mut self) -> Result<(), String> {
        drop(self.0.stdin.take());
        let status = self.0.wait().map_err(fail)?;
        if !status.success() {
            return Err(format!("encoder failed: {status}"));
        }
        Ok(())
    }
}
impl Drop for Encoder {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
