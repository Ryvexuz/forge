//! Record a crash and play it back from any camera, then write an MP4 with FFmpeg.
//!
//! The replay stores node positions. The camera is chosen at playback, so the same recording
//! can be seen from more than one place. Frames are RGB and FFmpeg (`libx264`) encodes them.
//! An image editor, a timeline and generated sound are not in this change.

use crate::vec3::Vec3;
use std::process::Command;

/// Node positions at a fixed output step.
#[derive(Clone, Debug, PartialEq)]
pub struct Replay {
    pub dt: f64,
    pub frames: Vec<Vec<Vec3>>,
}

impl Replay {
    pub fn new(dt: f64) -> Result<Self, String> {
        if !(dt.is_finite() && dt > 0.0) {
            return Err("replay dt must be a finite number greater than 0".into());
        }
        Ok(Self {
            dt,
            frames: Vec::new(),
        })
    }

    pub fn push(&mut self, positions: &[Vec3]) -> Result<(), String> {
        if positions.is_empty() {
            return Err("a frame needs at least one node".into());
        }
        if let Some(first) = self.frames.first() {
            if positions.len() != first.len() {
                return Err(format!(
                    "frame has {} nodes, the replay has {}",
                    positions.len(),
                    first.len()
                ));
            }
        }
        if positions
            .iter()
            .any(|p| !(p.x.is_finite() && p.y.is_finite() && p.z.is_finite()))
        {
            return Err("a node position is not finite".into());
        }
        self.frames.push(positions.to_vec());
        Ok(())
    }

    pub fn frame(&self, i: usize) -> Option<&[Vec3]> {
        self.frames.get(i).map(Vec::as_slice)
    }

    pub fn duration(&self) -> f64 {
        self.frames.len() as f64 * self.dt
    }
}

/// A view onto a replay. Positions stay in the recording; only this changes between plays.
#[derive(Clone, Debug)]
pub struct Camera {
    pub eye: Vec3,
    pub target: Vec3,
    pub up: Vec3,
    pub width: u32,
    pub height: u32,
    pub fov_y_deg: f64,
}

impl Camera {
    pub fn new(
        eye: Vec3,
        target: Vec3,
        up: Vec3,
        width: u32,
        height: u32,
        fov_y_deg: f64,
    ) -> Result<Self, String> {
        if width < 2 || height < 2 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
            return Err("frame size must be even and at least 2".into());
        }
        if !(fov_y_deg > 1.0 && fov_y_deg < 179.0) {
            return Err("vertical field of view must be between 1 and 179 degrees".into());
        }
        let cam = Self {
            eye,
            target,
            up,
            width,
            height,
            fov_y_deg,
        };
        cam.basis()?;
        Ok(cam)
    }

    fn basis(&self) -> Result<(Vec3, Vec3, Vec3), String> {
        let forward = (self.target - self.eye)
            .try_normalize_scaled()
            .ok_or("the camera eye and target are the same point")?;
        let right = forward
            .cross(self.up)
            .try_normalize_scaled()
            .ok_or("the camera up axis is parallel to the view")?;
        let up = right.cross(forward);
        Ok((right, up, forward))
    }

    /// Pixel of a world point. `None` when it is behind the camera or the camera is degenerate.
    /// The origin of the pixel is the centre of the top-left pixel.
    pub fn project(&self, p: Vec3) -> Result<Option<(f64, f64)>, String> {
        let (right, up, forward) = self.basis()?;
        let d = p - self.eye;
        let z = d.dot(forward);
        if z.is_nan() || z <= 1.0e-9 {
            return Ok(None);
        }
        let x = d.dot(right);
        let y = d.dot(up);
        let fov = self.fov_y_deg.to_radians();
        let f = (self.height as f64 * 0.5) / (fov * 0.5).tan();
        let px = (self.width as f64 - 1.0) * 0.5 + x / z * f;
        let py = (self.height as f64 - 1.0) * 0.5 - y / z * f;
        Ok(Some((px, py)))
    }

    /// RGB frame, black background, a white 3×3 block on each point that lands in the frame.
    pub fn render(&self, points: &[Vec3]) -> Result<Vec<u8>, String> {
        let w = self.width as usize;
        let h = self.height as usize;
        let mut rgb = vec![0u8; w * h * 3];
        for p in points {
            let Some((px, py)) = self.project(*p)? else {
                continue;
            };
            let cx = px.round() as i32;
            let cy = py.round() as i32;
            for dy in -1..=1 {
                for dx in -1..=1 {
                    let x = cx + dx;
                    let y = cy + dy;
                    if x < 0 || y < 0 || x as usize >= w || y as usize >= h {
                        continue;
                    }
                    let i = (y as usize * w + x as usize) * 3;
                    rgb[i] = 255;
                    rgb[i + 1] = 255;
                    rgb[i + 2] = 255;
                }
            }
        }
        Ok(rgb)
    }
}

/// `libx264` MP4 of RGB frames. `frames` are tightly packed RGB, `width * height * 3` bytes each.
pub fn encode_mp4(
    frames: &[Vec<u8>],
    width: u32,
    height: u32,
    fps: u32,
) -> Result<Vec<u8>, String> {
    if frames.is_empty() {
        return Err("an mp4 needs at least one frame".into());
    }
    if fps == 0 {
        return Err("fps must be greater than 0".into());
    }
    let need = width as usize * height as usize * 3;
    if frames.iter().any(|f| f.len() != need) {
        return Err(format!("each frame must be {need} bytes"));
    }
    let mut raw = Vec::with_capacity(need * frames.len());
    for f in frames {
        raw.extend_from_slice(f);
    }
    let raw_path = temp_file("raw");
    let mp4_path = temp_file("mp4");
    let result = (|| {
        std::fs::write(&raw_path, &raw).map_err(|e| format!("writing the raw frames: {e}"))?;
        run_ffmpeg(&[
            "-y",
            "-loglevel",
            "error",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgb24",
            "-s",
            &format!("{width}x{height}"),
            "-r",
            &fps.to_string(),
            "-i",
            path_arg(&raw_path)?,
            "-frames:v",
            &frames.len().to_string(),
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-an",
            path_arg(&mp4_path)?,
        ])?;
        let mp4 = std::fs::read(&mp4_path).map_err(|e| format!("reading the mp4: {e}"))?;
        if mp4.len() < 32 || &mp4[4..8] != b"ftyp" {
            return Err("ffmpeg did not write an mp4".into());
        }
        Ok(mp4)
    })();
    let _ = std::fs::remove_file(&raw_path);
    let _ = std::fs::remove_file(&mp4_path);
    result
}

/// Decode an MP4 back to RGB frames of a known size, with FFmpeg.
pub fn decode_mp4(mp4: &[u8], width: u32, height: u32) -> Result<Vec<Vec<u8>>, String> {
    let mp4_path = temp_file("mp4");
    let raw_path = temp_file("raw");
    let result = (|| {
        std::fs::write(&mp4_path, mp4).map_err(|e| format!("writing the mp4: {e}"))?;
        run_ffmpeg(&[
            "-y",
            "-loglevel",
            "error",
            "-i",
            path_arg(&mp4_path)?,
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgb24",
            path_arg(&raw_path)?,
        ])?;
        let raw =
            std::fs::read(&raw_path).map_err(|e| format!("reading the decoded frames: {e}"))?;
        let need = width as usize * height as usize * 3;
        if need == 0 || raw.len() % need != 0 {
            return Err(format!(
                "decoded {} bytes, which is not a whole number of {width}x{height} frames",
                raw.len()
            ));
        }
        Ok(raw.chunks(need).map(|c| c.to_vec()).collect())
    })();
    let _ = std::fs::remove_file(&mp4_path);
    let _ = std::fs::remove_file(&raw_path);
    result
}

fn temp_file(ext: &str) -> std::path::PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!("crash-sim-{}-{nanos}.{ext}", std::process::id()))
}

fn path_arg(path: &std::path::Path) -> Result<&str, String> {
    path.to_str()
        .ok_or_else(|| "a temporary path is not utf-8".into())
}

fn run_ffmpeg(args: &[&str]) -> Result<(), String> {
    let out = Command::new("ffmpeg")
        .args(args)
        .output()
        .map_err(|e| format!("ffmpeg was not found on PATH: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("ffmpeg exited {}: {err}", out.status));
    }
    Ok(())
}

/// Canonical text. `parse_replay(write_replay(r))` equals `r`.
pub fn write_replay(replay: &Replay) -> String {
    let n = replay.frames.first().map(|f| f.len()).unwrap_or(0);
    let mut s = format!("rpl 1\ndt {}\nnodes {n}\n", replay.dt);
    for (i, frame) in replay.frames.iter().enumerate() {
        s.push_str(&format!("frame {i}"));
        for p in frame {
            s.push_str(&format!(" {} {} {}", p.x, p.y, p.z));
        }
        s.push('\n');
    }
    s
}

pub fn parse_replay(text: &str) -> Result<Replay, String> {
    if !text.ends_with('\n') {
        return Err("file must end with a newline".into());
    }
    let mut lines = text.lines();
    let header = lines.next().ok_or("empty file")?;
    if header != "rpl 1" {
        return Err(format!("expected `rpl 1`, got `{header}`"));
    }
    let dt_line = lines.next().ok_or("missing dt")?;
    let dt: f64 = dt_line
        .strip_prefix("dt ")
        .ok_or("expected `dt <seconds>`")?
        .parse()
        .map_err(|_| format!("`{dt_line}` is not a time step"))?;
    let mut replay = Replay::new(dt)?;
    let nodes_line = lines.next().ok_or("missing nodes")?;
    let nodes: usize = nodes_line
        .strip_prefix("nodes ")
        .ok_or("expected `nodes <count>`")?
        .parse()
        .map_err(|_| format!("`{nodes_line}` is not a node count"))?;
    for (n, line) in lines.enumerate() {
        let line_no = n + 4;
        let mut tok = line.split(' ');
        if tok.next() != Some("frame") {
            return Err(format!("line {line_no}: expected a frame"));
        }
        let idx: usize = tok
            .next()
            .ok_or_else(|| format!("line {line_no}: missing frame index"))?
            .parse()
            .map_err(|_| format!("line {line_no}: bad frame index"))?;
        if idx != replay.frames.len() {
            return Err(format!(
                "line {line_no}: expected frame {}",
                replay.frames.len()
            ));
        }
        let mut pos = Vec::with_capacity(nodes);
        for _ in 0..nodes {
            let x = num(tok.next(), line_no)?;
            let y = num(tok.next(), line_no)?;
            let z = num(tok.next(), line_no)?;
            pos.push(Vec3::new(x, y, z));
        }
        if tok.next().is_some() {
            return Err(format!("line {line_no}: extra tokens"));
        }
        replay.push(&pos)?;
    }
    if replay.frames.is_empty() {
        return Err("a replay needs at least one frame".into());
    }
    Ok(replay)
}

fn num(tok: Option<&str>, line: usize) -> Result<f64, String> {
    let tok = tok.ok_or_else(|| format!("line {line}: a position is missing a number"))?;
    let v: f64 = tok
        .parse()
        .map_err(|_| format!("line {line}: `{tok}` is not a number"))?;
    if !v.is_finite() {
        return Err(format!("line {line}: `{tok}` is not finite"));
    }
    Ok(v)
}
