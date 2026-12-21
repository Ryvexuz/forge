#![allow(dead_code)]
//! Shared bridge helpers: name and output-directory validation, atomic writes,
//! JSON strings via `foundation::json`, and a small RGBA plot canvas.

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use foundation::json::{self, JsonValue};

/// Default maximum byte length for validated bridge names.
pub const MAX_NAME_LEN: usize = 64;

/// Maximum byte length allowed for individual path segments inside `resolve_child_path`.
const MAX_PATH_SEGMENT_LEN: usize = 255;

/// Upper bound on temp-name collision retries during atomic write creation.
const MAX_TEMP_ATTEMPTS: usize = 32;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Error returned by shared bridge utility helpers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BridgeSupportError {
    /// A bridge or file name failed portability or safety validation.
    InvalidName(String),
    /// An output directory or child path failed containment or symlink validation.
    InvalidPath(String),
    /// A filesystem or encoding operation failed.
    Io(String),
    /// A caller supplied invalid parameters (for example, zero image dimensions).
    InvalidArgument(String),
}

impl fmt::Display for BridgeSupportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidName(msg) => write!(f, "invalid name: {msg}"),
            Self::InvalidPath(msg) => write!(f, "invalid path: {msg}"),
            Self::Io(msg) => write!(f, "io error: {msg}"),
            Self::InvalidArgument(msg) => write!(f, "invalid argument: {msg}"),
        }
    }
}

impl std::error::Error for BridgeSupportError {}

/// Convenience result alias for bridge support helpers.
pub type BridgeSupportResult<T> = Result<T, BridgeSupportError>;

// ---------------------------------------------------------------------------
// 1. Name validation
// ---------------------------------------------------------------------------

/// Returns `true` when `name` matches a reserved Windows DOS device name
/// (`CON`, `PRN`, `AUX`, `NUL`, `COM1`..`COM9`, `LPT1`..`LPT9`),
/// case-insensitively, including forms with extensions (such as `CON.txt`) or
/// trailing dots/spaces (such as `NUL. ` or `com1 .json`).
#[must_use]
pub fn is_windows_reserved_name(name: &str) -> bool {
    let trimmed = name.trim_end_matches(['.', ' ']);
    if trimmed.is_empty() {
        return false;
    }
    let stem = trimmed
        .split('.')
        .next()
        .unwrap_or(trimmed)
        .trim_end_matches(' ');
    let upper = stem.to_ascii_uppercase();
    if matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL") {
        return true;
    }
    for prefix in ["COM", "LPT"] {
        if let Some(rest) = upper.strip_prefix(prefix)
            && rest.len() == 1
            && matches!(rest.as_bytes()[0], b'1'..=b'9')
        {
            return true;
        }
    }
    false
}

/// Validates a bridge name or single filename segment with [`MAX_NAME_LEN`].
pub fn validate_name(name: &str) -> BridgeSupportResult<()> {
    validate_name_with_max_len(name, MAX_NAME_LEN)
}

/// Validates a bridge name or single filename segment against a custom maximum byte length.
///
/// Rejects:
/// - empty names or names exceeding `max_len` bytes,
/// - path separators (`/`, `\`),
/// - traversal or dot-only names (`.`, `..`, any `..` substring, leading `.`),
/// - trailing dots or spaces (`.` or `' '`),
/// - control characters including NUL,
/// - Windows reserved device names (see [`is_windows_reserved_name`]).
pub fn validate_name_with_max_len(name: &str, max_len: usize) -> BridgeSupportResult<()> {
    if name.is_empty() || name.len() > max_len {
        return Err(BridgeSupportError::InvalidName(format!(
            "length {} must be in 1..={max_len}",
            name.len()
        )));
    }
    if name.chars().any(char::is_control) {
        return Err(BridgeSupportError::InvalidName(format!(
            "{name:?} must not contain control characters"
        )));
    }
    if name.contains('/') || name.contains('\\') {
        return Err(BridgeSupportError::InvalidName(format!(
            "{name:?} must not contain path separators"
        )));
    }
    if name == "." || name == ".." || name.contains("..") {
        return Err(BridgeSupportError::InvalidName(format!(
            "{name:?} must not contain traversal segments"
        )));
    }
    if name.starts_with('.') {
        return Err(BridgeSupportError::InvalidName(format!(
            "{name:?} must not start with '.'"
        )));
    }
    if name.ends_with('.') || name.ends_with(' ') {
        return Err(BridgeSupportError::InvalidName(format!(
            "{name:?} must not end with '.' or ' '"
        )));
    }
    if is_windows_reserved_name(name) {
        return Err(BridgeSupportError::InvalidName(format!(
            "{name:?} is a reserved Windows device name"
        )));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// 2. Output-directory and child-path validation
// ---------------------------------------------------------------------------

/// Lexically normalizes a path without invoking `canonicalize` (avoiding
/// Windows `\\?\` prefix issues), rejecting empty paths, control characters,
/// and parent-directory traversal (`..`).
fn normalize_no_parent(path: &Path, label: &str) -> BridgeSupportResult<PathBuf> {
    let raw = path.to_string_lossy();
    if raw.is_empty() {
        return Err(BridgeSupportError::InvalidPath(format!(
            "{label} must not be empty"
        )));
    }
    if raw.chars().any(char::is_control) {
        return Err(BridgeSupportError::InvalidPath(format!(
            "{label} must not contain control characters"
        )));
    }
    let mut normalized = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::ParentDir => {
                return Err(BridgeSupportError::InvalidPath(format!(
                    "{label} {} must not contain '..'",
                    path.display()
                )));
            }
            Component::CurDir => {
                if normalized.as_os_str().is_empty() {
                    normalized.push(comp);
                }
            }
            other => normalized.push(other),
        }
    }
    if normalized.as_os_str().is_empty() {
        return Err(BridgeSupportError::InvalidPath(format!(
            "{label} resolved to an empty path"
        )));
    }
    Ok(normalized)
}

/// Inspects `path` without following symlinks.
///
/// Returns `Ok(None)` when absent, `Err(InvalidPath)` when `path` is a symlink,
/// and `Ok(Some(metadata))` otherwise.
fn symlink_metadata_checked(path: &Path) -> BridgeSupportResult<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if is_metadata_symlink(&meta) {
                return Err(BridgeSupportError::InvalidPath(format!(
                    "refusing symlink at {}",
                    path.display()
                )));
            }
            Ok(Some(meta))
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(BridgeSupportError::Io(format!(
            "stat {}: {err}",
            path.display()
        ))),
    }
}

#[cfg(unix)]
fn is_metadata_symlink(meta: &fs::Metadata) -> bool {
    meta.file_type().is_symlink()
}

#[cfg(not(unix))]
fn is_metadata_symlink(meta: &fs::Metadata) -> bool {
    meta.file_type().is_symlink()
}

fn check_existing_dir_prefixes(normalized: &Path) -> BridgeSupportResult<()> {
    let mut prefix = PathBuf::new();
    for comp in normalized.components() {
        prefix.push(comp);
        if matches!(comp, Component::RootDir | Component::Prefix(_)) {
            continue;
        }
        match symlink_metadata_checked(&prefix)? {
            Some(meta) if !meta.is_dir() => {
                return Err(BridgeSupportError::InvalidPath(format!(
                    "{} exists and is not a directory",
                    prefix.display()
                )));
            }
            Some(_) => {}
            None => break,
        }
    }
    Ok(())
}

/// Validates `out_dir` without creating it.
///
/// Rejects empty paths, control characters, `..` traversal, symlinked
/// prefixes, and existing non-directory prefixes. Returns the lexically
/// normalized path.
pub fn validate_output_dir(out_dir: &Path) -> BridgeSupportResult<PathBuf> {
    let normalized = normalize_no_parent(out_dir, "output directory")?;
    check_existing_dir_prefixes(&normalized)?;
    Ok(normalized)
}

/// Validates `out_dir`, creating any missing directories safely without
/// traversing symlinks, and returns the lexically normalized directory path.
pub fn ensure_output_dir(out_dir: &Path) -> BridgeSupportResult<PathBuf> {
    let normalized = validate_output_dir(out_dir)?;

    let mut prefix = PathBuf::new();
    for comp in normalized.components() {
        prefix.push(comp);
        if matches!(comp, Component::RootDir | Component::Prefix(_)) {
            continue;
        }
        match symlink_metadata_checked(&prefix)? {
            Some(meta) if meta.is_dir() => continue,
            Some(_) => {
                return Err(BridgeSupportError::InvalidPath(format!(
                    "{} exists and is not a directory",
                    prefix.display()
                )));
            }
            None => {
                if let Err(err) = fs::create_dir(&prefix)
                    && err.kind() != io::ErrorKind::AlreadyExists
                {
                    return Err(BridgeSupportError::Io(format!(
                        "create directory {}: {err}",
                        prefix.display()
                    )));
                }
                match symlink_metadata_checked(&prefix)? {
                    Some(meta) if meta.is_dir() => {}
                    Some(_) => {
                        return Err(BridgeSupportError::InvalidPath(format!(
                            "{} exists and is not a directory",
                            prefix.display()
                        )));
                    }
                    None => {
                        return Err(BridgeSupportError::Io(format!(
                            "directory {} disappeared after creation",
                            prefix.display()
                        )));
                    }
                }
            }
        }
    }

    Ok(normalized)
}

/// Resolves a relative child path strictly inside a validated `base_dir`.
///
/// Rejects absolute paths, `..` traversal, empty/`.`-only relative paths,
/// unsafe segment names (including Windows reserved names and backslashes),
/// and any existing symlink along the resolved prefix.
pub fn resolve_child_path(base_dir: &Path, relative_child: &Path) -> BridgeSupportResult<PathBuf> {
    let norm_base = validate_output_dir(base_dir)?;
    let raw_child = relative_child.to_string_lossy();
    if raw_child.is_empty() {
        return Err(BridgeSupportError::InvalidPath(
            "child path must not be empty".to_string(),
        ));
    }
    if raw_child.chars().any(char::is_control) {
        return Err(BridgeSupportError::InvalidPath(
            "child path must not contain control characters".to_string(),
        ));
    }
    if relative_child.is_absolute() {
        return Err(BridgeSupportError::InvalidPath(format!(
            "child path {} must be relative",
            relative_child.display()
        )));
    }

    let mut segments = Vec::new();
    for comp in relative_child.components() {
        match comp {
            Component::Normal(seg) => {
                let seg_str = seg.to_str().ok_or_else(|| {
                    BridgeSupportError::InvalidPath(format!(
                        "child path segment in {} is not valid UTF-8",
                        relative_child.display()
                    ))
                })?;
                validate_name_with_max_len(seg_str, MAX_PATH_SEGMENT_LEN)?;
                segments.push(seg_str);
            }
            Component::CurDir => continue,
            Component::ParentDir => {
                return Err(BridgeSupportError::InvalidPath(format!(
                    "child path {} must not contain '..'",
                    relative_child.display()
                )));
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(BridgeSupportError::InvalidPath(format!(
                    "child path {} must be relative",
                    relative_child.display()
                )));
            }
        }
    }
    if segments.is_empty() {
        return Err(BridgeSupportError::InvalidPath(format!(
            "child path {} must refer to a path strictly inside {}",
            relative_child.display(),
            norm_base.display()
        )));
    }

    let mut resolved = norm_base.clone();
    let last_index = segments.len() - 1;
    for (idx, seg) in segments.into_iter().enumerate() {
        resolved.push(seg);
        if let Some(meta) = symlink_metadata_checked(&resolved)?
            && idx < last_index
            && !meta.is_dir()
        {
            return Err(BridgeSupportError::InvalidPath(format!(
                "intermediate path {} exists and is not a directory",
                resolved.display()
            )));
        }
    }

    if !resolved.starts_with(&norm_base) || resolved == norm_base {
        return Err(BridgeSupportError::InvalidPath(format!(
            "resolved path {} escapes {}",
            resolved.display(),
            norm_base.display()
        )));
    }

    Ok(resolved)
}

// ---------------------------------------------------------------------------
// 3. Atomic file write
// ---------------------------------------------------------------------------

struct TempFileGuard {
    path: PathBuf,
    active: bool,
}

impl TempFileGuard {
    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn create_unique_temp_sibling(dest: &Path, parent: &Path) -> BridgeSupportResult<(PathBuf, File)> {
    let raw_stem = dest
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("bridge");
    let stem: String = raw_stem.chars().take(32).collect();
    let pid = std::process::id();

    for _ in 0..MAX_TEMP_ATTEMPTS {
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(".{stem}.{pid}.{seq}.tmp"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => return Ok((candidate, file)),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(BridgeSupportError::Io(format!(
                    "create temp file {}: {err}",
                    candidate.display()
                )));
            }
        }
    }

    Err(BridgeSupportError::Io(format!(
        "failed to create unique temp file next to {} after {MAX_TEMP_ATTEMPTS} attempts",
        dest.display()
    )))
}

/// Atomically writes `bytes` to `dest` via a unique sibling temporary file and
/// rename, cleaning up the temporary file on any error.
pub fn atomic_write(dest: &Path, bytes: &[u8]) -> BridgeSupportResult<()> {
    atomic_write_with(dest, |file| file.write_all(bytes))
}

/// Atomically writes to `dest` using `writer` against a unique sibling
/// temporary file, flushing and syncing before renaming into place.
///
/// If `writer`, `sync_all`, or `rename` fails, the temporary file is removed
/// and any existing file at `dest` is left untouched.
pub fn atomic_write_with<F>(dest: &Path, writer: F) -> BridgeSupportResult<()>
where
    F: FnOnce(&mut File) -> io::Result<()>,
{
    if dest.as_os_str().is_empty() {
        return Err(BridgeSupportError::InvalidPath(
            "destination path must not be empty".to_string(),
        ));
    }
    if dest.file_name().is_none() {
        return Err(BridgeSupportError::InvalidPath(format!(
            "destination {} must name a file",
            dest.display()
        )));
    }

    let parent = match dest.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let norm_parent = validate_output_dir(parent)?;
    match symlink_metadata_checked(&norm_parent)? {
        Some(meta) if meta.is_dir() => {}
        Some(_) => {
            return Err(BridgeSupportError::InvalidPath(format!(
                "parent {} is not a directory",
                norm_parent.display()
            )));
        }
        None => {
            return Err(BridgeSupportError::Io(format!(
                "parent directory {} does not exist",
                norm_parent.display()
            )));
        }
    }

    if let Some(meta) = symlink_metadata_checked(dest)?
        && meta.is_dir()
    {
        return Err(BridgeSupportError::InvalidPath(format!(
            "destination {} is a directory",
            dest.display()
        )));
    }

    let (tmp_path, mut file) = create_unique_temp_sibling(dest, &norm_parent)?;
    let mut guard = TempFileGuard {
        path: tmp_path,
        active: true,
    };

    writer(&mut file).map_err(|err| {
        BridgeSupportError::Io(format!("write temp file {}: {err}", guard.path.display()))
    })?;
    file.sync_all().map_err(|err| {
        BridgeSupportError::Io(format!("sync temp file {}: {err}", guard.path.display()))
    })?;
    drop(file);

    if let Some(meta) = symlink_metadata_checked(dest)?
        && meta.is_dir()
    {
        return Err(BridgeSupportError::InvalidPath(format!(
            "destination {} became a directory",
            dest.display()
        )));
    }

    fs::rename(&guard.path, dest).map_err(|err| {
        BridgeSupportError::Io(format!(
            "rename {} -> {}: {err}",
            guard.path.display(),
            dest.display()
        ))
    })?;
    guard.disarm();
    Ok(())
}

// ---------------------------------------------------------------------------
// 4. JSON string helpers via `foundation::json`
// ---------------------------------------------------------------------------

/// Escapes `s` as the inner contents of a JSON string literal (without quotes)
/// using [`foundation::json::escape_json_string`].
#[must_use]
pub fn escape_json_str(s: &str) -> String {
    json::escape_json_string(s)
}

/// Formats `s` as a quoted RFC-8259 JSON string literal using
/// [`foundation::json::write_escaped_str`].
#[must_use]
pub fn json_quoted(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    json::write_escaped_str(s, &mut out);
    out
}

/// Appends `s` as a quoted RFC-8259 JSON string literal into `out` using
/// [`foundation::json::write_escaped_str`].
pub fn push_json_quoted(out: &mut String, s: &str) {
    json::write_escaped_str(s, out);
}

/// Formats a floating-point value via [`foundation::json::to_json_canonical`],
/// returning `"null"` for non-finite values.
#[must_use]
pub fn json_number(value: f64) -> String {
    if !value.is_finite() {
        return "null".to_string();
    }
    json::to_json_canonical(&JsonValue::Float(value)).unwrap_or_else(|_| "null".to_string())
}

// ---------------------------------------------------------------------------
// 5. Small RGBA plot canvas
// ---------------------------------------------------------------------------

/// Data-space bounds for plotting series and points on a [`PlotCanvas`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlotBounds {
    pub x_min: f64,
    pub x_max: f64,
    pub y_min: f64,
    pub y_max: f64,
}

impl PlotBounds {
    /// Returns `true` when all bounds are finite with strictly positive spans.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.x_min.is_finite()
            && self.x_max.is_finite()
            && self.y_min.is_finite()
            && self.y_max.is_finite()
            && self.x_max > self.x_min
            && self.y_max > self.y_min
    }

    /// Computes bounds spanning all finite points in `points`, expanding
    /// degenerate single-value axes by `0.5` on each side.
    #[must_use]
    pub fn from_points(points: &[(f64, f64)]) -> Option<Self> {
        let mut x_min = f64::INFINITY;
        let mut x_max = f64::NEG_INFINITY;
        let mut y_min = f64::INFINITY;
        let mut y_max = f64::NEG_INFINITY;
        let mut found = false;
        for &(x, y) in points {
            if x.is_finite() && y.is_finite() {
                found = true;
                x_min = x_min.min(x);
                x_max = x_max.max(x);
                y_min = y_min.min(y);
                y_max = y_max.max(y);
            }
        }
        if !found {
            return None;
        }
        if x_min == x_max {
            x_min -= 0.5;
            x_max += 0.5;
        }
        if y_min == y_max {
            y_min -= 0.5;
            y_max += 0.5;
        }
        Some(Self {
            x_min,
            x_max,
            y_min,
            y_max,
        })
    }
}

/// Compact deterministic RGBA8 canvas for bridge diagnostic plots.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlotCanvas {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

impl PlotCanvas {
    /// Creates a new canvas filled with `background`.
    pub fn new(width: u32, height: u32, background: [u8; 4]) -> BridgeSupportResult<Self> {
        if width == 0 || height == 0 {
            return Err(BridgeSupportError::InvalidArgument(format!(
                "canvas dimensions must be non-zero (got {width}x{height})"
            )));
        }
        let pixel_count = (width as usize)
            .checked_mul(height as usize)
            .ok_or_else(|| {
                BridgeSupportError::InvalidArgument("canvas pixel count overflow".to_string())
            })?;
        let byte_count = pixel_count.checked_mul(4).ok_or_else(|| {
            BridgeSupportError::InvalidArgument("canvas byte count overflow".to_string())
        })?;
        let mut rgba = Vec::with_capacity(byte_count);
        for _ in 0..pixel_count {
            rgba.extend_from_slice(&background);
        }
        Ok(Self {
            width,
            height,
            rgba,
        })
    }

    #[must_use]
    pub fn width(&self) -> u32 {
        self.width
    }

    #[must_use]
    pub fn height(&self) -> u32 {
        self.height
    }

    #[must_use]
    pub fn rgba(&self) -> &[u8] {
        &self.rgba
    }

    /// Returns packed RGB8 pixel bytes (dropping the alpha channel).
    #[must_use]
    pub fn rgb_bytes(&self) -> Vec<u8> {
        let mut rgb = Vec::with_capacity((self.rgba.len() / 4) * 3);
        for px in self.rgba.as_chunks::<4>().0 {
            rgb.extend_from_slice(&px[..3]);
        }
        rgb
    }

    /// Reads the RGBA pixel at `(x, y)` if in bounds.
    #[must_use]
    pub fn pixel(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let idx = (y as usize * self.width as usize + x as usize) * 4;
        Some([
            self.rgba[idx],
            self.rgba[idx + 1],
            self.rgba[idx + 2],
            self.rgba[idx + 3],
        ])
    }

    /// Fills the entire canvas with `color`.
    pub fn fill(&mut self, color: [u8; 4]) {
        for px in self.rgba.as_chunks_mut::<4>().0 {
            px.copy_from_slice(&color);
        }
    }

    /// Sets a single pixel, ignoring out-of-bounds coordinates.
    pub fn set_pixel(&mut self, x: i32, y: i32, color: [u8; 4]) {
        if x < 0 || y < 0 {
            return;
        }
        let (ux, uy) = (x as u32, y as u32);
        if ux >= self.width || uy >= self.height {
            return;
        }
        let idx = (uy as usize * self.width as usize + ux as usize) * 4;
        self.rgba[idx..idx + 4].copy_from_slice(&color);
    }

    /// Fills an axis-aligned rectangle clipped to the canvas bounds.
    pub fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32, color: [u8; 4]) {
        if w <= 0 || h <= 0 {
            return;
        }
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = x.saturating_add(w).min(self.width as i32);
        let y1 = y.saturating_add(h).min(self.height as i32);
        for py in y0..y1 {
            for px in x0..x1 {
                self.set_pixel(px, py, color);
            }
        }
    }

    /// Draws a 1-pixel line between `(x0, y0)` and `(x1, y1)` using integer
    /// Bresenham stepping with `i64` arithmetic.
    pub fn draw_line(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, color: [u8; 4]) {
        let mut x = i64::from(x0);
        let mut y = i64::from(y0);
        let ex = i64::from(x1);
        let ey = i64::from(y1);
        let dx = (ex - x).abs();
        let dy = -(ey - y).abs();
        let sx = if x < ex { 1 } else { -1 };
        let sy = if y < ey { 1 } else { -1 };
        let mut err = dx + dy;
        loop {
            if let (Ok(px), Ok(py)) = (i32::try_from(x), i32::try_from(y)) {
                self.set_pixel(px, py, color);
            }
            if x == ex && y == ey {
                break;
            }
            let e2 = 2 * err;
            if e2 >= dy {
                err += dy;
                x += sx;
            }
            if e2 <= dx {
                err += dx;
                y += sy;
            }
        }
    }

    fn plot_rect(&self, margin: i32) -> (i32, i32, i32, i32) {
        let m = margin.max(0);
        let max_x = (self.width as i32).saturating_sub(1);
        let max_y = (self.height as i32).saturating_sub(1);
        let left = m.min(max_x);
        let top = m.min(max_y);
        let right = max_x.saturating_sub(m).max(left);
        let bottom = max_y.saturating_sub(m).max(top);
        (left, top, right, bottom)
    }

    fn map_point(&self, x: f64, y: f64, bounds: PlotBounds, margin: i32) -> Option<(i32, i32)> {
        if !bounds.is_valid() || !x.is_finite() || !y.is_finite() {
            return None;
        }
        let (left, top, right, bottom) = self.plot_rect(margin);
        let span_x = (right - left) as f64;
        let span_y = (bottom - top) as f64;
        let nx = (x - bounds.x_min) / (bounds.x_max - bounds.x_min);
        let ny = (y - bounds.y_min) / (bounds.y_max - bounds.y_min);
        let px = left + (nx * span_x).round() as i32;
        let py = bottom - (ny * span_y).round() as i32;
        Some((px, py))
    }

    /// Draws grid lines and left/bottom axes inside `margin`.
    pub fn draw_axes_and_grid(
        &mut self,
        margin: i32,
        cols: usize,
        rows: usize,
        grid_color: [u8; 4],
        axis_color: [u8; 4],
    ) {
        let (left, top, right, bottom) = self.plot_rect(margin);
        let span_x = (right - left) as f64;
        let span_y = (bottom - top) as f64;

        if cols > 0 {
            for i in 1..=cols {
                let x = left + ((i as f64 / cols as f64) * span_x).round() as i32;
                self.draw_line(x, top, x, bottom, grid_color);
            }
        }
        if rows > 0 {
            for i in 0..rows {
                let y = top + ((i as f64 / rows as f64) * span_y).round() as i32;
                self.draw_line(left, y, right, y, grid_color);
            }
        }

        // Left Y-axis and bottom X-axis on top of grid lines.
        self.draw_line(left, top, left, bottom, axis_color);
        self.draw_line(left, bottom, right, bottom, axis_color);
    }

    /// Draws a polyline connecting consecutive finite points mapped through `bounds`.
    pub fn draw_polyline(
        &mut self,
        points: &[(f64, f64)],
        bounds: PlotBounds,
        margin: i32,
        color: [u8; 4],
    ) {
        if !bounds.is_valid() {
            return;
        }
        let mut prev: Option<(i32, i32)> = None;
        let mut run_len = 0usize;
        for &(x, y) in points {
            match self.map_point(x, y, bounds, margin) {
                Some(pt) => {
                    if let Some(p0) = prev {
                        self.draw_line(p0.0, p0.1, pt.0, pt.1, color);
                    }
                    prev = Some(pt);
                    run_len += 1;
                }
                None => {
                    if run_len == 1
                        && let Some((px, py)) = prev
                    {
                        self.set_pixel(px, py, color);
                    }
                    prev = None;
                    run_len = 0;
                }
            }
        }
        if run_len == 1
            && let Some((px, py)) = prev
        {
            self.set_pixel(px, py, color);
        }
    }

    /// Draws filled square point markers of half-size `radius` at each finite point.
    pub fn draw_points(
        &mut self,
        points: &[(f64, f64)],
        bounds: PlotBounds,
        margin: i32,
        radius: i32,
        color: [u8; 4],
    ) {
        if !bounds.is_valid() {
            return;
        }
        let r = radius.max(0);
        let size = r.saturating_mul(2).saturating_add(1);
        for &(x, y) in points {
            if let Some((px, py)) = self.map_point(x, y, bounds, margin) {
                self.fill_rect(
                    px.saturating_sub(r),
                    py.saturating_sub(r),
                    size,
                    size,
                    color,
                );
            }
        }
    }

    /// Encodes the canvas as binary PPM (`P6`, RGB8).
    #[must_use]
    pub fn to_ppm_bytes(&self) -> Vec<u8> {
        let header = format!("P6\n{} {}\n255\n", self.width, self.height);
        let rgb = self.rgb_bytes();
        let mut out = Vec::with_capacity(header.len() + rgb.len());
        out.extend_from_slice(header.as_bytes());
        out.extend_from_slice(&rgb);
        out
    }

    /// Encodes the canvas as RGBA8 PNG bytes via `mediaio::export_rgba_png_bytes`.
    pub fn to_png_bytes(&self) -> BridgeSupportResult<Vec<u8>> {
        mediaio::export_rgba_png_bytes(self.width, self.height, &self.rgba)
            .map_err(BridgeSupportError::Io)
    }
}
