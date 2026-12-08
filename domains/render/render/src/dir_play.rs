//! Plays a crash-sim `gltf-replay 1` directory.
//!
//! crash-sim writes `manifest.txt` and `frame_000000.gltf`, `frame_000001.gltf`, and so on.
//! A shorter run written into a directory that already held a longer one leaves the old
//! higher-numbered files on disk. This player opens only the frames named by `frames` in
//! the manifest. It does not open `frame_NNNNNN.gltf` past that count, and it does not
//! treat any other file in the directory as a frame.
//!
//! The picture is `Renderer::render_pbr` on each file's `load_gltf` primitives. The camera,
//! the light and the image size belong to the caller. The manifest does not store them.
//! The Lambert path (`Renderer::render`) is not used.

use std::fs;
use std::path::{Path, PathBuf};

use crate::framebuffer::{Framebuffer, FramebufferError};
use crate::gltf_load::load_gltf;
use crate::pbr::{AntiAlias, ImageLight, PbrLight, PbrObject, PbrScene};
use crate::raster::{Renderer, ShadowSettings};
use crate::Camera;

/// First line of `manifest.txt`. The same words crash-sim writes.
pub const GLTF_REPLAY_HEADER: &str = "gltf-replay 1";
/// Largest `frames` count. The same cap as crash-sim's exporter, including the pose at t = 0.
pub const GLTF_REPLAY_MAX_FRAMES: u32 = 2000;
/// Largest `nodes` count recorded in the manifest. Not re-counted from the mesh.
pub const GLTF_REPLAY_MAX_NODES: u32 = 100_000;
/// One `frame_NNNNNN.gltf` larger than this is refused before it is parsed.
pub const GLTF_REPLAY_MAX_FILE_BYTES: u64 = 32 * 1024 * 1024;
/// `frames * width * height` above this is refused before any framebuffer is allocated.
pub const GLTF_REPLAY_MAX_PIXELS: u64 = 120_000_000;

/// The five records in `manifest.txt`, in order.
#[derive(Clone, Debug, PartialEq)]
pub struct GltfManifest {
    pub dt: f64,
    pub frames: u32,
    pub nodes: u32,
    pub structure: String,
}

/// What the caller supplies. None of it is read from the directory.
pub struct GltfPlay<'a> {
    pub camera: &'a Camera,
    pub width: usize,
    pub height: usize,
    pub light: PbrLight,
    pub image: ImageLight,
    pub shadow: Option<ShadowSettings>,
    pub pcf_radius: u32,
    pub background_srgb: u32,
    pub exposure: f32,
    pub aa: AntiAlias,
}

/// One played directory. `frames[i]` is `frame_{i:06}.gltf`.
#[derive(Debug)]
pub struct PlayedGltf {
    pub manifest: GltfManifest,
    pub frames: Vec<Framebuffer>,
}

/// Why a directory was not played. A failure returns no pictures.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DirPlayError {
    /// The path is not a directory, or a listed file could not be read.
    Io(String),
    /// `manifest.txt` is not `gltf-replay 1` with the five records in order.
    Manifest(String),
    /// A frame index inside the manifest's count is missing or not a file.
    MissingFrame { index: u32 },
    /// A listed frame is over the file cap, or the pictures would be over the pixel cap.
    Limits(String),
    /// `load_gltf` refused a listed frame.
    Frame { index: u32, reason: String },
    /// `render_pbr` or the framebuffer refused the picture.
    Render(String),
}

impl std::fmt::Display for DirPlayError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DirPlayError::Io(s) => write!(f, "{s}"),
            DirPlayError::Manifest(s) => write!(f, "manifest: {s}"),
            DirPlayError::MissingFrame { index } => {
                write!(f, "missing frame {index} ({})", frame_name(*index))
            }
            DirPlayError::Limits(s) => write!(f, "limits: {s}"),
            DirPlayError::Frame { index, reason } => write!(f, "frame {index}: {reason}"),
            DirPlayError::Render(s) => write!(f, "render: {s}"),
        }
    }
}

impl std::error::Error for DirPlayError {}

/// `frame_000000.gltf` for index 0. Six digits, matching crash-sim's writer.
pub fn frame_name(index: u32) -> String {
    format!("frame_{index:06}.gltf")
}

/// Parses the manifest text. The file the exporter writes ends with a newline; a missing
/// final newline is accepted. A blank line, a carriage return, a record out of order, or
/// an extra record is an error.
pub fn parse_gltf_manifest(text: &str) -> Result<GltfManifest, DirPlayError> {
    if text.is_empty() {
        return Err(DirPlayError::Manifest("the file is empty".into()));
    }
    if text.contains('\r') {
        return Err(DirPlayError::Manifest(
            "a carriage return is not allowed".into(),
        ));
    }
    let body = text.strip_suffix('\n').unwrap_or(text);
    if body.is_empty() || body.ends_with('\n') {
        return Err(DirPlayError::Manifest("a blank line is not allowed".into()));
    }
    let lines: Vec<&str> = body.split('\n').collect();
    if lines.len() != 5 {
        return Err(DirPlayError::Manifest(format!(
            "expected 5 records, found {}",
            lines.len()
        )));
    }
    if lines[0] != GLTF_REPLAY_HEADER {
        return Err(DirPlayError::Manifest(format!(
            "the first record must be `{GLTF_REPLAY_HEADER}`"
        )));
    }
    let dt = field(lines[1], "dt")?;
    let frames = field(lines[2], "frames")?;
    let nodes = field(lines[3], "nodes")?;
    let structure = field(lines[4], "structure")?;
    let dt: f64 = dt
        .parse()
        .map_err(|_| DirPlayError::Manifest(format!("dt `{dt}` is not a number")))?;
    if !dt.is_finite() || dt <= 0.0 {
        return Err(DirPlayError::Manifest(
            "dt must be a finite number greater than 0".into(),
        ));
    }
    let frames = whole(frames, "frames")?;
    let nodes = whole(nodes, "nodes")?;
    if frames == 0 {
        return Err(DirPlayError::Manifest("frames must be at least 1".into()));
    }
    if frames > GLTF_REPLAY_MAX_FRAMES {
        return Err(DirPlayError::Manifest(format!(
            "frames {frames} is above {GLTF_REPLAY_MAX_FRAMES}"
        )));
    }
    if nodes == 0 {
        return Err(DirPlayError::Manifest("nodes must be at least 1".into()));
    }
    if nodes > GLTF_REPLAY_MAX_NODES {
        return Err(DirPlayError::Manifest(format!(
            "nodes {nodes} is above {GLTF_REPLAY_MAX_NODES}"
        )));
    }
    if !structure_token(structure) {
        return Err(DirPlayError::Manifest(format!(
            "structure `{structure}` is not a single token"
        )));
    }
    Ok(GltfManifest {
        dt,
        frames,
        nodes,
        structure: structure.to_string(),
    })
}

/// Loads each listed frame and draws it. A missing frame, a bad frame, or a render
/// error returns `Err` and no `PlayedGltf`. Files past `manifest.frames` are not opened.
pub fn play_gltf_directory(dir: &Path, play: &GltfPlay<'_>) -> Result<PlayedGltf, DirPlayError> {
    if !dir.is_dir() {
        return Err(DirPlayError::Io(format!(
            "{} is not a directory",
            dir.display()
        )));
    }
    let manifest_path = dir.join("manifest.txt");
    let text = read_text(&manifest_path)?;
    let manifest = parse_gltf_manifest(&text)?;
    let pixels = (manifest.frames as u64)
        .checked_mul(play.width as u64)
        .and_then(|n| n.checked_mul(play.height as u64))
        .ok_or_else(|| DirPlayError::Limits("the picture size overflows".into()))?;
    if pixels > GLTF_REPLAY_MAX_PIXELS {
        return Err(DirPlayError::Limits(format!(
            "{} frames at {}x{} is {pixels} pixels, above {GLTF_REPLAY_MAX_PIXELS}",
            manifest.frames, play.width, play.height
        )));
    }
    let mut loaded = Vec::with_capacity(manifest.frames as usize);
    for index in 0..manifest.frames {
        let path = dir.join(frame_name(index));
        let bytes = read_frame(&path, index)?;
        let prims = load_gltf(&bytes).map_err(|e| DirPlayError::Frame {
            index,
            reason: e.to_string(),
        })?;
        if prims.is_empty() {
            return Err(DirPlayError::Frame {
                index,
                reason: "the file has no triangle primitive".into(),
            });
        }
        loaded.push(prims);
    }
    let mut renderer = Renderer::new();
    let mut frames = Vec::with_capacity(loaded.len());
    for (index, prims) in loaded.iter().enumerate() {
        let objects: Vec<PbrObject<'_>> = prims
            .iter()
            .map(|p| PbrObject {
                mesh: &p.mesh,
                model: p.model,
                material: p.material.clone(),
                casts_shadow: play.shadow.is_some(),
            })
            .collect();
        let scene = PbrScene {
            objects: &objects,
            light: play.light,
            shadow: play.shadow,
            pcf_radius: play.pcf_radius,
            image: play.image.clone(),
            background_srgb: play.background_srgb,
            exposure: play.exposure,
            aa: play.aa,
        };
        let mut fb = Framebuffer::new(play.width, play.height).map_err(render_fb)?;
        renderer
            .render_pbr(&mut fb, play.camera, &scene)
            .map_err(|e| DirPlayError::Render(format!("frame {index}: {e}")))?;
        frames.push(fb);
    }
    Ok(PlayedGltf { manifest, frames })
}

fn field<'a>(line: &'a str, key: &str) -> Result<&'a str, DirPlayError> {
    let mut parts = line.split(' ');
    let got = parts.next().unwrap_or("");
    if got != key {
        return Err(DirPlayError::Manifest(format!(
            "expected `{key}`, found `{got}`"
        )));
    }
    let value = parts
        .next()
        .ok_or_else(|| DirPlayError::Manifest(format!("`{key}` has no value")))?;
    if value.is_empty() || parts.next().is_some() {
        return Err(DirPlayError::Manifest(format!("`{key}` must be one token")));
    }
    Ok(value)
}

fn whole(text: &str, key: &str) -> Result<u32, DirPlayError> {
    if text.starts_with('+') || text.starts_with('-') {
        return Err(DirPlayError::Manifest(format!(
            "`{key}` must be a whole number"
        )));
    }
    text.parse::<u32>()
        .map_err(|_| DirPlayError::Manifest(format!("`{key}` `{text}` is not a whole number")))
}

fn structure_token(s: &str) -> bool {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() => {}
        _ => return false,
    }
    s.len() <= 32 && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn read_text(path: &Path) -> Result<String, DirPlayError> {
    let bytes = read_capped(path, GLTF_REPLAY_MAX_FILE_BYTES, "manifest.txt")?;
    String::from_utf8(bytes).map_err(|_| DirPlayError::Manifest("manifest.txt is not UTF-8".into()))
}

fn read_frame(path: &Path, index: u32) -> Result<Vec<u8>, DirPlayError> {
    match fs::metadata(path) {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => {
            return Err(DirPlayError::Io(format!(
                "{} is not a file",
                path.display()
            )))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(DirPlayError::MissingFrame { index })
        }
        Err(e) => {
            return Err(DirPlayError::Io(format!(
                "cannot read {}: {e}",
                path.display()
            )))
        }
    }
    read_capped(path, GLTF_REPLAY_MAX_FILE_BYTES, &frame_name(index)).map_err(|e| match e {
        DirPlayError::Limits(s) => DirPlayError::Limits(s),
        other => other,
    })
}

fn read_capped(path: &Path, cap: u64, what: &str) -> Result<Vec<u8>, DirPlayError> {
    let meta = fs::metadata(path)
        .map_err(|e| DirPlayError::Io(format!("cannot read {}: {e}", path.display())))?;
    if meta.len() > cap {
        return Err(DirPlayError::Limits(format!(
            "{what} is {} bytes, above {cap}",
            meta.len()
        )));
    }
    fs::read(path).map_err(|e| DirPlayError::Io(format!("cannot read {}: {e}", path.display())))
}

fn render_fb(e: FramebufferError) -> DirPlayError {
    DirPlayError::Render(e.to_string())
}

/// Path of one listed frame. The example writes its PPM beside this name. Not opened here.
pub fn frame_path(dir: &Path, index: u32) -> PathBuf {
    dir.join(frame_name(index))
}
