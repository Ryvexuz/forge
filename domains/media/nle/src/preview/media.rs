//! Bounded local CFR movie inputs. Only decoded frames feed the timeline.
use foundation::{
    json::{JsonValue, parse_json},
    sha256::sha256_hex,
};
use mediaio::{
    h264::resolve_ffmpeg,
    video::VideoFrame,
    yuv::{YuvSpec, yuv420_to_rgba8},
};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const MAX_BYTES: u64 = 16 * 1024 * 1024;
const MAX_FRAMES: usize = 120;
const SIGNATURE_LEN: usize = 8 * 8 * 3 / 2;

#[derive(Debug)]
pub(crate) struct Source {
    path: PathBuf,
    pub hash: String,
    pub frames: usize,
    size: (u32, u32),
}

fn digest(path: &Path) -> Result<String, String> {
    let file = fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let metadata = file.metadata().map_err(|e| e.to_string())?;
    if !metadata.is_file() || metadata.len() > MAX_BYTES {
        return Err("expected a local MP4 up to 16 MiB".into());
    }
    let mut data = Vec::new();
    file.take(MAX_BYTES + 1)
        .read_to_end(&mut data)
        .map_err(|e| e.to_string())?;
    if data.len() as u64 > MAX_BYTES || data.get(4..8) != Some(b"ftyp") {
        return Err("expected MP4 file".into());
    }
    Ok(sha256_hex(&data))
}

pub(crate) fn capture(command: &mut Command, max: usize) -> Result<Vec<u8>, String> {
    let mut child = command
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let mut data = Vec::new();
    let read = child
        .stdout
        .take()
        .unwrap()
        .take(max as u64 + 1)
        .read_to_end(&mut data);
    if read.is_err() || data.len() > max {
        let _ = child.kill();
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    read.map_err(|e| e.to_string())?;
    if !status.success() || data.len() > max {
        return Err("movie probe or decode failed".into());
    }
    Ok(data)
}

fn frame_count(path: &Path, size: (u32, u32), fps: u32) -> Result<usize, String> {
    let ffmpeg = resolve_ffmpeg().map_err(|e| e.to_string())?;
    let tool = ffmpeg.with_file_name(if cfg!(windows) {
        "ffprobe.exe"
    } else {
        "ffprobe"
    });
    let fields = concat!(
        "stream=codec_name,pix_fmt,color_space,color_transfer,color_range,color_primaries,",
        "width,height,time_base,nb_frames,avg_frame_rate,duration_ts"
    );
    let raw = capture(
        Command::new(&tool)
            .args([
                "-v",
                "error",
                "-protocol_whitelist",
                "file",
                "-f",
                "mov",
                "-select_streams",
                "v",
                "-show_entries",
                fields,
                "-of",
                "json",
                "-i",
            ])
            .arg(path),
        65536,
    )?;
    let parsed = parse_json(std::str::from_utf8(&raw).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    let [video] = parsed
        .get("streams")
        .and_then(JsonValue::as_array)
        .ok_or("missing video")?
    else {
        return Err("expected one video stream".into());
    };
    let field = |key: &str| {
        video
            .get(key)
            .and_then(JsonValue::as_str)
            .ok_or_else(|| format!("missing {key}"))
    };
    for (k, v) in [
        ("codec_name", "h264"),
        ("pix_fmt", "yuv420p"),
        ("color_space", "bt709"),
        ("color_range", "tv"),
        ("color_primaries", "bt709"),
        ("color_transfer", "iec61966-2-1"),
    ] {
        if field(k)? != v {
            return Err(format!("unsupported {k}, expected {v}"));
        }
    }
    let count = field("nb_frames")?
        .parse::<usize>()
        .ok()
        .filter(|n| (1..=MAX_FRAMES).contains(n))
        .ok_or("expected 1 to 120 frames")?;
    if video.get("width").and_then(JsonValue::as_u32) != Some(size.0)
        || video.get("height").and_then(JsonValue::as_u32) != Some(size.1)
        || field("avg_frame_rate")? != format!("{fps}/1")
    {
        return Err("movie dimensions or frame rate mismatch".into());
    }
    let (num, den) = field("time_base")?.split_once('/').ok_or("bad time base")?;
    let ticks = den.parse::<u32>().map_err(|_| "bad time base")?;
    let scale = num
        .parse::<u32>()
        .ok()
        .and_then(|n| n.checked_mul(fps))
        .filter(|&n| n > 0)
        .ok_or("bad time base")?;
    if ticks == 0 || !ticks.is_multiple_of(scale) {
        return Err("expected an exact video frame clock".into());
    }
    let step = u64::from(ticks / scale);
    if video.get("duration_ts").and_then(JsonValue::as_u64) != Some(count as u64 * step) {
        return Err("unexpected video duration".into());
    }
    let raw = capture(
        Command::new(tool)
            .args([
                "-v",
                "error",
                "-protocol_whitelist",
                "file",
                "-f",
                "mov",
                "-threads",
                "1",
                "-select_streams",
                "v:0",
                "-show_entries",
                "frame=pts,duration,width,height,pix_fmt",
                "-of",
                "json",
                "-i",
            ])
            .arg(path),
        65536,
    )?;
    let parsed = parse_json(std::str::from_utf8(&raw).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    let frames = parsed
        .get("frames")
        .and_then(JsonValue::as_array)
        .ok_or("missing decoded frames")?;
    if frames.len() != count
        || !frames.iter().enumerate().all(|(i, f)| {
            f.get("pts").and_then(JsonValue::as_u64) == Some(i as u64 * step)
                && f.get("duration").and_then(JsonValue::as_u64) == Some(step)
                && f.get("width").and_then(JsonValue::as_u32) == Some(size.0)
                && f.get("height").and_then(JsonValue::as_u32) == Some(size.1)
                && f.get("pix_fmt").and_then(JsonValue::as_str) == Some("yuv420p")
        })
    {
        return Err("expected zero-based CFR picture sequence".into());
    }
    Ok(count)
}

impl Source {
    pub(crate) fn open(path: &Path, size: (u32, u32), fps: u32) -> Result<Self, String> {
        let path = std::path::absolute(path).map_err(|e| e.to_string())?;
        let hash = digest(&path)?;
        let frames = frame_count(&path, size, fps)?;
        Ok(Self {
            path,
            hash,
            frames,
            size,
        })
    }

    pub fn verify(&self) -> Result<(), String> {
        if digest(&self.path)? != self.hash {
            return Err("linked movie changed".into());
        }
        Ok(())
    }

    pub fn relink(&mut self, path: &Path) -> Result<(), String> {
        let path = std::path::absolute(path).map_err(|e| e.to_string())?;
        if digest(&path)? != self.hash {
            return Err("proxy digest mismatch".into());
        }
        self.path = path;
        Ok(())
    }

    pub(crate) fn decode(
        &self,
        filter: &str,
        frames: usize,
        length: usize,
    ) -> Result<Vec<u8>, String> {
        let exe = resolve_ffmpeg().map_err(|e| e.to_string())?;
        let mut input = Command::new(exe);
        input
            .args([
                "-v",
                "error",
                "-xerror",
                "-threads",
                "1",
                "-filter_threads",
                "1",
                "-protocol_whitelist",
                "file",
                "-f",
                "mov",
                "-noautorotate",
                "-i",
            ])
            .arg(&self.path)
            .args([
                "-map",
                "0:v:0",
                "-vf",
                filter,
                "-fps_mode",
                "passthrough",
                "-frames:v",
                &frames.to_string(),
                "-c:v",
                "rawvideo",
                "-threads",
                "1",
                "-pix_fmt",
                "yuv420p",
                "-f",
                "rawvideo",
                "pipe:1",
            ]);
        let bytes = capture(&mut input, length)?;
        self.verify()?;
        if bytes.len() != length {
            return Err("incomplete decoded picture".into());
        }
        Ok(bytes)
    }

    pub fn rgba(&self, index: u64) -> Result<Vec<u8>, String> {
        let (width, height) = self.size;
        let n = width as usize * height as usize;
        let mut raw = self.decode(&format!("select=eq(n\\,{index})"), 1, n + n / 2)?;
        let v = raw.split_off(n + n / 4);
        let u = raw.split_off(n);
        let frame = VideoFrame {
            width,
            height,
            y: raw,
            u,
            v,
            pts: index as i64,
        };
        yuv420_to_rgba8(&frame, YuvSpec::BT709_LIMITED).map_err(|e| e.to_string())
    }
}

pub(super) fn pair(
    paths: [&Path; 2],
    sizes: [(u32, u32); 2],
    fps: u32,
) -> Result<[Source; 2], String> {
    let full = Source::open(paths[0], sizes[0], fps)?;
    let proxy = Source::open(paths[1], sizes[1], fps)?;
    if full.frames != proxy.frames {
        return Err("proxy duration mismatch".into());
    }
    // A guard against attaching a different shot of the same duration. Not a
    // cryptographic equivalence test. Relinks must match the entire proxy hash.
    let signature =
        |s: &Source| s.decode("scale=8:8:flags=area", s.frames, s.frames * SIGNATURE_LEN);
    let a = signature(&full)?;
    let b = signature(&proxy)?;
    for (i, (x, y)) in a
        .as_chunks::<SIGNATURE_LEN>()
        .0
        .iter()
        .zip(b.as_chunks::<SIGNATURE_LEN>().0)
        .enumerate()
    {
        let mut total = 0;
        let mut peak = 0;
        for (&u, &v) in x.iter().zip(y) {
            total += usize::from(u.abs_diff(v));
            peak = peak.max(u.abs_diff(v));
        }
        if peak > 40 || total > 8 * SIGNATURE_LEN {
            return Err(format!("proxy picture mismatch at frame {i}"));
        }
    }
    Ok([full, proxy])
}
