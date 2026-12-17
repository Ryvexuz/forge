//! Record a crash and play it back from any camera, then write an MP4 with FFmpeg.
//!
//! The replay stores node positions. The camera is chosen at playback, so the same recording
//! can be seen from more than one place. Frames are RGB and FFmpeg (`libx264`) encodes them.
//! An image editor, a timeline and generated sound are not in this change.

use crash_sim_core::vec3::Vec3;
use mediaio::ffmpeg_native::{demux_decode_yuv420_from_file, encode_mux_yuv420_to_file, EncodeConfig};
use mediaio::codec::{CodecId, VideoCodec, VideoStreamConfig};
use mediaio::container::Demuxer;
use mediaio::limits::DecodeLimits;
use mediaio::pipeline::{MediaStreamWriter, VideoStreamReader};
use mediaio::video::VideoFrame;
use mediaio::yuv::{rgb_to_yuv_bt709_limited, yuv_bt709_limited_pixel};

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
        if let Some(first) = self.frames.first()
            && positions.len() != first.len() {
                return Err(format!(
                    "frame has {} nodes, the replay has {}",
                    positions.len(),
                    first.len()
                ));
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
/// Encode RGB24 frames (each `width * height * 3` bytes) into an H.264 MP4 byte stream
/// in-process via staged LGPL FFmpeg (`mediaio::ffmpeg_native`, `libopenh264`).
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
    if width == 0 || height == 0 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
        return Err(format!("YUV420p encode requires even non-zero dimensions, got {width}x{height}"));
    }
    let need = width as usize * height as usize * 3;
    if frames.iter().any(|f| f.len() != need) {
        return Err(format!("each frame must be {need} bytes"));
    }
    let yuv_frames: Vec<VideoFrame> = frames
        .iter()
        .enumerate()
        .map(|(pts, rgb)| rgb_to_yuv420_frame(rgb, width, height, pts as i64))
        .collect();
    let mp4_path = temp_file("mp4");
    let cfg = EncodeConfig {
        codec_name: "libopenh264".into(),
        container_format: Some("mp4".into()),
        fps,
        gop_size: 1,
    };
    let result = (|| {
        encode_mux_yuv420_to_file(&yuv_frames, &mp4_path, &cfg)
            .map_err(|e| format!("mediaio ffmpeg encode failed: {e}"))?;
        let mp4 = std::fs::read(&mp4_path).map_err(|e| format!("reading the mp4: {e}"))?;
        if mp4.len() < 32 || &mp4[4..8] != b"ftyp" {
            return Err("ffmpeg_native did not write an mp4".into());
        }
        Ok(mp4)
    })();
    let _ = std::fs::remove_file(&mp4_path);
    result
}

/// Decode an MP4 back to RGB frames of a known size via staged LGPL FFmpeg (`mediaio::ffmpeg_native`).
pub fn decode_mp4(mp4: &[u8], width: u32, height: u32) -> Result<Vec<Vec<u8>>, String> {
    if width == 0 || height == 0 {
        return Err(format!("invalid target dimensions {width}x{height}"));
    }
    let mp4_path = temp_file("mp4");
    let result = (|| {
        std::fs::write(&mp4_path, mp4).map_err(|e| format!("writing the mp4: {e}"))?;
        let frames = demux_decode_yuv420_from_file(&mp4_path, &DecodeLimits::standard_4k())
            .map_err(|e| format!("mediaio ffmpeg decode failed: {e}"))?;
        let mut out = Vec::with_capacity(frames.len());
        for fr in &frames {
            if fr.width != width || fr.height != height {
                return Err(format!(
                    "decoded frame dimensions {}x{} do not match expected {width}x{height}",
                    fr.width, fr.height
                ));
            }
            out.push(yuv420_frame_to_rgb(fr));
        }
        Ok(out)
    })();
    let _ = std::fs::remove_file(&mp4_path);
    result
}

/// In-process container summary of an encoded replay video (no `ffprobe` on `PATH`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VideoContainerProbe {
    /// FFmpeg demuxer name, e.g. `"matroska,webm"` or `"mov,mp4,m4a,3gp,3g2,mj2"`.
    pub format_name: String,
    /// Video codec name, e.g. `"ffv1"` or `"h264"`.
    pub codec: String,
    /// Stored (coded) picture width.
    pub width: u32,
    /// Stored (coded) picture height. FFV1 replays from [`encode_ffv1_mkv`] store three stacked
    /// RGB planes, so this is three times the replay height (rounded up to even).
    pub height: u32,
    /// Number of video packets (frames) in the container, counted by demuxing.
    pub frame_count: u64,
    /// Container duration in microseconds, if known.
    pub duration_us: Option<i64>,
}

/// Encode RGB24 frames (each `width * height * 3` bytes) losslessly as FFV1 in Matroska.
///
/// FFV1 is royalty-free and always available in the staged LGPL FFmpeg. mediaio's codec layer
/// carries 8-bit YUV 4:2:0 pictures, and 4:2:0 chroma subsampling cannot hold RGB exactly, so
/// each replay frame is stored as one picture whose luma holds the R, G and B planes stacked top
/// to bottom (chroma fixed at 128). The picture is `width x (3 * height)`, each side rounded up
/// to even as YUV 4:2:0 requires (padding is zero). FFV1 is lossless, so [`decode_video_auto`]
/// returns the exact input bytes.
pub fn encode_ffv1_mkv(
    frames: &[Vec<u8>],
    width: u32,
    height: u32,
    fps: u32,
) -> Result<Vec<u8>, String> {
    if frames.is_empty() {
        return Err("an FFV1 replay needs at least one frame".into());
    }
    if fps == 0 {
        return Err("fps must be greater than 0".into());
    }
    if width == 0 || height == 0 {
        return Err(format!("invalid frame dimensions {width}x{height}"));
    }
    let (stored_width, stored_height) = planar_rgb_dimensions(width, height)
        .ok_or_else(|| format!("frame size {width}x{height} is too large"))?;
    let need = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(3))
        .ok_or_else(|| format!("frame size {width}x{height} is too large"))?;
    if let Some(i) = frames.iter().position(|f| f.len() != need) {
        return Err(format!("frame {i} must be {need} bytes"));
    }
    let cfg = VideoStreamConfig::encode(VideoCodec::Ffv1, stored_width, stored_height, fps);
    let dir = PrivateTempDir::new()?;
    let path = dir.path().join("replay.mkv");
    (|| {
        let mut writer = MediaStreamWriter::create(&path, Some("matroska"), Some(&cfg), None)
            .map_err(|e| format!("opening the FFV1 writer: {e}"))?;
        let mut picture = planar_rgb_picture(stored_width, stored_height);
        for (i, rgb) in frames.iter().enumerate() {
            pack_rgb_planes(rgb, width, height, &mut picture);
            picture.pts = i as i64;
            writer
                .write_video_frame(&picture)
                .map_err(|e| format!("FFV1 encode of frame {i} failed: {e}"))?;
        }
        writer
            .finish()
            .map_err(|e| format!("finishing the FFV1 replay: {e}"))?;
        std::fs::read(&path).map_err(|e| format!("reading the mkv: {e}"))
    })()
}

/// Probe an encoded replay video in-process via `mediaio::container` (no `ffprobe` on `PATH`).
pub fn probe_video_container(bytes: &[u8]) -> Result<VideoContainerProbe, String> {
    let limits = DecodeLimits::standard_4k();
    with_temp_media(bytes, &limits, |path| {
        let mut demuxer =
            Demuxer::open(path, &limits).map_err(|e| format!("opening the container: {e}"))?;
        let info = demuxer.info().clone();
        let track = info
            .first_video()
            .ok_or_else(|| "the container has no video track".to_string())?;
        let mut frame_count = 0_u64;
        while let Some(pkt) = demuxer
            .next_packet()
            .map_err(|e| format!("demuxing: {e}"))?
        {
            if pkt.stream_index == track.stream_index {
                frame_count += 1;
            }
        }
        Ok(VideoContainerProbe {
            format_name: info.format_name.clone(),
            codec: track.codec.as_str().to_string(),
            width: track.width.unwrap_or(0),
            height: track.height.unwrap_or(0),
            frame_count,
            duration_us: info.duration_us,
        })
    })
}

/// Decode any supported replay video back to RGB24 frames of a known size, choosing the
/// container, codec and backend automatically (`mediaio::pipeline`, hardware-first).
///
/// FFV1 pictures with the stacked-plane size [`encode_ffv1_mkv`] writes for `width x height`
/// decode losslessly from their RGB planes. Pictures of exactly `width x height` (e.g. [`encode_mp4`]
/// output) are converted from BT.709 limited-range YUV 4:2:0.
///
/// Uses [`DecodeLimits::standard_4k`]; see [`decode_video_auto_with_limits`].
pub fn decode_video_auto(bytes: &[u8], width: u32, height: u32) -> Result<Vec<Vec<u8>>, String> {
    decode_video_auto_with_limits(bytes, width, height, &DecodeLimits::standard_4k())
}

/// [`decode_video_auto`] under explicit `limits`. Besides the per-file and per-frame limits the
/// container and decoders enforce, the total RGB24 output returned is capped at
/// `limits.max_bytes`, so a small container of many cheap (e.g. skip) frames cannot exhaust memory.
pub fn decode_video_auto_with_limits(
    bytes: &[u8],
    width: u32,
    height: u32,
    limits: &DecodeLimits,
) -> Result<Vec<Vec<u8>>, String> {
    if width == 0 || height == 0 {
        return Err(format!("invalid target dimensions {width}x{height}"));
    }
    let frame_bytes = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(3))
        .ok_or_else(|| format!("frame size {width}x{height} is too large"))?;
    with_temp_media(bytes, limits, |path| {
        let mut reader = VideoStreamReader::open(path, limits)
            .map_err(|e| format!("opening the replay video: {e}"))?;
        let planar = planar_rgb_dimensions(width, height);
        let planar_rgb = reader.track().codec == CodecId::Video(VideoCodec::Ffv1)
            && planar == Some((reader.config().width, reader.config().height));
        let mut frame = planar_rgb_picture(0, 0);
        let mut out = Vec::new();
        let mut total = 0_usize;
        while reader
            .read_frame_into(&mut frame)
            .map_err(|e| format!("decoding frame {}: {e}", out.len()))?
        {
            total = total
                .checked_add(frame_bytes)
                .filter(|&t| t <= limits.max_bytes)
                .ok_or_else(|| {
                    format!(
                        "decoded output exceeds DecodeLimits max_bytes {} at frame {}",
                        limits.max_bytes,
                        out.len()
                    )
                })?;
            if planar_rgb {
                if planar != Some((frame.width, frame.height)) {
                    return Err(format!(
                        "decoded FFV1 picture {}x{} does not match the {width}x{height} plane layout",
                        frame.width, frame.height
                    ));
                }
                out.push(unpack_rgb_planes(&frame, width, height));
            } else {
                if frame.width != width || frame.height != height {
                    return Err(format!(
                        "decoded frame dimensions {}x{} do not match expected {width}x{height}",
                        frame.width, frame.height
                    ));
                }
                out.push(yuv420_frame_to_rgb(&frame));
            }
        }
        Ok(out)
    })
}

fn planar_rgb_picture(width: u32, stored_height: u32) -> VideoFrame {
    let (cw, ch) = VideoFrame::chroma_dimensions(width, stored_height);
    VideoFrame {
        width,
        height: stored_height,
        y: vec![0; width as usize * stored_height as usize],
        u: vec![128; cw as usize * ch as usize],
        v: vec![128; cw as usize * ch as usize],
        pts: 0,
    }
}

/// Stored FFV1 picture size for a `width x height` RGB replay: three stacked planes, each side
/// rounded up to even. `None` on overflow.
fn planar_rgb_dimensions(width: u32, height: u32) -> Option<(u32, u32)> {
    let w = width.checked_add(width & 1)?;
    let h = height.checked_mul(3)?;
    Some((w, h.checked_add(h & 1)?))
}

/// Writes interleaved RGB24 into the luma plane as stacked R, G, B planes of `height` rows each
/// (row stride `picture.width`).
fn pack_rgb_planes(rgb: &[u8], width: u32, height: u32, picture: &mut VideoFrame) {
    let (w, h, stride) = (width as usize, height as usize, picture.width as usize);
    for (i, px) in rgb.as_chunks::<3>().0.iter().enumerate() {
        let (row, col) = (i / w, i % w);
        for (c, &value) in px.iter().enumerate() {
            picture.y[(c * h + row) * stride + col] = value;
        }
    }
}

fn unpack_rgb_planes(picture: &VideoFrame, width: u32, height: u32) -> Vec<u8> {
    let (w, h, stride) = (width as usize, height as usize, picture.width as usize);
    let mut rgb = Vec::with_capacity(w * h * 3);
    for row in 0..h {
        for col in 0..w {
            for c in 0..3 {
                rgb.push(picture.y[(c * h + row) * stride + col]);
            }
        }
    }
    rgb
}

/// Writes `bytes` (at most `limits.max_bytes`) to a new file in a [`PrivateTempDir`], runs `f`
/// on its path, and removes the directory.
fn with_temp_media<T>(
    bytes: &[u8],
    limits: &DecodeLimits,
    f: impl FnOnce(&std::path::Path) -> Result<T, String>,
) -> Result<T, String> {
    if bytes.is_empty() {
        return Err("the video byte stream is empty".into());
    }
    if bytes.len() > limits.max_bytes {
        return Err(format!(
            "video byte stream of {} bytes exceeds DecodeLimits max_bytes {}",
            bytes.len(),
            limits.max_bytes
        ));
    }
    let dir = PrivateTempDir::new()?;
    let path = dir.path().join("input.media");
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(|e| format!("creating the temp video: {e}"))?;
    std::io::Write::write_all(&mut file, bytes).map_err(|e| format!("writing the video: {e}"))?;
    drop(file);
    f(&path)
}

/// A freshly created, owner-only (`0700` on Unix) directory under the system temp dir, removed
/// on drop. Creation fails rather than reusing anything already at the name (including a
/// symlink), so files inside cannot be redirected by other local users.
struct PrivateTempDir(std::path::PathBuf);

impl PrivateTempDir {
    fn new() -> Result<Self, String> {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        #[cfg(unix)]
        let builder = {
            let mut b = std::fs::DirBuilder::new();
            std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
            b
        };
        // Windows: the per-user %TEMP% already carries an owner-only ACL.
        #[cfg(not(unix))]
        let builder = std::fs::DirBuilder::new();
        let base = std::env::temp_dir();
        for _ in 0..64 {
            let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let path = base.join(format!("crash-sim-{}-{seq}-{nanos}", std::process::id()));
            match builder.create(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(format!("creating a private temp dir: {e}")),
            }
        }
        Err("could not create a unique private temp dir".into())
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for PrivateTempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn rgb_to_yuv420_frame(rgb: &[u8], width: u32, height: u32, pts: i64) -> VideoFrame {
    let w = width as usize;
    let h = height as usize;
    let (cw, ch) = VideoFrame::chroma_dimensions(width, height);
    let cw = cw as usize;
    let ch = ch as usize;
    let mut y = vec![0u8; w * h];
    let mut u = vec![0u8; cw * ch];
    let mut v = vec![0u8; cw * ch];
    for row in 0..h {
        for col in 0..w {
            let idx = (row * w + col) * 3;
            let (yy, cb, cr) = rgb_to_yuv_bt709_limited(rgb[idx], rgb[idx + 1], rgb[idx + 2]);
            y[row * w + col] = yy;
            if row % 2 == 0 && col % 2 == 0 {
                let cidx = (row / 2) * cw + (col / 2);
                u[cidx] = cb;
                v[cidx] = cr;
            }
        }
    }
    VideoFrame {
        width,
        height,
        y,
        u,
        v,
        pts,
    }
}

fn yuv420_frame_to_rgb(fr: &VideoFrame) -> Vec<u8> {
    let w = fr.width as usize;
    let h = fr.height as usize;
    let cw = fr.width.div_ceil(2) as usize;
    let mut rgb = Vec::with_capacity(w * h * 3);
    for row in 0..h {
        for col in 0..w {
            let y = fr.y[row * w + col];
            let cidx = (row / 2) * cw + (col / 2);
            let [r, g, b, _] = yuv_bt709_limited_pixel(y, fr.u[cidx], fr.v[cidx]);
            rgb.push(r);
            rgb.push(g);
            rgb.push(b);
        }
    }
    rgb
}

fn temp_file(ext: &str) -> std::path::PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!("crash-sim-{}-{nanos}.{ext}", std::process::id()))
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

#[cfg(test)]
mod temp_media_tests {
    use super::{DecodeLimits, PrivateTempDir, with_temp_media};

    #[test]
    fn private_temp_dir_is_owner_only_fresh_and_removed() {
        let dir = PrivateTempDir::new().expect("private dir");
        let path = dir.path().to_path_buf();
        let meta = std::fs::symlink_metadata(&path).expect("stat");
        assert!(meta.is_dir() && !meta.file_type().is_symlink());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(meta.permissions().mode() & 0o777, 0o700);
        }
        let other = PrivateTempDir::new().expect("second dir");
        assert_ne!(other.path(), path);
        drop(dir);
        assert!(!path.exists(), "dir not removed on drop");
    }

    #[test]
    fn with_temp_media_writes_a_new_private_file_and_cleans_up() {
        let limits = DecodeLimits::standard_4k();
        let mut seen = None;
        let got = with_temp_media(b"payload", &limits, |p| {
            seen = Some(p.to_path_buf());
            assert!(
                !std::fs::symlink_metadata(p)
                    .unwrap()
                    .file_type()
                    .is_symlink()
            );
            std::fs::read(p).map_err(|e| e.to_string())
        })
        .expect("temp media");
        assert_eq!(got, b"payload");
        let p = seen.unwrap();
        assert!(
            !p.exists() && !p.parent().unwrap().exists(),
            "temp media left behind"
        );

        let mut tiny = limits;
        tiny.max_bytes = 3;
        let err = with_temp_media(b"payload", &tiny, |_| -> Result<(), String> {
            panic!("must not run for oversized input")
        })
        .expect_err("oversized");
        assert!(err.contains("max_bytes"), "{err}");
    }
}
