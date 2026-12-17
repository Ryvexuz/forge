//! Manifest-pinned `ffmpeg` / `ffprobe` CLI discovery and version/license validation.
//!
//! Resolves staged LGPL FFmpeg 9.1 binaries strictly via `foundation::native::NativeLocator`
//! (`NativeLib::Ffmpeg` -> `<root>/bin/ffmpeg(.exe)` and `<root>/bin/ffprobe(.exe)`),
//! never consulting `PATH` or OS package managers, and rejecting GPL/nonfree or unpinned versions.

use std::fmt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

use foundation::native::NativeLib;

/// Pinned FFmpeg CLI name required by Broadsword's manifest policy.
pub const EXPECTED_LIBRARY_NAME: &str = "ffmpeg";
/// Pinned FFmpeg major.minor version prefix (`9.1` / `n9.1`).
pub const EXPECTED_MAJOR_MINOR: &str = "9.1";

#[cfg(windows)]
const FFMPEG_EXE_NAME: &str = "ffmpeg.exe";
#[cfg(not(windows))]
const FFMPEG_EXE_NAME: &str = "ffmpeg";

#[cfg(windows)]
const FFPROBE_EXE_NAME: &str = "ffprobe.exe";
#[cfg(not(windows))]
const FFPROBE_EXE_NAME: &str = "ffprobe";

static CACHED_FFMPEG: OnceLock<PathBuf> = OnceLock::new();
static CACHED_FFPROBE: OnceLock<PathBuf> = OnceLock::new();

/// Errors returned while locating or validating the manifest-pinned `ffmpeg`/`ffprobe` binaries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FfmpegCliError {
    MissingLibrary(String),
}

impl fmt::Display for FfmpegCliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingLibrary(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for FfmpegCliError {}

fn resolve_ffmpeg_root_dir() -> Result<PathBuf, FfmpegCliError> {
    foundation::native::resolve_from_manifest_or_cwd(
        NativeLib::Ffmpeg,
        option_env!("CARGO_MANIFEST_DIR"),
    )
    .map_err(|e| FfmpegCliError::MissingLibrary(e.to_string()))
}

/// Validates raw `ffmpeg -version` or `ffprobe -version` stdout text for pinned `9.1` / `n9.1`
/// version and zero-GPL/nonfree policy.
pub fn validate_ffmpeg_version_output(stdout: &str) -> Result<String, FfmpegCliError> {
    let first_line = stdout.lines().next().unwrap_or("").trim();
    let raw_version = first_line.split_whitespace().nth(2).unwrap_or("unknown");
    let normalized = raw_version.strip_prefix('n').unwrap_or(raw_version);
    if !normalized.starts_with(EXPECTED_MAJOR_MINOR) {
        return Err(FfmpegCliError::MissingLibrary(format!(
            "ffmpeg version '{raw_version}' does not match pinned {EXPECTED_MAJOR_MINOR} / n{EXPECTED_MAJOR_MINOR}"
        )));
    }
    if stdout.contains("--enable-gpl") || stdout.contains("--enable-nonfree") {
        return Err(FfmpegCliError::MissingLibrary(
            "refusing ffmpeg binary built with --enable-gpl or --enable-nonfree".into(),
        ));
    }
    Ok(normalized.to_string())
}

fn resolve_tool_in_root(
    root_dir: &Path,
    exe_name: &str,
    tool_label: &str,
) -> Result<PathBuf, FfmpegCliError> {
    let candidate = root_dir.join("bin").join(exe_name);
    if !candidate.is_file() {
        return Err(FfmpegCliError::MissingLibrary(format!(
            "staged {tool_label} binary not found at {}",
            candidate.display()
        )));
    }
    let canonical = std::fs::canonicalize(&candidate).map_err(|e| {
        FfmpegCliError::MissingLibrary(format!(
            "failed to canonicalize {}: {e}",
            candidate.display()
        ))
    })?;
    if !canonical.is_file() {
        return Err(FfmpegCliError::MissingLibrary(format!(
            "staged {tool_label} path is not a regular file: {}",
            canonical.display()
        )));
    }
    let out = Command::new(&canonical)
        .arg("-version")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .map_err(|e| {
            FfmpegCliError::MissingLibrary(format!("failed to invoke {tool_label}: {e}"))
        })?;
    if !out.status.success() {
        return Err(FfmpegCliError::MissingLibrary(format!(
            "staged {tool_label} -version exited non-zero"
        )));
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let _ = validate_ffmpeg_version_output(&stdout)?;
    Ok(canonical)
}

/// Validates `<root>/bin/ffmpeg(.exe)` without consulting `PATH` or OS package managers.
pub fn resolve_ffmpeg_in_root(root_dir: &Path) -> Result<PathBuf, FfmpegCliError> {
    resolve_tool_in_root(root_dir, FFMPEG_EXE_NAME, "ffmpeg")
}

/// Discovers the manifest-pinned `ffmpeg` binary strictly via `foundation::native::NativeLocator`.
pub fn resolve_ffmpeg() -> Result<PathBuf, FfmpegCliError> {
    if let Some(cached) = CACHED_FFMPEG.get() {
        return Ok(cached.clone());
    }
    let root = resolve_ffmpeg_root_dir()?;
    let verified = resolve_ffmpeg_in_root(&root)?;
    let _ = CACHED_FFMPEG.set(verified.clone());
    Ok(verified)
}

/// Validates `<root>/bin/ffprobe(.exe)` without consulting `PATH` or OS package managers.
pub fn resolve_ffprobe_in_root(root_dir: &Path) -> Result<PathBuf, FfmpegCliError> {
    resolve_tool_in_root(root_dir, FFPROBE_EXE_NAME, "ffprobe")
}

/// Discovers the manifest-pinned `ffprobe` binary strictly via `foundation::native::NativeLocator`.
pub fn resolve_ffprobe() -> Result<PathBuf, FfmpegCliError> {
    if let Some(cached) = CACHED_FFPROBE.get() {
        return Ok(cached.clone());
    }
    let root = resolve_ffmpeg_root_dir()?;
    let verified = resolve_ffprobe_in_root(&root)?;
    let _ = CACHED_FFPROBE.set(verified.clone());
    Ok(verified)
}

/// Returns `(library_name, version_string)` reported by the manifest-pinned `ffmpeg -version`.
pub fn ffmpeg_version_info() -> Result<(String, String), FfmpegCliError> {
    let exe = resolve_ffmpeg()?;
    let out = Command::new(&exe)
        .arg("-version")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .map_err(|e| FfmpegCliError::MissingLibrary(e.to_string()))?;
    if !out.status.success() {
        return Err(FfmpegCliError::MissingLibrary(
            "ffmpeg -version exited non-zero".into(),
        ));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let version = validate_ffmpeg_version_output(&text)?;
    Ok((EXPECTED_LIBRARY_NAME.to_string(), version))
}
